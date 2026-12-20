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
