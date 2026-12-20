//! The Streamable HTTP transport for protocol version `2026-07-28`.
//!
//! This revision is deliberately small: one endpoint accepting **POST only**, no
//! sessions, no standalone GET stream, and no resumability. Each POST carries a
//! single JSON-RPC request or notification, and the server answers a request with
//! either one JSON object or an SSE stream scoped to that request. That maps
//! directly onto [`Server::handle`], which is already stateless.
//!
//! Older Streamable HTTP revisions (`2025-03-26` … `2025-11-25`) used sessions,
//! a GET stream and `Last-Event-ID`; none of that is implemented here. Per the
//! specification this server answers GET and DELETE with `405 Method Not Allowed`
//! (axum does that automatically for a POST-only route) and ignores any
//! `Mcp-Session-Id` or `Last-Event-ID` a legacy client sends.
//!
//! This endpoint speaks only `2026-07-28` and does not answer the legacy
//! `initialize` handshake, so server-side `2025-06-18` interoperability is
//! stdio-only. The HTTP client can still negotiate down to a third-party legacy
//! HTTP server.
//!
//! SSE is produced by [`axum::response::Sse`], not hand-written framing.
//!
//! ```ignore
//! use std::sync::Arc;
//! use golden_mcp::server::{Server, http};
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let server = Arc::new(Server::from_registered()?);
//! let app = http::router(server);
//! let listener = tokio::net::TcpListener::bind("127.0.0.1:8080").await?;
//! axum::serve(listener, app).await?;
//! # Ok(())
//! # }
//! ```

use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response as HttpResponse, Sse, sse::Event};
use axum::routing::post;
use futures_util::stream;
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::mpsc;

use super::Server;
use super::progress::Reporter;
use crate::protocol::headers::{HeaderParam, header_params, is_safe_integer};
use crate::protocol::http::{
    HEADER_ACCEL_BUFFERING, HEADER_METHOD, HEADER_NAME, HEADER_PARAM_PREFIX,
    HEADER_PROTOCOL_VERSION, decode_header_value,
};
use crate::protocol::jsonrpc::{
    HEADER_MISMATCH, METHOD_NOT_FOUND, Message, Outcome, PARSE_ERROR, Request, Response, RpcError,
    UNSUPPORTED_PROTOCOL_VERSION,
};
use crate::protocol::types::{
    META_CLIENT_CAPABILITIES, META_PROTOCOL_VERSION, METHOD_CALL_TOOL, PROTOCOL_VERSION,
    ProgressToken,
};

/// The endpoint path a Streamable HTTP server exposes unless configured otherwise.
const DEFAULT_PATH: &str = "/mcp";

/// How many progress notifications may queue before a reporting tool waits.
///
/// Bounding the channel is the server's rate limit: a tool reporting in a tight
/// loop is slowed to the pace the client reads at, instead of filling memory.
const PROGRESS_BUFFER: usize = 32;

/// How the HTTP endpoint behaves.
///
/// By default it mounts at `/mcp`, answers requests with a single JSON object,
/// and rejects any request carrying an `Origin` header. The origin default is
/// deliberate: browsers always send `Origin`, so refusing it blocks DNS-rebinding
/// attacks against a locally bound server, while non-browser MCP clients omit it.
#[derive(Clone, Debug)]
pub struct HttpConfig {
    path: String,
    allowed_origins: Vec<String>,
    allow_any_origin: bool,
    streaming: bool,
}

impl Default for HttpConfig {
    fn default() -> Self {
        Self::new()
    }
}

impl HttpConfig {
    /// A configuration mounting `/mcp`, answering JSON, allowing no `Origin`.
    pub fn new() -> Self {
        Self {
            path: DEFAULT_PATH.to_owned(),
            allowed_origins: Vec::new(),
            allow_any_origin: false,
            streaming: false,
        }
    }

    /// Sets the endpoint path, which must start with `/`.
    pub fn with_path(mut self, path: impl Into<String>) -> Self {
        self.path = path.into();
        self
    }

