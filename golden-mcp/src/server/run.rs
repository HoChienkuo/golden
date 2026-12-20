//! Driving a [`Server`] over a transport.
//!
//! Each request is handled in its own task on a [`JoinSet`], so slow tool calls
//! run concurrently instead of blocking the read loop. Responses go out through
//! the connection's single writer, which keeps them whole. A
//! `notifications/cancelled` aborts the matching task, after which no further
//! message is sent for that request. Read EOF ends the loop; in-flight calls are
//! drained so their responses flush before the write half closes.

use futures_util::FutureExt;
use std::collections::HashMap;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;

use serde_json::Value;
use tokio::io::AsyncRead;
use tokio::sync::mpsc;
use tokio::task::{AbortHandle, JoinSet};

use super::Server;
use super::legacy::{self, Session};
use super::progress::Reporter;
use crate::Error;
use crate::protocol::jsonrpc::{Id, Message, Request, Response};
use crate::protocol::legacy::METHOD_PING;
use crate::protocol::notifications::{CancelledParams, METHOD_CANCELLED};
use crate::protocol::types::{METHOD_CALL_TOOL, ProgressToken};
use crate::transport::{Connection, Frame, Sender};

/// How many progress notifications may queue before a reporting tool waits.
///
/// Bounding the channel is the server's rate limit: a tool reporting in a tight
/// loop is slowed to the pace the peer reads at, instead of filling memory.
const PROGRESS_BUFFER: usize = 32;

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
    let mut session = Session::Open;

    loop {
        tokio::select! {
            incoming = connection.recv() => {
                match incoming {
                    None => break,
                    Some(Frame::Message(Message::Request(request))) => {
                        let id = request.id.clone();

                        // `initialize` transitions the session, so it is answered
                        // inline rather than spawned: later requests must see the
                        // negotiated dialect.
                        if legacy::is_initialize(&request.method) {
                            let (response, next) = legacy::handle_initialize(&server, request);
                            session = next;
                            let _ = sender.send(Message::Response(response)).await;
                            continue;
                        }

                        // Before a dialect is established, only ping and a
                        // stateless-declared request may proceed; a legacy peer
                        // must finish its handshake first.
                        if matches!(session, Session::Open | Session::AwaitingInitialized) {
                            if request.method == METHOD_PING {
                                let _ = sender
                                    .send(Message::Response(legacy::ping_response(id)))
                                    .await;
                                continue;
                            }
                            if session == Session::Open && Session::looks_stateless(&request) {
                                session = Session::Stateless;
                            } else {
                                let _ = sender
                                    .send(Message::Response(legacy::not_initialized(id)))
                                    .await;
                                continue;
                            }
                        }

                        let server = Arc::clone(&server);
                        let sender = sender.clone();
                        let key = id.clone();
                        let dialect = session;
                        let abort = tasks.spawn(async move {
                            let response = AssertUnwindSafe(dispatch(&server, request, dialect, &sender))
                                .catch_unwind().await.unwrap_or_else(|_| Response::error(
                                    id.clone(), crate::protocol::RpcError::internal("request handler panicked")
                                ));
                            let _ = sender.send(Message::Response(response)).await;
                            id
                        });
                        inflight.insert(key, abort);
                    }
                    Some(Frame::Message(Message::Notification(note))) => {
                        if legacy::is_initialized(&note.method) {
                            if session == Session::AwaitingInitialized {
                                session = Session::Legacy;
                            }
                        } else if note.method == METHOD_CANCELLED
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

/// Answers one request, forwarding any progress the tool reports first.
///
/// Progress is only possible for a `tools/call` whose `_meta` carried a token;
/// every other request is answered directly. The notifications are written as
/// they arrive and the response only afterwards, which is the order the protocol
/// requires: progress must stop once the request completes.
async fn dispatch(
    server: &Arc<Server>,
    request: Request,
    dialect: Session,
    sender: &Sender,
) -> Response {
    if dialect == Session::Legacy {
        return legacy::handle_legacy(server, request).await;
    }
    let Some(token) = progress_token(&request) else {
        return server.handle(request).await;
    };

    // Bounded so a tool reporting faster than the peer reads applies backpressure
    // rather than growing an unbounded queue.
    let (tx, mut rx) = mpsc::channel(PROGRESS_BUFFER);
    let reporter = Reporter::new(token, tx);
    let handling = server.handle_reported(request, Some(reporter));
    tokio::pin!(handling);

    loop {
        tokio::select! {
            // Bias toward draining: a notification already queued belongs before
            // the response, and `select!` would otherwise pick at random.
            biased;
            note = rx.recv() => match note {
                Some(note) => { let _ = sender.send(Message::Notification(note)).await; }
                // The reporter is dropped when the call ends, closing the channel.
                None => return handling.await,
            },
            response = &mut handling => {
                // Flush whatever the call reported just before finishing.
                while let Ok(note) = rx.try_recv() {
                    let _ = sender.send(Message::Notification(note)).await;
                }
                return response;
            }
        }
    }
}

/// The progress token a stateless `tools/call` asked to be reported under.
fn progress_token(request: &Request) -> Option<ProgressToken> {
    if request.method != METHOD_CALL_TOOL {
        return None;
    }
    let params = request.params.as_ref()?;
    let meta = params.get("_meta")?.as_object()?;
    serde_json::from_value(meta.get("progressToken")?.clone()).ok()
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

    struct Panics;

    #[async_trait]
    impl Tool for Panics {
        fn spec(&self) -> ToolSpec {
            ToolSpec::new("panics", "Panics.", json!({"type":"object"}))
        }

        async fn call(&self, _: Value) -> Result<String, ToolError> {
            panic!("private failure details")
        }
    }

    #[tokio::test]
    async fn panic_returns_internal_error_and_connection_survives() {
        let (mut client, conn) = pair();
        let server = Arc::new(Server::new(vec![Arc::new(Panics)]).unwrap());
        let handle = tokio::spawn(serve(conn, server));
        client.send(call_request(1, "panics", "")).await.unwrap();
        let response = response_of(
            tokio::time::timeout(std::time::Duration::from_secs(2), client.recv())
                .await
                .unwrap(),
        );
        assert_eq!(response.id, Some(Id::Number(1)));
        let Outcome::Error(error) = response.outcome else {
            panic!("expected error")
        };
        assert_eq!(error.code, crate::protocol::jsonrpc::INTERNAL_ERROR);
        assert!(!error.message.contains("private"));
        client.send(discover_request(2)).await.unwrap();
        assert_eq!(response_of(client.recv().await).id, Some(Id::Number(2)));
        drop(client);
        handle.await.unwrap().unwrap();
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

    /// Sends a raw request and reads the response, for lifecycle tests.
    async fn round_trip(
        client: &mut Connection<impl AsyncRead + Unpin>,
        id: i64,
        method: &str,
        params: Value,
    ) -> Response {
        let request = Request::new(
            Id::Number(id),
            method,
            params.as_object().expect("an object").clone(),
        );
        client.send(Message::Request(request)).await.unwrap();
        response_of(client.recv().await)
    }

    #[tokio::test]
    async fn a_legacy_handshake_opens_the_session_for_list_and_call() {
        use crate::protocol::legacy::{
            InitializeParams, LEGACY_PROTOCOL_VERSION, initialized_notification,
        };
        use crate::protocol::types::Implementation;

        let (mut client, server_conn) = pair();
        let server = Arc::new(Server::new(vec![Arc::new(Echo)]).unwrap());
        let handle = tokio::spawn(serve(server_conn, server));

        let init = round_trip(
            &mut client,
            1,
            "initialize",
            serde_json::to_value(InitializeParams::new(Implementation::new("host", "1"))).unwrap(),
        )
        .await;
        match init.outcome {
            Outcome::Result(value) => {
                assert_eq!(value["protocolVersion"], LEGACY_PROTOCOL_VERSION);
                assert!(value.get("resultType").is_none());
            }
            other => panic!("expected an initialize result, got {other:?}"),
        }

        client
            .send(Message::Notification(initialized_notification()))
            .await
            .unwrap();

        let listed = round_trip(&mut client, 2, "tools/list", json!({})).await;
        match listed.outcome {
            Outcome::Result(value) => {
                assert_eq!(value["tools"][0]["name"], "echo");
                assert!(value.get("ttlMs").is_none());
            }
            other => panic!("expected a listing, got {other:?}"),
        }

        let called = round_trip(
            &mut client,
            3,
            "tools/call",
            json!({ "name": "echo", "arguments": { "text": "legacy hi" } }),
        )
        .await;
        match called.outcome {
            Outcome::Result(value) => {
                assert_eq!(value["content"][0]["text"], "legacy hi");
                assert!(value.get("resultType").is_none());
            }
            other => panic!("expected a call result, got {other:?}"),
        }

        drop(client);
        handle.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn requests_before_initialize_are_rejected_but_ping_is_allowed() {
        let (mut client, server_conn) = pair();
        let server = Arc::new(Server::new(vec![Arc::new(Echo)]).unwrap());
        let handle = tokio::spawn(serve(server_conn, server));

        let ping = round_trip(&mut client, 1, "ping", json!({})).await;
        assert!(matches!(ping.outcome, Outcome::Result(_)));

        let early = round_trip(&mut client, 2, "tools/list", json!({})).await;
        assert!(matches!(early.outcome, Outcome::Error(_)));

        drop(client);
        handle.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn legacy_requests_wait_for_the_initialized_notification() {
        use crate::protocol::legacy::{InitializeParams, initialized_notification};
        use crate::protocol::types::Implementation;

        let (mut client, server_conn) = pair();
        let server = Arc::new(Server::new(vec![Arc::new(Echo)]).unwrap());
        let handle = tokio::spawn(serve(server_conn, server));

        round_trip(
            &mut client,
            1,
            "initialize",
            serde_json::to_value(InitializeParams::new(Implementation::new("host", "1"))).unwrap(),
        )
        .await;

        // Initialized has not arrived yet: the listing must be rejected.
        let early = round_trip(&mut client, 2, "tools/list", json!({})).await;
        assert!(matches!(early.outcome, Outcome::Error(_)));

        client
            .send(Message::Notification(initialized_notification()))
            .await
            .unwrap();
        let listed = round_trip(&mut client, 3, "tools/list", json!({})).await;
        assert!(matches!(listed.outcome, Outcome::Result(_)));

        drop(client);
        handle.await.unwrap().unwrap();
    }
}
