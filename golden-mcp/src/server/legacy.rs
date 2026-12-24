//! The legacy (`2025-06-18`) face of the server: `initialize` negotiation and
//! session-scoped request handling.
//!
//! [`Server`](super::Server) itself stays stateless — one request in, one
//! response out. The per-connection lifecycle lives here as a [`Session`] that
//! [`super::serve`] advances, so the same tool logic serves both protocol
//! revisions without remembering anything inside the handler.
//!
//! Legacy responses are shaped separately: they must not carry `resultType`,
//! cache hints, or the stateless `_meta` keys, which a `2025-06-18` peer does
//! not know.

use serde::Deserialize;
use serde_json::{Map, Value};

use super::Server;
use super::handler::respond;
use crate::protocol::jsonrpc::{Request, Response, RpcError};
use crate::protocol::legacy::{
    InitializeParams, InitializeResult, METHOD_INITIALIZE, METHOD_PING, empty_result,
    legacy_initialize_result, negotiate_version,
};
use crate::protocol::types::{
    META_PROTOCOL_VERSION, METHOD_CALL_TOOL, METHOD_LIST_TOOLS, PROTOCOL_VERSION,
    ServerCapabilities, ToolsCapability,
};

/// Where one connection stands in the protocol lifecycle.
///
/// A connection starts [`Open`](Self::Open): the first request decides whether
/// it speaks the stateless revision (carries `_meta`) or the legacy one (opens
/// with `initialize`). Once decided, the connection keeps that dialect.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Session {
    /// Nothing negotiated yet; either dialect may still be chosen.
    Open,
    /// `initialize` was answered with a legacy version; waiting for
    /// `notifications/initialized` before serving other requests.
    AwaitingInitialized,
    /// A legacy session is active: no per-request `_meta`, legacy shaping.
    Legacy,
    /// The stateless revision is in use: every request declares its own `_meta`.
    Stateless,
}

impl Session {
    /// Whether this request's raw parameters declare the stateless dialect.
    ///
    /// Only the presence of the version key is checked here; full validation
    /// stays in the stateless handler, so a malformed declaration still gets
    /// the precise error it would have gotten on an established connection.
    pub(crate) fn looks_stateless(request: &Request) -> bool {
        request
            .params
            .as_ref()
            .and_then(|params| params.get("_meta"))
            .and_then(Value::as_object)
            .is_some_and(|meta| meta.contains_key(META_PROTOCOL_VERSION))
    }
}

/// Answers `initialize`, negotiating the session's protocol version.
///
/// A request for [`LEGACY_PROTOCOL_VERSION`] opens a legacy session. A request
/// for [`PROTOCOL_VERSION`] is answered natively and leaves the connection
/// stateless. Any other version is countered with the legacy version, per the
/// specification's rule that a server replies with a version it does support;
/// a client that cannot speak it should disconnect.
pub(crate) fn handle_initialize(server: &Server, request: Request) -> (Response, Session) {
    let id = request.id.clone();
    let params: InitializeParams = match request.params {
        Some(map) => match serde_json::from_value(Value::Object(map)) {
            Ok(params) => params,
            Err(error) => {
                return (
                    Response::error(id, RpcError::invalid_params(error.to_string())),
                    Session::Open,
                );
            }
        },
        None => {
            return (
                Response::error(id, RpcError::invalid_params("missing params")),
                Session::Open,
            );
        }
    };

    let version = negotiate_version(&params.protocol_version);
    let session = if version == PROTOCOL_VERSION {
        Session::Stateless
    } else {
        Session::AwaitingInitialized
    };
    let mut result = InitializeResult::new(
        version,
        ServerCapabilities {
            tools: Some(ToolsCapability { list_changed: None }),
            ..ServerCapabilities::default()
        },
        server.info().clone(),
    );
    result.instructions = server.instructions().map(str::to_owned);
    (respond(id, result), session)
}

/// Answers `initialize` on a connection that speaks only the stateless revision.
///
/// The HTTP transport has no per-connection state, so it cannot keep the
/// negotiated dialect for later requests. It can still answer the handshake for
/// a legacy client that only uses this endpoint: the reply shapes the same as
/// on stdio, and every following request is stateless-shaped anyway, which a
/// legacy client sends when it speaks the same wire dialect.
///
/// A request offering [`PROTOCOL_VERSION`] is answered natively; any other
/// offer is countered with the legacy version, exactly as `serve` does.
pub(crate) fn handle_initialize_stateless(server: &Server, request: Request) -> Response {
    let id = request.id.clone();
    let params: InitializeParams = match request.params {
        Some(map) => match serde_json::from_value(Value::Object(map)) {
            Ok(params) => params,
            Err(error) => return Response::error(id, RpcError::invalid_params(error.to_string())),
        },
        None => return Response::error(id, RpcError::invalid_params("missing params")),
    };
    let version = negotiate_version(&params.protocol_version);
    let mut result = InitializeResult::new(
        version,
        ServerCapabilities {
            tools: Some(ToolsCapability { list_changed: None }),
            ..ServerCapabilities::default()
        },
        server.info().clone(),
    );
    result.instructions = server.instructions().map(str::to_owned);
    let shaped = serde_json::to_value(result)
        .map(legacy_initialize_result)
        .unwrap_or(Value::Null);
    Response::result(id, shaped)
}