    /// Allows exactly these `Origin` values, such as `http://localhost:3000`.
    pub fn with_allowed_origins<I, S>(mut self, origins: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.allowed_origins = origins.into_iter().map(Into::into).collect();
        self
    }

    /// Allows every `Origin`, disabling DNS-rebinding protection.
    ///
    /// Only use this behind an authenticating proxy or in a trusted network.
    pub fn allow_any_origin(mut self) -> Self {
        self.allow_any_origin = true;
        self
    }

    /// Answers requests with an SSE stream instead of a single JSON object.
    ///
    /// Both shapes are legal for every request. Streaming exists so
    /// request-scoped notifications can precede the final response; until this
    /// crate produces those, the stream carries exactly the response and closes.
    pub fn with_streaming(mut self, streaming: bool) -> Self {
        self.streaming = streaming;
        self
    }
}

/// The shared handler state: the tool surface plus its HTTP configuration.
struct HttpState {
    server: Arc<Server>,
    config: HttpConfig,
}

/// Mounts the MCP endpoint at `/mcp` with default configuration.
///
/// Merge the result into an application router; with Golden's bootstrap that is
/// `golden_boot::run_with(port, initializer, |router| router.merge(http::router(server)))`.
pub fn router(server: Arc<Server>) -> Router {
    router_with(server, HttpConfig::new())
}

/// Mounts the MCP endpoint according to `config`.
pub fn router_with(server: Arc<Server>, config: HttpConfig) -> Router {
    let path = config.path.clone();
    let state = Arc::new(HttpState { server, config });
    Router::new()
        .route(&path, post(handle_post))
        .with_state(state)
}

/// Answers one POST: origin check, decode, header validation, dispatch.
async fn handle_post(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
    body: Bytes,
) -> HttpResponse {
    if let Err(error) = check_origin(&headers, &state.config) {
        return json_error(StatusCode::FORBIDDEN, error);
    }

    let wire = match serde_json::from_slice::<Value>(&body) {
        Ok(value) => value,
        Err(error) => {
            return json_error(
                StatusCode::BAD_REQUEST,
                RpcError::new(PARSE_ERROR, error.to_string()),
            );
        }
    };
    // Don't let untagged deserialization turn an invalid request id into a notification.
    let has_id = wire.get("id").is_some();
    let id = wire
        .get("id")
        .and_then(|value| crate::protocol::jsonrpc::Id::deserialize(value).ok());
    let request = match serde_json::from_value::<Message>(wire) {
        Ok(Message::Request(request)) => request,
        Ok(Message::Notification(_)) if !has_id => return StatusCode::ACCEPTED.into_response(),
        _ => {
            let error = RpcError::invalid_request("expected a JSON-RPC request or notification");
            let Some(id) = id else {
                return json_error(StatusCode::BAD_REQUEST, error);
            };
            return json_response(StatusCode::BAD_REQUEST, &Response::error(id, error));
        }
    };

    if let Err(error) = validate_headers(&headers, &request, &state.server) {
        return json_response(StatusCode::BAD_REQUEST, &Response::error(request.id, error));
    }

    // A reported call needs its notifications on the wire before the response,
    // so the handling runs concurrently with the stream that carries them. Only
    // a streaming transport can do this; over JSON there is nowhere to put them.
    if state.config.streaming
        && let Some(token) = progress_token(&request)
    {
        return reported_sse(&state.server, request, token);
    }

    let response = state.server.handle(request).await;
    let status = status_for(&response);
    if state.config.streaming {
        sse_response(status, &response)
    } else {
        json_response(status, &response)
    }
}

/// The progress token a `tools/call` asked to be reported under.
fn progress_token(request: &Request) -> Option<ProgressToken> {
    if request.method != METHOD_CALL_TOOL {
        return None;
    }
    let params = request.params.as_ref()?;
    let meta = params.get("_meta")?.as_object()?;
    serde_json::from_value(meta.get("progressToken")?.clone()).ok()
}

