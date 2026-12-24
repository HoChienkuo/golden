use super::*;
use crate::async_trait;
use crate::protocol::jsonrpc::Id;
use crate::protocol::{
    http::{
        ACCEPT_BOTH, CONTENT_TYPE_JSON, CONTENT_TYPE_SSE, HEADER_ACCEL_BUFFERING, HEADER_METHOD,
        HEADER_NAME, HEADER_PARAM_PREFIX, HEADER_PROTOCOL_VERSION, encode_header_value,
    },
    types::{
        META_CLIENT_CAPABILITIES, META_PROTOCOL_VERSION, METHOD_CALL_TOOL, PROTOCOL_VERSION,
        ProgressToken,
    },
};
use crate::tool::{Tool, ToolError, ToolSpec};
use axum::http::header::CONTENT_TYPE;
use serde_json::json;
use tokio::sync::mpsc;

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

fn state() -> Arc<HttpState> {
    Arc::new(HttpState {
        server: Arc::new(Server::new(vec![Arc::new(Echo)]).unwrap()),
        config: HttpConfig::new(),
    })
}

fn headers(method: &str, name: Option<&str>) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(HEADER_PROTOCOL_VERSION, PROTOCOL_VERSION.parse().unwrap());
    headers.insert(HEADER_METHOD, method.parse().unwrap());
    if let Some(name) = name {
        headers.insert(HEADER_NAME, encode_header_value(name).parse().unwrap());
    }
    headers
}

fn call_body(name: &str) -> Bytes {
    Bytes::from(
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": METHOD_CALL_TOOL,
            "params": {
                "name": name,
                "arguments": { "text": "hi" },
                "_meta": {
                    META_PROTOCOL_VERSION: PROTOCOL_VERSION,
                    "io.modelcontextprotocol/clientCapabilities": {}
                }
            }
        })
        .to_string(),
    )
}

