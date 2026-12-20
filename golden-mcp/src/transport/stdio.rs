//! Newline-delimited JSON framing, the transport MCP uses over stdio.
//!
//! One compact JSON message per line. A single writer task owns the write half
//! and drains an mpsc channel, so concurrent senders never interleave partial
//! writes; each message is flushed before the next is written. The read half
//! stays in the [`Connection`] and is pulled with [`Connection::recv`].
//!
//! Direction is enforced on send: a client must not write responses and a server
//! must not write requests (server-to-client interaction goes through
//! [`InputRequiredResult`](crate::protocol::mrtr::InputRequiredResult), not
//! requests). Dropping every [`Sender`] closes the write half after queued
//! messages flush, which the peer sees as EOF; a server treats read EOF as its
//! shutdown signal.

use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

use crate::Error;
use crate::protocol::{Message, Response, RpcError};

/// How many outbound messages may queue before senders backpressure.
const CHANNEL_CAPACITY: usize = 32;

/// Which end of the connection this is, fixing what it may send.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// The consuming end: sends requests and notifications, never responses.
    Client,
    /// The exposing end: sends responses and notifications, never requests.
    Server,
}

impl Role {
    /// The role's name, for diagnostics.
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Client => "client",
            Role::Server => "server",
        }
    }
}

/// One decoded inbound line, or the reason it could not be decoded.
///
/// Undecodable lines are surfaced rather than answered here so the server loop
/// decides how to reply; [`Frame::into_error_response`] builds the JSON-RPC error
/// response for them.
#[derive(Clone, Debug, PartialEq)]
pub enum Frame {
    /// A well-formed MCP message.
    Message(Message),
    /// The line was not valid JSON: answer with [`PARSE_ERROR`](crate::protocol::jsonrpc::PARSE_ERROR).
    ParseError(String),
    /// The line was valid JSON but not a valid MCP message (a batch, a wrong
    /// `jsonrpc` version, a missing field): answer with
    /// [`INVALID_REQUEST`](crate::protocol::jsonrpc::INVALID_REQUEST).
    InvalidRequest(String),
}

impl Frame {
    /// The error response an undecodable line calls for, or `None` for a
    /// well-formed [`Frame::Message`] the caller must handle itself.
    ///
    /// Both errors omit the id: the request could not be read, so there is no id
    /// to echo.
    pub fn into_error_response(self) -> Option<Response> {
        match self {
            Frame::Message(_) => None,
            Frame::ParseError(message) => {
                Some(Response::error_without_id(RpcError::parse(message)))
            }
            Frame::InvalidRequest(message) => Some(Response::error_without_id(
                RpcError::invalid_request(message),
            )),
        }
    }
}

/// A cloneable handle for sending messages on a [`Connection`].
///
/// Clones share the single writer task, so ordering between clones is whatever
/// order they reach the channel; each individual message is still written whole.
#[derive(Clone)]
pub struct Sender {
    tx: mpsc::Sender<Message>,
    role: Role,
}

impl Sender {
    /// Queues a message for the writer task, rejecting forbidden directions.
    ///
    /// Returns [`Error::TransportClosed`] once the writer has stopped (the peer
    /// hung up or the write half failed).
    pub async fn send(&self, message: Message) -> Result<(), Error> {
        let forbidden = match (self.role, &message) {
            (Role::Client, Message::Response(_)) => Some("response"),
            (Role::Server, Message::Request(_)) => Some("request"),
            _ => None,
        };
        if let Some(kind) = forbidden {
            return Err(Error::Direction {
                role: self.role.as_str(),
                kind,
            });
        }
        self.tx
            .send(message)
            .await
            .map_err(|_| Error::TransportClosed)
    }

    #[cfg(feature = "client")]
    pub(crate) fn try_notify(&self, note: crate::protocol::Notification) {
        let _ = self.tx.try_send(Message::Notification(note));
    }

    /// The role this sender enforces.
    pub fn role(&self) -> Role {
        self.role
    }
}

/// A framed connection over a read half and a write half.
///
/// The write half is moved into a spawned writer task at construction; the read
/// half stays here. `R` need not be `Send` because it is never spawned, while the
/// write half must be `Send + 'static`.
pub struct Connection<R> {
    reader: tokio::io::Lines<BufReader<R>>,
    sender: Sender,
}