/// Streams a call's progress notifications, then its response, then closes.
///
/// The response terminates the stream, as the specification asks. Status is 200:
/// a failure is reported in the JSON-RPC body, which is only known once the call
/// finishes, and SSE headers are already sent by then.
fn reported_sse(server: &Arc<Server>, request: Request, token: ProgressToken) -> HttpResponse {
    let (tx, rx) = mpsc::channel(PROGRESS_BUFFER);
    let server = Arc::clone(server);
    // The response body owns this set: dropping the SSE stream aborts the call.
    let mut handling = tokio::task::JoinSet::new();
    let id = request.id.clone();
    handling.spawn(async move {
        server
            .handle_reported(request, Some(Reporter::new(token, tx)))
            .await
    });

    // Progress first, then the response as the final event. Unfolding over the
    // receiver keeps the order without buffering the whole call.
    let events = stream::unfold(
        (rx, handling, id),
        |(mut rx, mut handling, id)| async move {
            match rx.recv().await {
                Some(note) => Some((event_of(&note), (rx, handling, id))),
                // The reporter dropped: the call is done, so emit its response.
                None => {
                    let response = handling.join_next().await?.unwrap_or_else(|_| {
                        Response::error(id.clone(), RpcError::internal("request handler failed"))
                    });
                    Some((event_of(&response), (rx, handling, id)))
                }
            }
        },
    );
    (
        StatusCode::OK,
        [(HEADER_ACCEL_BUFFERING, "no")],
        Sse::new(events),
    )
        .into_response()
}

/// Serializes one message as an SSE event, dropping it if it cannot encode.
fn event_of<T: serde::Serialize>(message: &T) -> Result<Event, std::convert::Infallible> {
    Ok(match serde_json::to_string(message) {
        Ok(payload) => Event::default().data(payload),
        // An unserializable message is skipped rather than ending the stream:
        // the response still has to arrive.
        Err(_) => Event::default().comment("unencodable message skipped"),
    })
}

/// Rejects a browser origin that was not explicitly allowed.
fn check_origin(headers: &HeaderMap, config: &HttpConfig) -> Result<(), RpcError> {
    let Some(origin) = headers.get(axum::http::header::ORIGIN) else {
        return Ok(());
    };
    let Ok(origin) = origin.to_str() else {
        return Err(RpcError::invalid_request(
            "Origin header is not valid ASCII",
        ));
    };
    if config.allow_any_origin
        || config
            .allowed_origins
            .iter()
            .any(|allowed| allowed == origin)
    {
        return Ok(());
    }
    Err(RpcError::invalid_request(format!(
        "Origin `{origin}` is not allowed"
    )))
}

