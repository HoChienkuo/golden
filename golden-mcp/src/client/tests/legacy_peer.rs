use crate::Error;
use crate::client::{Client, Mode};
use crate::protocol::jsonrpc::{INTERNAL_ERROR, METHOD_NOT_FOUND, Message, Response, RpcError};
use crate::protocol::legacy::{InitializeResult, LEGACY_PROTOCOL_VERSION, METHOD_INITIALIZE};
use crate::protocol::types::{
    Implementation, METHOD_CALL_TOOL, METHOD_DISCOVER, METHOD_LIST_TOOLS, ServerCapabilities,
    ToolsCapability,
};
use crate::tool::Tool;
use crate::transport::{Connection, Frame, Role};
use serde::Serialize;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncRead, duplex, split};
use tokio::task::JoinHandle;

/// Everything the peer received, in arrival order, as raw JSON.
type Seen = Arc<Mutex<Vec<Value>>>;

/// How the peer behaves, so one implementation covers every branch the
/// client's negotiation must handle.
#[derive(Clone, Copy)]
struct Peer {
    /// The version answered to `initialize`.
    version: &'static str,
    /// The JSON-RPC error code answered to `server/discover`.
    discover_code: i64,
}

impl Default for Peer {
    fn default() -> Self {
        Self {
            version: LEGACY_PROTOCOL_VERSION,
            discover_code: METHOD_NOT_FOUND,
        }
    }
}

/// Records a message so tests can inspect the exact wire shape sent.
fn record<T: Serialize>(seen: &Seen, message: &T) {
    seen.lock()
        .unwrap()
        .push(serde_json::to_value(message).unwrap());
}

/// A minimal legacy-only server: unknown discover, `initialize`, then bare
/// `tools/list` / `tools/call` once `notifications/initialized` arrived.
async fn run_peer<R>(mut connection: Connection<R>, seen: Seen, peer: Peer)
where
    R: AsyncRead + Unpin,
{
    let mut initialized = false;
    while let Some(frame) = connection.recv().await {
        let Frame::Message(message) = frame else {
            continue;
        };
        match message {
            Message::Notification(notification) => {
                record(&seen, &notification);
                if notification.method == crate::protocol::legacy::METHOD_INITIALIZED {
                    initialized = true;
                }
            }
            Message::Request(request) => {
                record(&seen, &request);
                let id = request.id.clone();
                let response = match request.method.as_str() {
                    METHOD_DISCOVER => {
                        Response::error(id, RpcError::new(peer.discover_code, "not spoken here"))
                    }
                    METHOD_INITIALIZE => {
                        let mut result = InitializeResult::new(
                            peer.version,
                            ServerCapabilities {
                                tools: Some(ToolsCapability { list_changed: None }),
                                ..ServerCapabilities::default()
                            },
                            Implementation::new("hand-rolled", "0"),
                        );
                        result.instructions = Some("old host".to_owned());
                        Response::result(id, serde_json::to_value(result).unwrap())
                    }
                    METHOD_LIST_TOOLS if initialized => Response::result(
                        id,
                        json!({ "tools": [{
                            "name": "echo",
                            "description": "Echo text.",
                            "inputSchema": { "type": "object" }
                        }] }),
                    ),
                    METHOD_CALL_TOOL if initialized => {
                        let text = request
                            .params
                            .as_ref()
                            .and_then(|params| params.get("arguments"))
                            .and_then(|arguments| arguments.get("text"))
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        Response::result(
                            id,
                            json!({ "content": [{ "type": "text", "text": text }] }),
                        )
                    }
                    _ => Response::error(id, RpcError::invalid_request("session not initialized")),
                };
                connection.send(Message::Response(response)).await.unwrap();
            }
            // The transport forbids a server sending requests, and responses
            // never travel this way; nothing else can arrive.
            Message::Response(_) => {}
        }
    }
}

/// Connects a client to the hand-rolled peer over a duplex pair.
fn peered(peer: Peer, mode: Mode) -> (Arc<Client>, JoinHandle<()>, Seen) {
    let (a, b) = duplex(64 * 1024);
    let (ar, aw) = split(a);
    let (br, bw) = split(b);
    let client = Arc::new(Client::new(Connection::client(ar, aw)).with_mode(mode));
    let seen: Seen = Arc::new(Mutex::new(Vec::new()));
    let handle = tokio::spawn(run_peer(
        Connection::new(br, bw, Role::Server),
        Arc::clone(&seen),
        peer,
    ));
    (client, handle, seen)
}