async fn body_json(response: HttpResponse) -> Value {
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn invalid_envelopes_are_not_parse_errors_or_notifications() {
    for (wire, id) in [
        (
            json!({"jsonrpc":"1.0","method":"tools/list","id":"a"}),
            json!("a"),
        ),
        (
            json!({"jsonrpc":"2.0","method":"tools/list","id":null}),
            Value::Null,
        ),
    ] {
        let response = handle_post(
            State(state()),
            HeaderMap::new(),
            Bytes::from(wire.to_string()),
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body = body_json(response).await;
        assert_eq!(body["error"]["code"], -32600);
        assert_eq!(body["id"], id);
    }
}

#[tokio::test]
async fn missing_metadata_is_rejected_before_starting_sse() {
    for key in [META_CLIENT_CAPABILITIES, META_PROTOCOL_VERSION] {
        let mut shared = state();
        Arc::get_mut(&mut shared).unwrap().config = HttpConfig::new().with_streaming(true);
        let mut wire: Value = serde_json::from_slice(&call_body("echo")).unwrap();
        wire["id"] = json!("caller");
        let meta = &mut wire["params"]["_meta"];
        meta["progressToken"] = json!(1);
        meta.as_object_mut().unwrap().remove(key);
        let response = handle_post(
            State(shared),
            headers(METHOD_CALL_TOOL, Some("echo")),
            Bytes::from(wire.to_string()),
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body = body_json(response).await;
        assert_eq!(body["id"], "caller");
        assert_eq!(body["error"]["code"], -32602);
    }
}

#[tokio::test]
async fn dropping_sse_body_stops_the_running_tool() {
    struct Blocking(mpsc::Sender<tokio::sync::oneshot::Receiver<()>>);
    #[async_trait]
    impl Tool for Blocking {
        fn spec(&self) -> ToolSpec {
            Echo.spec()
        }
        async fn call(&self, _: Value) -> Result<String, ToolError> {
            let (_guard, stopped) = tokio::sync::oneshot::channel();
            self.0.send(stopped).await.unwrap();
            std::future::pending().await
        }
    }
    let (tx, mut started) = mpsc::channel(1);
    let server = Arc::new(Server::new(vec![Arc::new(Blocking(tx))]).unwrap());
    let request = serde_json::from_slice(&call_body("echo")).unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        let response = reported_sse(&server, request, ProgressToken::Number(1));
        let mut stopped = started.recv().await.unwrap();
        assert_eq!(
            stopped.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        );
        drop(response);
        assert!(stopped.await.is_err());
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_valid_call_answers_json() {
    let response = handle_post(
        State(state()),
        headers(METHOD_CALL_TOOL, Some("echo")),
        call_body("echo"),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers().get(CONTENT_TYPE).unwrap(),
        CONTENT_TYPE_JSON
    );
    let value = body_json(response).await;
    assert_eq!(value["result"]["content"][0]["text"], "hi");
}

#[tokio::test]
async fn streaming_answers_sse_and_disables_proxy_buffering() {
    let mut shared = state();
    Arc::get_mut(&mut shared).unwrap().config = HttpConfig::new().with_streaming(true);
    let response = handle_post(
        State(shared),
        headers(METHOD_CALL_TOOL, Some("echo")),
        call_body("echo"),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers().get(CONTENT_TYPE).unwrap(),
        CONTENT_TYPE_SSE
    );
    assert_eq!(
        response.headers().get(HEADER_ACCEL_BUFFERING).unwrap(),
        "no"
    );
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let text = String::from_utf8(bytes.to_vec()).unwrap();
    assert!(text.starts_with("data:"), "unexpected SSE framing: {text}");
    let payload: Value = serde_json::from_str(text.trim_start_matches("data:").trim()).unwrap();
    assert_eq!(payload["result"]["content"][0]["text"], "hi");
}

#[tokio::test]
async fn a_notification_is_accepted_with_no_body() {
    let body =
        Bytes::from(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }).to_string());
    let response = handle_post(State(state()), HeaderMap::new(), body).await;
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    assert!(bytes.is_empty());
}

#[tokio::test]
async fn a_posted_response_is_rejected() {
    let body = Bytes::from(json!({ "jsonrpc": "2.0", "id": 1, "result": {} }).to_string());
    let response = handle_post(State(state()), HeaderMap::new(), body).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn malformed_json_is_a_parse_error() {
    let response = handle_post(
        State(state()),
        HeaderMap::new(),
        Bytes::from_static(b"{not json"),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let value = body_json(response).await;
    assert_eq!(value["error"]["code"], PARSE_ERROR);
    assert!(value.get("id").is_none());
}

#[tokio::test]
async fn a_present_but_unlisted_origin_is_forbidden() {
    let mut h = headers(METHOD_CALL_TOOL, Some("echo"));
    h.insert(
        axum::http::header::ORIGIN,
        "https://evil.example".parse().unwrap(),
    );
    let response = handle_post(State(state()), h, call_body("echo")).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn an_allowed_origin_passes() {
    let mut shared = state();
    Arc::get_mut(&mut shared).unwrap().config =
        HttpConfig::new().with_allowed_origins(["https://app.example"]);
    let mut h = headers(METHOD_CALL_TOOL, Some("echo"));
    h.insert(
        axum::http::header::ORIGIN,
        "https://app.example".parse().unwrap(),
    );
    let response = handle_post(State(shared), h, call_body("echo")).await;
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn a_missing_method_header_is_a_mismatch() {
    let mut h = headers(METHOD_CALL_TOOL, Some("echo"));
    h.remove(HEADER_METHOD);
    let response = handle_post(State(state()), h, call_body("echo")).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = body_json(response).await;
    assert_eq!(body["id"], 1);
    assert_eq!(body["error"]["code"], HEADER_MISMATCH);
}

#[tokio::test]
async fn a_method_header_disagreeing_with_the_body_is_a_mismatch() {
    let response = handle_post(
        State(state()),
        headers("tools/list", Some("echo")),
        call_body("echo"),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(body_json(response).await["error"]["code"], HEADER_MISMATCH);
}

#[tokio::test]
async fn a_name_header_disagreeing_with_the_body_is_a_mismatch() {
    let response = handle_post(
        State(state()),
        headers(METHOD_CALL_TOOL, Some("other")),
        call_body("echo"),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(body_json(response).await["error"]["code"], HEADER_MISMATCH);
}

#[tokio::test]
async fn a_version_header_disagreeing_with_the_body_is_a_mismatch() {
    let mut h = headers(METHOD_CALL_TOOL, Some("echo"));
    h.insert(HEADER_PROTOCOL_VERSION, "2025-06-18".parse().unwrap());
    let response = handle_post(State(state()), h, call_body("echo")).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(body_json(response).await["error"]["code"], HEADER_MISMATCH);
}

#[tokio::test]
async fn an_unsupported_version_lists_what_is_supported() {
    let body = Bytes::from(
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": METHOD_CALL_TOOL,
            "params": {
                "name": "echo",
                "_meta": {
                    META_PROTOCOL_VERSION: "1999-01-01",
                    "io.modelcontextprotocol/clientCapabilities": {}
                }
            }
        })
        .to_string(),
    );
    let mut h = headers(METHOD_CALL_TOOL, Some("echo"));
    h.insert(HEADER_PROTOCOL_VERSION, "1999-01-01".parse().unwrap());
    let response = handle_post(State(state()), h, body).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let value = body_json(response).await;
    assert_eq!(value["error"]["code"], UNSUPPORTED_PROTOCOL_VERSION);
    assert_eq!(
        value["error"]["data"]["supported"],
        json!([PROTOCOL_VERSION])
    );
}

#[tokio::test]
async fn an_unknown_method_is_not_found() {
    let body = Bytes::from(
        json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "resources/list",
            "params": {
                "_meta": {
                    META_PROTOCOL_VERSION: PROTOCOL_VERSION,
                    "io.modelcontextprotocol/clientCapabilities": {}
                }
            }
        })
        .to_string(),
    );
    let response = handle_post(State(state()), headers("resources/list", None), body).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(body_json(response).await["error"]["code"], METHOD_NOT_FOUND);
}

#[tokio::test]
async fn a_base64_encoded_name_is_decoded_before_comparison() {
    // A name outside the safe ASCII set must still validate after decoding.
    let name = "工具";
    let body = Bytes::from(
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": METHOD_CALL_TOOL,
            "params": {
                "name": name,
                "_meta": {
                    META_PROTOCOL_VERSION: PROTOCOL_VERSION,
                    "io.modelcontextprotocol/clientCapabilities": {}
                }
            }
        })
        .to_string(),
    );
    let response = handle_post(State(state()), headers(METHOD_CALL_TOOL, Some(name)), body).await;
    // The tool does not exist, so this is an invalid-params error rather than
    // a header mismatch: proof the header was decoded and matched.
    let value = body_json(response).await;
    assert_ne!(value["error"]["code"], HEADER_MISMATCH);
}

/// A tool designating two of its arguments for header mirroring.
struct Sql;

#[async_trait]
impl Tool for Sql {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new(
            "execute_sql",
            "Run a query.",
            json!({
                "type": "object",
                "properties": {
                    "region": { "type": "string", "x-mcp-header": "Region" },
                    "limit": { "type": "integer", "x-mcp-header": "Limit" },
                    "dry": { "type": "boolean", "x-mcp-header": "Dry" },
                    "query": { "type": "string" }
                }
            }),
        )
    }

    async fn call(&self, _args: Value) -> Result<String, ToolError> {
        Ok("rows".to_owned())
    }
}

fn sql_state() -> Arc<HttpState> {
    Arc::new(HttpState {
        server: Arc::new(Server::new(vec![Arc::new(Sql)]).unwrap()),
        config: HttpConfig::new(),
    })
}

/// A `tools/call` body for `execute_sql` with the given arguments.
fn sql_body(arguments: Value) -> Bytes {
    Bytes::from(
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": METHOD_CALL_TOOL,
            "params": {
                "name": "execute_sql",
                "arguments": arguments,
                "_meta": {
                    META_PROTOCOL_VERSION: PROTOCOL_VERSION,
                    "io.modelcontextprotocol/clientCapabilities": {}
                }
            }
        })
        .to_string(),
    )
}