/// Enforces the header/body agreement the specification requires.
///
/// Order matters: a version that disagrees with the body is a header mismatch,
/// while a version that agrees but is unsupported is an unsupported-version
/// error listing what this server does speak.
fn validate_headers(
    headers: &HeaderMap,
    request: &Request,
    server: &Server,
) -> Result<(), RpcError> {
    // Validate required fields before committing the HTTP status for SSE.
    let params = request
        .params
        .as_ref()
        .ok_or_else(|| RpcError::invalid_params("missing params"))?;
    let meta = params
        .get("_meta")
        .and_then(Value::as_object)
        .ok_or_else(|| RpcError::invalid_params("missing or invalid _meta"))?;
    let body_version = meta
        .get(META_PROTOCOL_VERSION)
        .and_then(Value::as_str)
        .ok_or_else(|| RpcError::invalid_params("missing or invalid protocolVersion"))?;
    if !meta
        .get(META_CLIENT_CAPABILITIES)
        .is_some_and(Value::is_object)
    {
        return Err(RpcError::invalid_params(
            "missing or invalid clientCapabilities",
        ));
    }
    let version = required_header(headers, HEADER_PROTOCOL_VERSION)?;
    if version != body_version {
        return Err(RpcError::new(
            HEADER_MISMATCH,
            format!(
                "Header mismatch: {HEADER_PROTOCOL_VERSION} header value '{version}' \
                 does not match body value '{body_version}'"
            ),
        ));
    }
    if version != PROTOCOL_VERSION {
        return Err(RpcError::unsupported_version(
            version,
            vec![PROTOCOL_VERSION.to_owned()],
        ));
    }

    let method = required_header(headers, HEADER_METHOD)?;
    if method != request.method {
        return Err(RpcError::new(
            HEADER_MISMATCH,
            format!(
                "Header mismatch: {HEADER_METHOD} header value '{method}' \
                 does not match body value '{}'",
                request.method
            ),
        ));
    }

    // Only the methods this server implements carry a mirrored name.
    if request.method == METHOD_CALL_TOOL {
        let body_name = params
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| RpcError::invalid_params("missing or invalid tool name"))?;
        let header_name = required_header(headers, HEADER_NAME)?;
        let decoded = decode_header_value(header_name).ok_or_else(|| {
            RpcError::new(
                HEADER_MISMATCH,
                format!("{HEADER_NAME} header is not valid Base64 sentinel encoding"),
            )
        })?;
        if decoded != body_name {
            return Err(RpcError::new(
                HEADER_MISMATCH,
                format!(
                    "Header mismatch: {HEADER_NAME} header value '{decoded}' \
                     does not match body value '{body_name}'"
                ),
            ));
        }
        validate_param_headers(headers, request, server)?;
    }
    Ok(())
}

/// Enforces the `Mcp-Param-*` agreement for a call's designated arguments.
///
/// A header the tool designates must be present exactly when the argument carries
/// a value, and must agree with it after decoding. An unrecognized `Mcp-Param-*`
/// header is forwarded and ignored, as HTTP semantics require of an intermediary;
/// only a *recognized* one is validated.
fn validate_param_headers(
    headers: &HeaderMap,
    request: &Request,
    server: &Server,
) -> Result<(), RpcError> {
    let params = request.params.as_ref();
    let Some(name) = params
        .and_then(|params| params.get("name"))
        .and_then(Value::as_str)
    else {
        return Ok(());
    };
    let Some(schema) = server.input_schema(name) else {
        // An unknown tool is the handler's error to report, not a header problem.
        return Ok(());
    };
    // A schema this server itself advertises should always be valid; if it is not,
    // no header can be demanded from it, so nothing is enforced.
    let Ok(designated) = header_params(&schema) else {
        return Ok(());
    };
    let empty = Value::Object(serde_json::Map::new());
    let arguments = params
        .and_then(|params| params.get("arguments"))
        .unwrap_or(&empty);

    for param in designated {
        let header = format!("{HEADER_PARAM_PREFIX}{}", param.name);
        let body_value = param.value_in(arguments);
        let found = headers.get(header.as_str());
        match (found, body_value) {
            (None, None) => continue,
            (None, Some(_)) => {
                return Err(RpcError::new(
                    HEADER_MISMATCH,
                    format!("required header `{header}` is missing"),
                ));
            }
            (Some(_), None) => {
                return Err(RpcError::new(
                    HEADER_MISMATCH,
                    format!(
                        "Header mismatch: {header} is present but the argument is \
                         absent or null"
                    ),
                ));
            }
            (Some(raw), Some(expected)) => {
                let raw = raw.to_str().map_err(|_| {
                    RpcError::new(
                        HEADER_MISMATCH,
                        format!("header `{header}` is not valid ASCII"),
                    )
                })?;
                let decoded = decode_header_value(raw).ok_or_else(|| {
                    RpcError::new(
                        HEADER_MISMATCH,
                        format!("{header} header is not valid Base64 sentinel encoding"),
                    )
                })?;
                if !agrees(&decoded, expected) {
                    return Err(RpcError::new(
                        HEADER_MISMATCH,
                        format!(
                            "Header mismatch: {header} header value '{decoded}' \
                             does not match body value '{expected}'"
                        ),
                    ));
                }
            }
        }
    }
    Ok(())
}