/// The methods the peer saw, in order.
fn methods(seen: &Seen) -> Vec<String> {
    seen.lock()
        .unwrap()
        .iter()
        .map(|entry| entry["method"].as_str().unwrap().to_owned())
        .collect()
}

/// Asserts no legacy message carried the stateless `_meta` declaration.
///
/// The `server/discover` probe is exempt: it is sent before the dialect is
/// known, so it is necessarily stateless-shaped. Everything after the
/// handshake resolved to legacy must use bare parameters.
fn assert_no_meta(seen: &Seen) {
    for entry in seen.lock().unwrap().iter() {
        if entry["method"] == METHOD_DISCOVER {
            continue;
        }
        assert!(
            entry["params"]["_meta"].is_null(),
            "legacy params must not carry _meta: {entry}"
        );
    }
}

#[tokio::test]
async fn auto_falls_back_to_the_legacy_handshake() {
    let (client, handle, seen) = peered(Peer::default(), Mode::Auto);
    let tools = client.tools().await.unwrap();
    assert_eq!(tools.len(), 1);
    let echoed = tools[0].call(json!({ "text": "hi" })).await.unwrap();
    assert_eq!(echoed, "hi");

    assert_eq!(
        methods(&seen),
        vec![
            METHOD_DISCOVER,
            METHOD_INITIALIZE,
            crate::protocol::legacy::METHOD_INITIALIZED,
            METHOD_LIST_TOOLS,
            METHOD_CALL_TOOL,
        ]
    );
    assert_no_meta(&seen);

    // The handshake offers the legacy version at the top level, not in _meta.
    let initialize = seen.lock().unwrap()[1].clone();
    assert_eq!(
        initialize["params"]["protocolVersion"],
        LEGACY_PROTOCOL_VERSION
    );

    drop(client);
    drop(tools);
    handle.await.unwrap();
}

#[tokio::test]
async fn pinned_legacy_skips_the_discover_probe() {
    let (client, handle, seen) = peered(Peer::default(), Mode::Legacy);
    let tools = client.tools().await.unwrap();
    assert_eq!(tools[0].spec().name, "echo");
    assert_eq!(
        methods(&seen),
        vec![
            METHOD_INITIALIZE,
            crate::protocol::legacy::METHOD_INITIALIZED,
            METHOD_LIST_TOOLS,
        ]
    );
    assert_no_meta(&seen);
    drop(client);
    drop(tools);
    handle.await.unwrap();
}

#[tokio::test]
async fn legacy_discover_is_synthesized_from_the_handshake() {
    let (client, handle, seen) = peered(Peer::default(), Mode::Legacy);
    let result = client.discover().await.unwrap();
    assert_eq!(
        result.fields.supported_versions,
        vec![LEGACY_PROTOCOL_VERSION]
    );
    assert!(result.fields.capabilities.tools.is_some());
    assert_eq!(result.fields.instructions.as_deref(), Some("old host"));
    assert_eq!(
        result.meta.unwrap().server_info.unwrap().name,
        "hand-rolled"
    );
    // Synthesis must not put a second request on the wire.
    assert_eq!(methods(&seen), vec![METHOD_INITIALIZE]);
    drop(client);
    handle.await.unwrap();
}

#[tokio::test]
async fn an_unsupported_countered_version_is_rejected() {
    let peer = Peer {
        version: "1999-01-01",
        ..Peer::default()
    };
    let (client, handle, _seen) = peered(peer, Mode::Legacy);
    let error = client.discover().await.expect_err("unsupported version");
    match error {
        Error::UnsupportedVersion { requested, .. } => assert_eq!(requested, "1999-01-01"),
        other => panic!("expected UnsupportedVersion, got {other:?}"),
    }
    drop(client);
    handle.await.unwrap();
}

#[tokio::test]
async fn a_real_discover_failure_is_not_masked_by_a_fallback() {
    let peer = Peer {
        discover_code: INTERNAL_ERROR,
        ..Peer::default()
    };
    let (client, handle, seen) = peered(peer, Mode::Auto);
    let error = match client.tools().await {
        Err(error) => error,
        Ok(_) => panic!("a genuine discover failure must propagate"),
    };
    assert!(matches!(
        error,
        Error::Protocol {
            code: INTERNAL_ERROR,
            ..
        }
    ));
    // Only an unknown method may trigger the handshake; nothing else was sent.
    assert_eq!(methods(&seen), vec![METHOD_DISCOVER]);
    drop(client);
    handle.await.unwrap();
}