/// Handles a request on an established legacy session.
///
/// `ping`, `tools/list` and `tools/call` are served; `server/discover` does not
/// exist in this revision and is reported as not found, like any unknown method.
pub(crate) async fn handle_legacy(server: &Server, request: Request) -> Response {
    let id = request.id.clone();
    match request.method.as_str() {
        METHOD_PING => respond(id, empty_result()),
        METHOD_LIST_TOOLS => {
            let params: LegacyListParams = match lenient_params(&request) {
                Ok(params) => params,
                Err(error) => return Response::error(id, error),
            };
            match server.tool_page(params.cursor) {
                Ok((tools, next_cursor)) => {
                    let mut map = Map::new();
                    match serde_json::to_value(tools) {
                        Ok(value) => {
                            map.insert("tools".to_owned(), value);
                        }
                        Err(error) => {
                            return Response::error(id, RpcError::internal(error.to_string()));
                        }
                    }
                    if let Some(cursor) = next_cursor {
                        map.insert("nextCursor".to_owned(), Value::String(cursor));
                    }
                    Response::result(id, Value::Object(map))
                }
                Err(error) => Response::error(id, error),
            }
        }
        METHOD_CALL_TOOL => {
            let params: LegacyCallParams = match lenient_params(&request) {
                Ok(params) => params,
                Err(error) => return Response::error(id, error),
            };
            let arguments = Value::Object(params.arguments.unwrap_or_default());
            match server.call_tool_inner(&params.name, arguments, None).await {
                // `.fields` serializes exactly the legacy shape: content,
                // optional structuredContent, and isError only when true.
                Ok(result) => respond(id, result.fields),
                Err(error) => Response::error(id, error),
            }
        }
        other => Response::error(id, RpcError::method_not_found(other)),
    }
}

/// The error for a request arriving before the session is ready.
pub(crate) fn not_initialized(id: crate::protocol::jsonrpc::Id) -> Response {
    Response::error(
        id,
        RpcError::invalid_request("server not initialized; send initialize first"),
    )
}

/// Answers `ping`, which is allowed in every session state.
pub(crate) fn ping_response(id: crate::protocol::jsonrpc::Id) -> Response {
    respond(id, empty_result())
}

/// Whether a notification confirms a pending legacy initialization.
pub(crate) fn is_initialized(method: &str) -> bool {
    method == crate::protocol::legacy::METHOD_INITIALIZED
}

/// Whether a method is `initialize`, which any session state accepts.
pub(crate) fn is_initialize(method: &str) -> bool {
    method == METHOD_INITIALIZE
}

/// `tools/list` parameters in the legacy dialect: only an optional cursor.
#[derive(Deserialize)]
struct LegacyListParams {
    #[serde(default)]
    cursor: Option<String>,
}

/// `tools/call` parameters in the legacy dialect: a name and optional arguments.
#[derive(Deserialize)]
struct LegacyCallParams {
    name: String,
    #[serde(default)]
    arguments: Option<Map<String, Value>>,
}

