//! Driving a [`Server`] over a transport.
//!
//! Each request is handled in its own task on a [`JoinSet`], so slow tool calls
//! run concurrently instead of blocking the read loop. Responses go out through
//! the connection's single writer, which keeps them whole. A
//! `notifications/cancelled` aborts the matching task, after which no further
//! message is sent for that request. Read EOF ends the loop; in-flight calls are
//! drained so their responses flush before the write half closes.

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::Value;
use tokio::io::AsyncRead;
use tokio::task::{AbortHandle, JoinSet};

use super::Server;
use crate::Error;
use crate::protocol::jsonrpc::{Id, Message};
use crate::protocol::notifications::{CancelledParams, METHOD_CANCELLED};
use crate::transport::{Connection, Frame};

/// Serves `server` over `connection` until the peer closes the read half.
///
/// Returns when EOF is reached and every in-flight call has finished. A write
/// failure surfaces as [`Error::TransportClosed`] from the sending tasks, which
/// simply stops delivering responses; the loop still ends on read EOF.
pub async fn serve<R>(mut connection: Connection<R>, server: Arc<Server>) -> Result<(), Error>
where
    R: AsyncRead + Unpin,
{
    let sender = connection.sender();
    let mut tasks: JoinSet<Id> = JoinSet::new();
    let mut inflight: HashMap<Id, AbortHandle> = HashMap::new();

    loop {
        tokio::select! {
            incoming = connection.recv() => {
                match incoming {
                    None => break,
                    Some(Frame::Message(Message::Request(request))) => {
                        let id = request.id.clone();
                        let server = Arc::clone(&server);
                        let sender = sender.clone();
                        let key = id.clone();
                        let abort = tasks.spawn(async move {
                            let response = server.handle(request).await;
                            let _ = sender.send(Message::Response(response)).await;
                            id
                        });
                        inflight.insert(key, abort);
                    }
                    Some(Frame::Message(Message::Notification(note))) => {
                        if note.method == METHOD_CANCELLED
                            && let Some(params) = note.params
                            && let Ok(cancelled) =
                                serde_json::from_value::<CancelledParams>(Value::Object(params))
                            && let Some(abort) = inflight.remove(&cancelled.request_id)
                        {
                            abort.abort();
                        }
                    }
                    Some(Frame::Message(Message::Response(_))) => {
                        // A client must not send responses; ignore any that arrive.
                    }
                    Some(frame @ (Frame::ParseError(_) | Frame::InvalidRequest(_))) => {
                        if let Some(response) = frame.into_error_response() {
                            let _ = sender.send(Message::Response(response)).await;
                        }
                    }
                }
            }
            Some(joined) = tasks.join_next(), if !tasks.is_empty() => {
                if let Ok(id) = joined {
                    inflight.remove(&id);
                }
            }
        }
    }

    // Let in-flight calls finish and flush their responses before closing.
    while let Some(joined) = tasks.join_next().await {
        if let Ok(id) = joined {
            inflight.remove(&id);
        }
    }
    Ok(())
}