/// Adds a mirrored parameter header, encoding it as a client would.
fn with_param(mut headers: HeaderMap, suffix: &str, value: &str) -> HeaderMap {
    headers.insert(
        axum::http::HeaderName::from_bytes(format!("{HEADER_PARAM_PREFIX}{suffix}").as_bytes())
            .unwrap(),
        encode_header_value(value).parse().unwrap(),
    );
    headers
}

#[tokio::test]
async fn matching_param_headers_are_accepted() {
    let h = headers(METHOD_CALL_TOOL, Some("execute_sql"));
    let h = with_param(h, "Region", "us-west1");
    let h = with_param(h, "Limit", "42");
    let h = with_param(h, "Dry", "true");
    let body = sql_body(json!({
        "region": "us-west1", "limit": 42, "dry": true, "query": "SELECT 1"
    }));
    let response = handle_post(State(sql_state()), h, body).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        body_json(response).await["result"]["content"][0]["text"],
        "rows"
    );
}

#[tokio::test]
async fn a_missing_designated_header_is_a_mismatch() {
    let h = headers(METHOD_CALL_TOOL, Some("execute_sql"));
    let body = sql_body(json!({ "region": "us-west1", "query": "SELECT 1" }));
    let response = handle_post(State(sql_state()), h, body).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let value = body_json(response).await;
    assert_eq!(value["error"]["code"], HEADER_MISMATCH);
    assert!(
        value["error"]["message"]
            .as_str()
            .unwrap()
            .contains("mcp-param-Region")
    );
}