/// Decodes legacy parameters, treating absent params as an empty object.
///
/// Unlike the stateless dialect, `_meta` is neither required nor inspected;
/// unknown keys (including a stray `_meta`) are ignored.
fn lenient_params<P: serde::de::DeserializeOwned>(request: &Request) -> Result<P, RpcError> {
    let params = request.params.clone().unwrap_or_default();
    serde_json::from_value(Value::Object(params))
        .map_err(|error| RpcError::invalid_params(error.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::async_trait;
    use crate::protocol::jsonrpc::{Id, Outcome};
    use crate::protocol::legacy::LEGACY_PROTOCOL_VERSION;
    use crate::tool::{Tool, ToolError, ToolSpec};
    use serde_json::json;
    use std::sync::Arc;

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

    struct Boom;

    #[async_trait]
    impl Tool for Boom {
        fn spec(&self) -> ToolSpec {
            ToolSpec::new("boom", "Always fails.", json!({ "type": "object" }))
        }

        async fn call(&self, _args: Value) -> Result<String, ToolError> {
            Err(ToolError::execution("boom", "exploded"))
        }
    }

    fn server() -> Server {
        Server::new(vec![Arc::new(Echo) as Arc<dyn Tool>, Arc::new(Boom)]).unwrap()
    }

    fn request(id: i64, method: &str, params: Value) -> Request {
        Request::new(
            Id::Number(id),
            method,
            params.as_object().expect("an object").clone(),
        )
    }

    fn result_of(response: Response) -> Value {
        match response.outcome {
            Outcome::Result(value) => value,
            Outcome::Error(error) => panic!("unexpected error: {error:?}"),
        }
    }

    #[test]
    fn initialize_negotiates_the_requested_legacy_version() {
        let (response, session) = handle_initialize(
            &server(),
            request(
                1,
                METHOD_INITIALIZE,
                json!({
                    "protocolVersion": LEGACY_PROTOCOL_VERSION,
                    "capabilities": {},
                    "clientInfo": { "name": "host", "version": "1" }
                }),
            ),
        );
        assert_eq!(session, Session::AwaitingInitialized);
        let value = result_of(response);
        assert_eq!(value["protocolVersion"], LEGACY_PROTOCOL_VERSION);
        assert_eq!(value["serverInfo"]["name"], "golden-mcp");
        assert!(value.get("resultType").is_none());
        assert!(value.get("_meta").is_none());
    }

    #[test]
    fn an_unknown_version_is_countered_with_the_legacy_one() {
        let (response, session) = handle_initialize(
            &server(),
            request(
                1,
                METHOD_INITIALIZE,
                json!({
                    "protocolVersion": "1999-01-01",
                    "capabilities": {},
                    "clientInfo": { "name": "host", "version": "1" }
                }),
            ),
        );
        assert_eq!(session, Session::AwaitingInitialized);
        assert_eq!(
            result_of(response)["protocolVersion"],
            LEGACY_PROTOCOL_VERSION
        );
    }

    #[test]
    fn initialize_speaking_the_native_version_stays_stateless() {
        let (response, session) = handle_initialize(
            &server(),
            request(
                1,
                METHOD_INITIALIZE,
                json!({
                    "protocolVersion": PROTOCOL_VERSION,
                    "capabilities": {},
                    "clientInfo": { "name": "host", "version": "1" }
                }),
            ),
        );
        assert_eq!(session, Session::Stateless);
        assert_eq!(result_of(response)["protocolVersion"], PROTOCOL_VERSION);
    }

    #[test]
    fn malformed_initialize_params_are_invalid() {
        let (response, session) = handle_initialize(
            &server(),
            request(
                1,
                METHOD_INITIALIZE,
                json!({ "protocolVersion": LEGACY_PROTOCOL_VERSION }),
            ),
        );
        assert_eq!(session, Session::Open);
        assert!(matches!(response.outcome, Outcome::Error(_)));
    }

    #[tokio::test]
    async fn legacy_listing_omits_stateless_only_fields() {
        let response = handle_legacy(&server(), request(2, METHOD_LIST_TOOLS, json!({}))).await;
        let value = result_of(response);
        assert!(value.get("resultType").is_none());
        assert!(value.get("ttlMs").is_none());
        assert!(value.get("cacheScope").is_none());
        assert!(value.get("_meta").is_none());
        let names: Vec<_> = value["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(names, vec!["boom", "echo"]);
    }

    #[tokio::test]
    async fn legacy_call_returns_content_and_in_band_errors() {
        let ok = handle_legacy(
            &server(),
            request(
                3,
                METHOD_CALL_TOOL,
                json!({ "name": "echo", "arguments": { "text": "hi" } }),
            ),
        )
        .await;
        let value = result_of(ok);
        assert_eq!(value["content"][0]["text"], "hi");
        assert!(value.get("isError").is_none());
        assert!(value.get("resultType").is_none());

        let failed = handle_legacy(
            &server(),
            request(4, METHOD_CALL_TOOL, json!({ "name": "boom" })),
        )
        .await;
        let value = result_of(failed);
        assert_eq!(value["isError"], true);
    }

    #[tokio::test]
    async fn legacy_unknown_tool_is_a_protocol_error() {
        let response = handle_legacy(
            &server(),
            request(5, METHOD_CALL_TOOL, json!({ "name": "nope" })),
        )
        .await;
        assert!(matches!(response.outcome, Outcome::Error(_)));
    }

    #[tokio::test]
    async fn ping_answers_with_an_empty_object() {
        let response = handle_legacy(&server(), request(6, METHOD_PING, json!({}))).await;
        assert_eq!(result_of(response), json!({}));
    }

    #[tokio::test]
    async fn discover_does_not_exist_in_the_legacy_dialect() {
        let response = handle_legacy(
            &server(),
            request(7, crate::protocol::types::METHOD_DISCOVER, json!({})),
        )
        .await;
        match response.outcome {
            Outcome::Error(error) => {
                assert_eq!(error.code, crate::protocol::jsonrpc::METHOD_NOT_FOUND);
            }
            other => panic!("expected method not found, got {other:?}"),
        }
    }

    #[test]
    fn stateless_detection_reads_the_version_key() {
        let mut meta = Map::new();
        meta.insert(
            META_PROTOCOL_VERSION.to_owned(),
            Value::String(PROTOCOL_VERSION.to_owned()),
        );
        let mut params = Map::new();
        params.insert("_meta".to_owned(), Value::Object(meta));
        let stateless = Request::new(Id::Number(8), METHOD_LIST_TOOLS, params);
        assert!(Session::looks_stateless(&stateless));

        let legacy = request(9, METHOD_LIST_TOOLS, json!({}));
        assert!(!Session::looks_stateless(&legacy));
    }
}