impl Server {
    /// Consumes this server, serving it over `connection` until EOF.
    ///
    /// A convenience wrapper around [`serve`] for the common case of one server
    /// per connection.
    pub async fn run<R>(self, connection: Connection<R>) -> Result<(), Error>
    where
        R: AsyncRead + Unpin,
    {
        serve(connection, Arc::new(self)).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::async_trait;
    use crate::protocol::jsonrpc::{Outcome, Request, Response};
    use crate::protocol::types::{
        CallToolParams, CallToolResult, DiscoverResult, METHOD_CALL_TOOL, METHOD_DISCOVER,
        RequestParams,
    };
    use crate::tool::{Tool, ToolError, ToolSpec};
    use crate::transport::{Connection, Role};
    use serde::Serialize;
    use serde_json::{Map, json};
    use tokio::io::{AsyncRead, duplex, split};

    struct Echo;

    #[async_trait]
    impl Tool for Echo {
        fn spec(&self) -> ToolSpec {
            ToolSpec::new("echo", "Echo text.", json!({ "type": "object" }))
        }

        async fn call(&self, args: Value) -> Result<String, ToolError> {
            Ok(args
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned())
        }
    }

    /// Never completes on its own, so only cancellation can stop it.
    struct Slow;

    #[async_trait]
    impl Tool for Slow {
        fn spec(&self) -> ToolSpec {
            ToolSpec::new("slow", "Never finishes.", json!({ "type": "object" }))
        }

        async fn call(&self, _args: Value) -> Result<String, ToolError> {
            std::future::pending().await
        }
    }

    fn pair() -> (
        Connection<impl AsyncRead + Unpin>,
        Connection<impl AsyncRead + Unpin>,
    ) {
        let (a, b) = duplex(64 * 1024);
        let (ar, aw) = split(a);
        let (br, bw) = split(b);
        (Connection::client(ar, aw), Connection::server(br, bw))
    }

    fn params_map<T: Serialize>(params: &T) -> Map<String, Value> {
        serde_json::to_value(params)
            .expect("serializable")
            .as_object()
            .expect("an object")
            .clone()
    }

    fn discover_request(id: i64) -> Message {
        Message::Request(Request::new(
            Id::Number(id),
            METHOD_DISCOVER,
            params_map(&RequestParams::new()),
        ))
    }

    fn call_request(id: i64, name: &str, text: &str) -> Message {
        let params = CallToolParams::new(name, params_map(&json!({ "text": text })));
        Message::Request(Request::new(
            Id::Number(id),
            METHOD_CALL_TOOL,
            params_map(&params),
        ))
    }

    fn response_of(frame: Option<Frame>) -> Response {
        match frame.expect("a frame") {
            Frame::Message(Message::Response(response)) => response,
            other => panic!("expected a response, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn serves_discover_over_a_connection() {
        let (mut client, server_conn) = pair();
        let server = Arc::new(Server::new(vec![Arc::new(Echo)]).unwrap());
        let handle = tokio::spawn(serve(server_conn, server));

        client.send(discover_request(1)).await.unwrap();
        let response = response_of(client.recv().await);
        assert_eq!(response.id, Some(Id::Number(1)));
        let result: DiscoverResult = match response.outcome {
            Outcome::Result(value) => serde_json::from_value(value).unwrap(),
            Outcome::Error(error) => panic!("unexpected error: {error:?}"),
        };
        assert!(result.fields.capabilities.tools.is_some());

        drop(client);
        handle.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn concurrent_calls_are_answered() {
        let (mut client, server_conn) = pair();
        let server = Arc::new(Server::new(vec![Arc::new(Echo)]).unwrap());
        let handle = tokio::spawn(serve(server_conn, server));

        for id in 0..8 {
            client.send(call_request(id, "echo", "hi")).await.unwrap();
        }
        let mut seen = std::collections::BTreeSet::new();
        for _ in 0..8 {
            let response = response_of(client.recv().await);
            let id = match response.id.expect("an id") {
                Id::Number(n) => n,
                other => panic!("expected a numeric id, got {other:?}"),
            };
            let result: CallToolResult = match response.outcome {
                Outcome::Result(value) => serde_json::from_value(value).unwrap(),
                Outcome::Error(error) => panic!("unexpected error: {error:?}"),
            };
            assert_eq!(result.fields.content[0].as_text(), Some("hi"));
            seen.insert(id);
        }
        assert_eq!(seen.len(), 8);

        drop(client);
        handle.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn cancellation_stops_a_call_without_answering_it() {
        let (mut client, server_conn) = pair();
        let server =
            Arc::new(Server::new(vec![Arc::new(Slow) as Arc<dyn Tool>, Arc::new(Echo)]).unwrap());
        let handle = tokio::spawn(serve(server_conn, server));

        // Start a call that never finishes, cancel it, then make a fast call.
        client.send(call_request(1, "slow", "")).await.unwrap();
        let cancelled = CancelledParams::new(Id::Number(1)).into_notification();
        client.send(Message::Notification(cancelled)).await.unwrap();
        client.send(call_request(2, "echo", "ok")).await.unwrap();

        // The only response is for the fast call; the cancelled one never answers.
        let response = response_of(client.recv().await);
        assert_eq!(response.id, Some(Id::Number(2)));

        drop(client);
        handle.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn malformed_json_is_answered_with_a_parse_error() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let (a, b) = duplex(4096);
        let (br, bw) = split(b);
        let server_conn = Connection::new(br, bw, Role::Server);
        let server = Arc::new(Server::new(Vec::new()).unwrap());
        let handle = tokio::spawn(serve(server_conn, server));

        let (ar, mut aw) = split(a);
        aw.write_all(b"{not json}\n").await.unwrap();
        aw.flush().await.unwrap();
        let mut lines = BufReader::new(ar);
        let mut line = String::new();
        lines.read_line(&mut line).await.unwrap();
        let response: Response = serde_json::from_str(&line).unwrap();
        assert!(response.id.is_none());
        match response.outcome {
            Outcome::Error(error) => {
                assert_eq!(error.code, crate::protocol::jsonrpc::PARSE_ERROR);
            }
            other => panic!("expected an error, got {other:?}"),
        }

        drop(aw);
        drop(lines);
        handle.await.unwrap().unwrap();
    }
}