impl<R: AsyncRead + Unpin> Connection<R> {
    /// Builds a connection, spawning the writer task that owns `writer`.
    pub fn new<W>(reader: R, writer: W, role: Role) -> Self
    where
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let (tx, rx) = mpsc::channel(CHANNEL_CAPACITY);
        tokio::spawn(write_loop(writer, rx));
        Self {
            reader: BufReader::new(reader).lines(),
            sender: Sender { tx, role },
        }
    }

    /// A client connection: may send requests and notifications.
    pub fn client<W>(reader: R, writer: W) -> Self
    where
        W: AsyncWrite + Unpin + Send + 'static,
    {
        Self::new(reader, writer, Role::Client)
    }

    /// A server connection: may send responses and notifications.
    pub fn server<W>(reader: R, writer: W) -> Self
    where
        W: AsyncWrite + Unpin + Send + 'static,
    {
        Self::new(reader, writer, Role::Server)
    }

    /// A cloneable sending handle sharing this connection's writer task.
    pub fn sender(&self) -> Sender {
        self.sender.clone()
    }

    /// Sends a message on this connection's writer task.
    pub async fn send(&self, message: Message) -> Result<(), Error> {
        self.sender.send(message).await
    }

    /// Reads the next frame, skipping empty and whitespace-only lines.
    ///
    /// Returns `None` at EOF or when the read half fails: either way the
    /// connection is finished. A line that is not valid JSON yields
    /// [`Frame::ParseError`]; valid JSON that is not an MCP message yields
    /// [`Frame::InvalidRequest`].
    pub async fn recv(&mut self) -> Option<Frame> {
        loop {
            // serve() races this read against task completion. Lines keeps
            // a partial frame across cancellation of next_line().
            let line = self.reader.next_line().await.ok()??;
            if line.trim().is_empty() {
                continue;
            }
            let value = match serde_json::from_str::<Value>(&line) {
                Ok(value) => value,
                Err(error) => return Some(Frame::ParseError(error.to_string())),
            };
            return Some(match serde_json::from_value::<Message>(value) {
                Ok(message) => Frame::Message(message),
                Err(error) => Frame::InvalidRequest(error.to_string()),
            });
        }
    }
}

/// A server connection over the process's own stdin and stdout.
///
/// Nothing else may be written to stdout: it carries only MCP messages. Logging
/// belongs on stderr.
#[cfg(feature = "server")]
pub fn stdio_server() -> Connection<tokio::io::Stdin> {
    Connection::new(tokio::io::stdin(), tokio::io::stdout(), Role::Server)
}