#[tokio::test]
async fn a_disagreeing_param_header_is_a_mismatch() {
    let h = with_param(
        headers(METHOD_CALL_TOOL, Some("execute_sql")),
        "Region",
        "eu-west1",
    );
    let body = sql_body(json!({ "region": "us-west1" }));
    let response = handle_post(State(sql_state()), h, body).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(body_json(response).await["error"]["code"], HEADER_MISMATCH);
}

#[tokio::test]
async fn an_absent_argument_omits_its_header() {
    // No `region` in the arguments, so no header is owed and none is sent.
    let response = handle_post(
        State(sql_state()),
        headers(METHOD_CALL_TOOL, Some("execute_sql")),
        sql_body(json!({ "query": "SELECT 1" })),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn a_null_argument_omits_its_header_but_a_sent_one_is_a_mismatch() {
    let body = sql_body(json!({ "region": null }));
    let response = handle_post(
        State(sql_state()),
        headers(METHOD_CALL_TOOL, Some("execute_sql")),
        body.clone(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);

    let h = with_param(
        headers(METHOD_CALL_TOOL, Some("execute_sql")),
        "Region",
        "us-west1",
    );
    let response = handle_post(State(sql_state()), h, body).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(body_json(response).await["error"]["code"], HEADER_MISMATCH);
}

#[tokio::test]
async fn a_base64_encoded_param_is_decoded_before_comparison() {
    let h = with_param(
        headers(METHOD_CALL_TOOL, Some("execute_sql")),
        "Region",
        "上海",
    );
    let response = handle_post(State(sql_state()), h, sql_body(json!({ "region": "上海" }))).await;
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn integers_compare_numerically_not_as_strings() {
    // The body carries 42.0, which JSON cannot distinguish from the integer
    // 42; the specification asks for a numeric comparison here.
    let h = with_param(
        headers(METHOD_CALL_TOOL, Some("execute_sql")),
        "Limit",
        "42",
    );
    let response = handle_post(State(sql_state()), h, sql_body(json!({ "limit": 42.0 }))).await;
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn an_unrecognized_param_header_is_ignored() {
    let h = with_param(
        headers(METHOD_CALL_TOOL, Some("execute_sql")),
        "Tenant",
        "acme",
    );
    let response = handle_post(
        State(sql_state()),
        h,
        sql_body(json!({ "query": "SELECT 1" })),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn a_corrupt_param_sentinel_is_a_mismatch() {
    let mut h = headers(METHOD_CALL_TOOL, Some("execute_sql"));
    h.insert(
        axum::http::HeaderName::from_bytes(b"mcp-param-region").unwrap(),
        "=?base64?not!valid?=".parse().unwrap(),
    );
    let response = handle_post(
        State(sql_state()),
        h,
        sql_body(json!({ "region": "us-west1" })),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(body_json(response).await["error"]["code"], HEADER_MISMATCH);
}

#[tokio::test]
async fn header_names_are_matched_case_insensitively() {
    let mut h = headers(METHOD_CALL_TOOL, Some("execute_sql"));
    h.insert(
        axum::http::HeaderName::from_bytes(b"MCP-PARAM-REGION").unwrap(),
        "us-west1".parse().unwrap(),
    );
    let response = handle_post(
        State(sql_state()),
        h,
        sql_body(json!({ "region": "us-west1" })),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn a_tool_without_annotations_demands_no_param_headers() {
    let response = handle_post(
        State(state()),
        headers(METHOD_CALL_TOOL, Some("echo")),
        call_body("echo"),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
}

#[test]
fn the_accept_constant_lists_both_shapes() {
    assert!(ACCEPT_BOTH.contains(CONTENT_TYPE_JSON));
    assert!(ACCEPT_BOTH.contains(CONTENT_TYPE_SSE));
}

#[tokio::test]
async fn ping_is_answered_without_stateless_metadata() {
    // `ping` carries no `params._meta`, so it is handled before header
    // validation and answered with an empty result.
    let mut h = HeaderMap::new();
    h.insert(HEADER_METHOD, "ping".parse().unwrap());
    let body = Bytes::from(r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#);
    let response = handle_post(State(state()), h, body).await;
    assert_eq!(response.status(), StatusCode::OK);
    let value = body_json(response).await;
    assert_eq!(value["result"], json!({}));
}

#[tokio::test]
async fn a_legacy_initialize_is_answered_on_the_stateless_endpoint() {
    // A 2025-06-18 client may negotiate against the HTTP endpoint: the answer
    // is the legacy version and the handshake carries none of the stateless
    // keys (`resultType`, `_meta`).
    let mut h = HeaderMap::new();
    h.insert(HEADER_METHOD, "initialize".parse().unwrap());
    let body = Bytes::from(
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": { "name": "old-host", "version": "0" }
            }
        })
        .to_string(),
    );
    let response = handle_post(State(state()), h, body).await;
    assert_eq!(response.status(), StatusCode::OK);
    let value = body_json(response).await;
    assert_eq!(value["result"]["protocolVersion"], "2025-06-18");
    assert!(value["result"].get("resultType").is_none());
    assert!(value["result"].get("_meta").is_none());
    assert!(value["result"]["capabilities"]["tools"].is_object());
}

#[test]
fn status_mapping_follows_the_specification() {
    let id = Id::Number(1);
    assert_eq!(
        status_for(&Response::error(
            id.clone(),
            RpcError::method_not_found("x")
        )),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        status_for(&Response::error(
            id.clone(),
            RpcError::new(HEADER_MISMATCH, "x")
        )),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        status_for(&Response::error(id.clone(), RpcError::invalid_params("x"))),
        StatusCode::OK
    );
    assert_eq!(status_for(&Response::result(id, json!({}))), StatusCode::OK);
}