/// Whether a decoded header value agrees with the argument it mirrors.
///
/// Integers compare numerically, so `42.0` in the body matches a `42` header; the
/// specification asks for this because JSON numbers carry no int/float distinction.
fn agrees(decoded: &str, expected: &Value) -> bool {
    if let Some(int) = expected.as_i64() {
        return is_safe_integer(int)
            && decoded.parse::<i64>().is_ok_and(|mirrored| mirrored == int);
    }
    if let Some(float) = expected.as_f64()
        && let Ok(mirrored) = decoded.parse::<f64>()
    {
        return mirrored == float;
    }
    HeaderParam::render(expected).is_some_and(|rendered| rendered == decoded)
}

/// Reads a required header as a string, reporting a mismatch when absent.
fn required_header<'a>(headers: &'a HeaderMap, name: &str) -> Result<&'a str, RpcError> {
    headers
        .get(name)
        .ok_or_else(|| {
            RpcError::new(
                HEADER_MISMATCH,
                format!("required header `{name}` is missing"),
            )
        })?
        .to_str()
        .map_err(|_| {
            RpcError::new(
                HEADER_MISMATCH,
                format!("header `{name}` is not valid ASCII"),
            )
        })
}

/// The HTTP status the specification assigns to this outcome.
///
/// Malformed requests have already been rejected before dispatch. In particular,
/// an unknown tool can still return INVALID_PARAMS in a successful HTTP exchange.
fn status_for(response: &Response) -> StatusCode {
    match &response.outcome {
        Outcome::Result(_) => StatusCode::OK,
        Outcome::Error(error) => match error.code {
            METHOD_NOT_FOUND => StatusCode::NOT_FOUND,
            UNSUPPORTED_PROTOCOL_VERSION | HEADER_MISMATCH => StatusCode::BAD_REQUEST,
            _ => StatusCode::OK,
        },
    }
}

/// Serializes a response as a single JSON object.
fn json_response(status: StatusCode, response: &Response) -> HttpResponse {
    (status, axum::Json(response)).into_response()
}

/// Serializes an id-less error, used when the request could not be read.
fn json_error(status: StatusCode, error: RpcError) -> HttpResponse {
    json_response(status, &Response::error_without_id(error))
}

/// Wraps the response in a single-event SSE stream that then closes.
///
/// `X-Accel-Buffering: no` keeps reverse proxies from holding the event back.
/// No keep-alive is set: the stream ends immediately after the response, and
/// keep-alive comments only matter for long-lived streams.
fn sse_response(status: StatusCode, response: &Response) -> HttpResponse {
    let payload = match serde_json::to_string(response) {
        Ok(payload) => payload,
        Err(error) => {
            return json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                RpcError::internal(error.to_string()),
            );
        }
    };
    let stream =
        stream::once(
            async move { Ok::<_, std::convert::Infallible>(Event::default().data(payload)) },
        );
    // `Sse` sets `Content-Type: text/event-stream` itself; only the proxy hint is
    // added here, so it cannot be overridden.
    (status, [(HEADER_ACCEL_BUFFERING, "no")], Sse::new(stream)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::async_trait;
    use crate::protocol::http::{
        ACCEPT_BOTH, CONTENT_TYPE_JSON, CONTENT_TYPE_SSE, encode_header_value,
    };
    use crate::protocol::jsonrpc::Id;
    use crate::tool::{Tool, ToolError, ToolSpec};
    use axum::http::header::CONTENT_TYPE;
    use serde_json::json;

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
        let body = Bytes::from(
            json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }).to_string(),
        );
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
        let response =
            handle_post(State(state()), headers(METHOD_CALL_TOOL, Some(name)), body).await;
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
        let response =
            handle_post(State(sql_state()), h, sql_body(json!({ "region": "上海" }))).await;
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
}