/// Drains queued messages onto the wire, one compact line each, flushing every
/// time. On a write failure it closes the channel so pending senders learn the
/// transport is gone instead of queueing into a dead pipe.
async fn write_loop<W>(mut writer: W, mut messages: mpsc::Receiver<Message>)
where
    W: AsyncWrite + Unpin,
{
    while let Some(message) = messages.recv().await {
        let Ok(mut line) = serde_json::to_string(&message) else {
            messages.close();
            break;
        };
        line.push('\n');
        if writer.write_all(line.as_bytes()).await.is_err() || writer.flush().await.is_err() {
            messages.close();
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{Id, Notification, Request};
    use serde_json::json;
    use tokio::io::{AsyncWriteExt, duplex, split};

    fn params(value: Value) -> serde_json::Map<String, Value> {
        value.as_object().expect("an object literal").clone()
    }

    #[tokio::test]
    async fn cancelled_read_preserves_partial_frame() {
        let (mut peer, reader) = duplex(256);
        let mut conn = Connection::server(reader, tokio::io::sink());
        let mut line = serde_json::to_vec(&request(1)).unwrap();
        line.push(b'\n');
        peer.write_all(&line[..8]).await.unwrap();
        assert!(futures_util::poll!(Box::pin(conn.recv())).is_pending());
        peer.write_all(&line[8..]).await.unwrap();
        assert_eq!(conn.recv().await, Some(Frame::Message(request(1))));
    }

    fn request(id: i64) -> Message {
        Message::Request(Request::new(
            Id::Number(id),
            "tools/list",
            params(json!({ "_meta": {} })),
        ))
    }

    fn notification(method: &str) -> Message {
        Message::Notification(Notification::new(method, params(json!({}))))
    }

    /// A client/server pair over an in-memory duplex stream.
    fn pair() -> (
        Connection<impl AsyncRead + Unpin>,
        Connection<impl AsyncRead + Unpin>,
    ) {
        let (a, b) = duplex(64 * 1024);
        let (ar, aw) = split(a);
        let (br, bw) = split(b);
        (Connection::client(ar, aw), Connection::server(br, bw))
    }

    #[tokio::test]
    async fn request_and_response_round_trip() {
        let (mut client, mut server) = pair();
        let req = request(7);
        client.send(req.clone()).await.unwrap();
        assert_eq!(server.recv().await, Some(Frame::Message(req)));

        let resp = Message::Response(Response::result(Id::Number(7), json!({ "tools": [] })));
        server.send(resp.clone()).await.unwrap();
        assert_eq!(client.recv().await, Some(Frame::Message(resp)));
    }

    #[tokio::test]
    async fn notifications_pass_through_in_both_directions() {
        let (mut client, mut server) = pair();
        let up = notification("notifications/cancelled");
        client.send(up.clone()).await.unwrap();
        assert_eq!(server.recv().await, Some(Frame::Message(up)));

        let down = notification("notifications/tools/list_changed");
        server.send(down.clone()).await.unwrap();
        assert_eq!(client.recv().await, Some(Frame::Message(down)));
    }

    #[tokio::test]
    async fn empty_and_whitespace_lines_are_skipped() {
        let (a, b) = duplex(4096);
        let (br, bw) = split(b);
        let mut server = Connection::server(br, bw);
        let mut a = a;
        a.write_all(b"\n\t\n   \n").await.unwrap();
        let msg = notification("notifications/progress");
        let line = serde_json::to_string(&msg).unwrap();
        a.write_all(format!("{line}\n").as_bytes()).await.unwrap();
        a.flush().await.unwrap();
        assert_eq!(server.recv().await, Some(Frame::Message(msg)));
    }

    #[tokio::test]
    async fn malformed_json_yields_a_parse_error() {
        let (a, b) = duplex(4096);
        let (br, bw) = split(b);
        let mut server = Connection::server(br, bw);
        let mut a = a;
        a.write_all(b"{not json}\n").await.unwrap();
        a.flush().await.unwrap();
        let frame = server.recv().await.expect("a frame");
        assert!(matches!(frame, Frame::ParseError(_)));
        let response = frame.into_error_response().expect("an error response");
        assert!(response.id.is_none());
        match response.outcome {
            crate::protocol::Outcome::Error(error) => {
                assert_eq!(error.code, crate::protocol::jsonrpc::PARSE_ERROR);
            }
            other => panic!("expected an error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn parse_error_response_carries_the_parse_code() {
        let frame = Frame::ParseError("expected value".to_owned());
        let response = frame.into_error_response().expect("an error response");
        assert!(response.id.is_none());
        match response.outcome {
            crate::protocol::Outcome::Error(error) => {
                assert_eq!(error.code, crate::protocol::jsonrpc::PARSE_ERROR);
                assert_eq!(error.message, "expected value");
            }
            other => panic!("expected an error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn valid_json_that_is_not_a_message_yields_invalid_request() {
        let (a, b) = duplex(4096);
        let (br, bw) = split(b);
        let mut server = Connection::server(br, bw);
        let mut a = a;
        // A batch: valid JSON, but MCP has no batching.
        a.write_all(b"[{\"jsonrpc\":\"2.0\"}]\n").await.unwrap();
        a.flush().await.unwrap();
        let frame = server.recv().await.expect("a frame");
        assert!(matches!(frame, Frame::InvalidRequest(_)));
        let response = frame.into_error_response().expect("an error response");
        match response.outcome {
            crate::protocol::Outcome::Error(error) => {
                assert_eq!(error.code, crate::protocol::jsonrpc::INVALID_REQUEST);
            }
            other => panic!("expected an error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn embedded_newlines_are_escaped_on_the_wire() {
        let msg = Message::Request(Request::new(
            Id::Number(1),
            "tools/call",
            params(json!({ "text": "line1\nline2" })),
        ));
        // Compact serialization escapes the newline, so the wire line is whole.
        let wire = serde_json::to_string(&msg).unwrap();
        assert!(!wire.contains('\n'));

        let (client, mut server) = pair();
        client.send(msg.clone()).await.unwrap();
        assert_eq!(server.recv().await, Some(Frame::Message(msg)));
    }

    #[tokio::test]
    async fn concurrent_writes_are_not_interleaved() {
        let (client, mut server) = pair();
        const TASKS: i64 = 8;
        const EACH: i64 = 16;
        let sender = client.sender();
        let mut handles = Vec::new();
        for t in 0..TASKS {
            let sender = sender.clone();
            handles.push(tokio::spawn(async move {
                for i in 0..EACH {
                    let n = t * EACH + i;
                    let msg = Message::Notification(Notification::new(
                        "notifications/progress",
                        params(json!({ "n": n })),
                    ));
                    sender.send(msg).await.unwrap();
                }
            }));
        }
        let mut seen = std::collections::BTreeSet::new();
        for _ in 0..(TASKS * EACH) {
            match server.recv().await.expect("a frame") {
                Frame::Message(Message::Notification(note)) => {
                    let n = note.params.expect("params")["n"]
                        .as_i64()
                        .expect("a number");
                    seen.insert(n);
                }
                other => panic!("expected a notification, got {other:?}"),
            }
        }
        for handle in handles {
            handle.await.unwrap();
        }
        assert_eq!(seen.len() as i64, TASKS * EACH);
    }

    #[tokio::test]
    async fn dropping_the_client_closes_the_server_read_half() {
        let (client, mut server) = pair();
        drop(client);
        assert_eq!(server.recv().await, None);
    }

    #[tokio::test]
    async fn direction_rules_are_enforced_on_send() {
        let (client, server) = pair();
        let resp = Message::Response(Response::result(Id::Number(1), json!({})));
        assert!(matches!(
            client.send(resp).await,
            Err(Error::Direction {
                role: "client",
                kind: "response"
            })
        ));
        let req = request(1);
        assert!(matches!(
            server.send(req).await,
            Err(Error::Direction {
                role: "server",
                kind: "request"
            })
        ));
    }

    #[tokio::test]
    async fn a_well_formed_frame_has_no_canned_error_response() {
        assert!(Frame::Message(request(1)).into_error_response().is_none());
    }
}
