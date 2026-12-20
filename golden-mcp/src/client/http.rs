//! The Streamable HTTP client transport: one POST per JSON-RPC message.
//!
//! Unlike stdio there is no long-lived connection to correlate: each request is
//! its own POST and the answer arrives in that response, either as a single JSON
//! object or as an SSE stream scoped to the request. Both shapes are accepted, as
//! the specification requires of clients.
//!
//! SSE is parsed by [`eventsource_stream`], not hand-written framing. Request
//! notifications that precede the final response — `notifications/progress` in
//! particular — are delivered to the installed
//! [`ProgressHandler`](crate::client::ProgressHandler); other notifications are skipped.
//!
//! Cancellation needs no message here: dropping the response stream *is* the
//! signal, so a timed-out request simply stops being polled. `notifications/cancelled`
//! is a stdio-only mechanism in this revision.
//!
//! ```ignore
//! use golden_mcp::client::Client;
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let client = std::sync::Arc::new(Client::http("http://127.0.0.1:8080/mcp")?);
//! let tools = client.tools().await?;
//! # Ok(())
//! # }
//! ```

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use eventsource_stream::Eventsource;
use futures_util::StreamExt;
use serde_json::{Map, Value};
use tokio::time::timeout;

use super::Client;
use super::exchange::Exchange;
use super::progress::Progress;
use crate::Error;
use crate::async_trait;
use crate::protocol::headers::{HeaderParam, header_params, is_safe_integer};
use crate::protocol::http::{
    ACCEPT_BOTH, CONTENT_TYPE_SSE, HEADER_METHOD, HEADER_NAME, HEADER_PARAM_PREFIX,
    HEADER_PROTOCOL_VERSION, encode_header_value,
};
use crate::protocol::jsonrpc::{Id, Message, Notification, Outcome, Request, Response};
use crate::protocol::legacy::LEGACY_PROTOCOL_VERSION;
use crate::protocol::notifications::{METHOD_PROGRESS, ProgressParams};
use crate::protocol::types::{META_PROTOCOL_VERSION, METHOD_CALL_TOOL, PROTOCOL_VERSION};

/// Streamable HTTP: every message is a POST to one endpoint.
pub(crate) struct HttpExchange {
    http: reqwest::Client,
    url: String,
    next_id: AtomicI64,
    /// The schemas of listed tools, so a call can mirror `x-mcp-header` arguments.
    ///
    /// Populated by [`Client::tools`](Client::tools); a call made without listing
    /// first simply carries no parameter headers, since the annotations are only
    /// knowable from the advertisement.
    schemas: Mutex<BTreeMap<String, Value>>,
    /// Where request-scoped progress goes, when a handler is installed.
    progress: OnceLock<Arc<Progress>>,
}

impl Client {
    /// Builds a client speaking Streamable HTTP to `url`, the full MCP endpoint.
    ///
    /// The URL must include the endpoint path, such as
    /// `http://127.0.0.1:8080/mcp`. Dialect negotiation works exactly as it does
    /// over stdio: the client probes `server/discover` and falls back to the
    /// legacy `initialize` handshake when the peer does not speak this revision.
    ///
    /// Fails only if the underlying HTTP client cannot be built (for example
    /// when TLS support cannot initialize).
    pub fn http(url: impl Into<String>) -> Result<Self, Error> {
        let http = reqwest::Client::builder()
            .build()
            .map_err(|error| Error::Network(error.to_string()))?;
        Ok(Self::http_with(url, http))
    }

    /// Builds a Streamable HTTP client over a caller-configured `reqwest` client.
    ///
    /// Use this to supply authorization headers, a proxy, custom TLS roots or
    /// connection pooling; the MCP layer only adds the protocol headers.
    pub fn http_with(url: impl Into<String>, http: reqwest::Client) -> Self {
        Self::from_exchange(std::sync::Arc::new(HttpExchange {
            http,
            url: url.into(),
            next_id: AtomicI64::new(1),
            schemas: Mutex::new(BTreeMap::new()),
            progress: OnceLock::new(),
        }))
    }
}

#[async_trait]
impl Exchange for HttpExchange {
    async fn request(
        &self,
        method: &str,
        params: Map<String, Value>,
        deadline: Duration,
    ) -> Result<Value, Error> {
        let id = Id::Number(self.next_id.fetch_add(1, Ordering::Relaxed));
        let request = Request::new(id.clone(), method, params);
        let body = serde_json::to_value(&request)?;
        match timeout(
            deadline,
            self.exchange(body, method, &request.params, Some(&id)),
        )
        .await
        {
            Ok(result) => result,
            // Dropping the future closes the response stream, which this
            // revision defines as cancellation of the request.
            Err(_) => Err(Error::Timeout),
        }
    }

    async fn notify(&self, notification: Notification) -> Result<(), Error> {
        let method = notification.method.clone();
        let body = serde_json::to_value(&notification)?;
        let response = self.send(body, &method, None).await?;
        let status = response.status();
        if status == reqwest::StatusCode::ACCEPTED {
            return Ok(());
        }
        // A rejected notification may still carry a JSON-RPC error body.
        Err(self.failure(response).await)
    }

    fn mirrors_headers(&self) -> bool {
        true
    }

    fn remember_schema(&self, name: &str, schema: &Value) {
        self.lock().insert(name.to_owned(), schema.clone());
    }

    fn set_progress(&self, progress: Arc<Progress>) {
        let _ = self.progress.set(progress);
    }
}

impl HttpExchange {
    /// Posts one message and decodes the response addressed to `id`.
    async fn exchange(
        &self,
        body: Value,
        method: &str,
        params: &Option<Map<String, Value>>,
        id: Option<&Id>,
    ) -> Result<Value, Error> {
        let response = self.send(body, method, params.as_ref()).await?;
        let status = response.status();
        let streaming = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.starts_with(CONTENT_TYPE_SSE));

        if streaming {
            return self.read_stream(response, id).await;
        }

        let bytes = response
            .bytes()
            .await
            .map_err(|error| Error::Network(error.to_string()))?;
        // A JSON-RPC body is authoritative even on a failure status: unknown
        // method arrives as 404 and an unsupported version as 400, and callers
        // act on the code rather than the status.
        if let Ok(parsed) = serde_json::from_slice::<Response>(&bytes) {
            if parsed.id.as_ref() != id
                && !(parsed.id.is_none() && matches!(parsed.outcome, Outcome::Error(_)))
            {
                return Err(Error::ResponseIdMismatch);
            }
            return match parsed.outcome {
                Outcome::Result(value) => Ok(value),
                Outcome::Error(error) => Err(Error::from(error)),
            };
        }
        Err(Error::Http {
            status: status.as_u16(),
            message: String::from_utf8_lossy(&bytes).into_owned(),
        })
    }

    /// Sends one POST with the mirrored protocol headers.
    async fn send(
        &self,
        body: Value,
        method: &str,
        params: Option<&Map<String, Value>>,
    ) -> Result<reqwest::Response, Error> {
        let mut request = self
            .http
            .post(&self.url)
            .header(reqwest::header::ACCEPT, ACCEPT_BOTH)
            .header(HEADER_PROTOCOL_VERSION, Self::version_of(params))
            .header(HEADER_METHOD, method);

        // `Mcp-Name` mirrors the call target when the method carries one.
        if let Some(name) = params
            .and_then(|params| params.get("name").or_else(|| params.get("uri")))
            .and_then(Value::as_str)
        {
            request = request.header(HEADER_NAME, encode_header_value(name));
        }

        for (header, value) in self.param_headers(method, params) {
            request = request.header(header, value);
        }

        request
            .json(&body)
            .send()
            .await
            .map_err(|error| Error::Network(error.to_string()))
    }

    /// The `Mcp-Param-*` headers a call owes, from the tool's cached schema.
    ///
    /// A parameter absent from the arguments, or present as `null`, omits its
    /// header rather than sending an empty one. Values are rendered by type and
    /// then encoded, so non-ASCII cannot inject header syntax.
    fn param_headers(
        &self,
        method: &str,
        params: Option<&Map<String, Value>>,
    ) -> Vec<(String, String)> {
        if method != METHOD_CALL_TOOL {
            return Vec::new();
        }
        let Some(params) = params else {
            return Vec::new();
        };
        let Some(name) = params.get("name").and_then(Value::as_str) else {
            return Vec::new();
        };
        let empty = Value::Object(Map::new());
        let arguments = params.get("arguments").unwrap_or(&empty);
        let schema = self.lock().get(name).cloned();
        let Some(schema) = schema else {
            return Vec::new();
        };
        // Listing already rejected invalid annotations, so a failure here means
        // the schema changed underneath us; send no parameter headers rather than
        // guess, and let the server's mismatch report drive a re-list.
        let Ok(designated) = header_params(&schema) else {
            return Vec::new();
        };
        let mut headers = Vec::new();
        for param in designated {
            let Some(value) = param.value_in(arguments) else {
                continue;
            };
            // An out-of-range integer has no faithful header form; omitting it is
            // safer than mirroring a value an intermediary would round.
            if let Some(int) = value.as_i64()
                && !is_safe_integer(int)
            {
                continue;
            }
            let Some(rendered) = HeaderParam::render(value) else {
                continue;
            };
            headers.push((
                format!("{HEADER_PARAM_PREFIX}{}", param.name),
                encode_header_value(&rendered),
            ));
        }
        headers
    }

    /// Locks the schema cache, recovering from a poisoned lock rather than
    /// panicking: a panic elsewhere must not wedge every later call.
    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Value>> {
        self.schemas
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The version to declare in the header, which must agree with the body.
    ///
    /// Stateless params carry it in `_meta`; legacy params have no `_meta`, so
    /// the negotiated legacy version is declared instead. This client only ever
    /// declares the native version, so its presence is enough to distinguish the
    /// two dialects.
    fn version_of(params: Option<&Map<String, Value>>) -> &'static str {
        let declared = params
            .and_then(|params| params.get("_meta"))
            .and_then(Value::as_object)
            .and_then(|meta| meta.get(META_PROTOCOL_VERSION))
            .and_then(Value::as_str);
        if declared.is_some() {
            PROTOCOL_VERSION
        } else {
            LEGACY_PROTOCOL_VERSION
        }
    }

    /// Reads an SSE response stream until the response for `id` arrives.
    async fn read_stream(
        &self,
        response: reqwest::Response,
        id: Option<&Id>,
    ) -> Result<Value, Error> {
        let mut events = response.bytes_stream().eventsource();
        while let Some(event) = events.next().await {
            let event = event.map_err(|error| Error::Network(error.to_string()))?;
            if event.data.is_empty() {
                continue;
            }
            let Ok(message) = serde_json::from_str::<Message>(&event.data) else {
                continue;
            };
            match message {
                Message::Response(parsed) => {
                    if parsed.id.as_ref() != id {
                        continue;
                    }
                    return match parsed.outcome {
                        Outcome::Result(value) => Ok(value),
                        Outcome::Error(error) => Err(Error::from(error)),
                    };
                }
                // Request-scoped notifications precede the response on this stream.
                Message::Notification(note) => {
                    if note.method != METHOD_PROGRESS {
                        continue;
                    }
                    let Some(progress) = self.progress.get() else {
                        continue;
                    };
                    let Some(params) = note.params else { continue };
                    if let Ok(update) =
                        serde_json::from_value::<ProgressParams>(Value::Object(params))
                    {
                        progress.deliver(update).await;
                    }
                }
                // A server must not send requests on this stream.
                Message::Request(_) => {}
            }
        }
        Err(Error::TransportClosed)
    }

    /// Describes a failed exchange, preferring a JSON-RPC error body if present.
    async fn failure(&self, response: reqwest::Response) -> Error {
        let status = response.status();
        match response.bytes().await {
            Ok(bytes) => {
                if let Ok(parsed) = serde_json::from_slice::<Response>(&bytes)
                    && let Outcome::Error(error) = parsed.outcome
                {
                    return Error::from(error);
                }
                Error::Http {
                    status: status.as_u16(),
                    message: String::from_utf8_lossy(&bytes).into_owned(),
                }
            }
            Err(error) => Error::Network(error.to_string()),
        }
    }
}

/// End-to-end tests over a real TCP socket: this crate's axum server on one side
/// and this crate's reqwest client on the other. Nothing here is mocked, so it
/// exercises header mirroring, content negotiation and SSE framing for real.
#[cfg(all(test, feature = "http-server"))]
mod integration {
    use super::*;
    use crate::client::ProgressHandler;
    use crate::protocol::types::PROTOCOL_VERSION;
    use crate::server::http::{HttpConfig, router_with};
    use crate::server::{Server, http};
    use crate::tool::{Tool, ToolError, ToolSpec};
    use axum::response::IntoResponse;
    use serde_json::json;
    use std::sync::Arc;
    use tokio::task::JoinHandle;

    #[tokio::test]
    async fn json_response_must_match_the_request_id() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let app = axum::Router::new().route(
            "/mcp",
            axum::routing::post(|| async {
                axum::Json(json!({"jsonrpc":"2.0","id":999,"result":{}}))
            }),
        );
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let result = Client::http(url).unwrap().discover().await;
        task.abort();
        assert!(matches!(result, Err(Error::ResponseIdMismatch)));
    }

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

    /// Serves `config` on an ephemeral localhost port, returning the MCP URL.
    async fn spawn_http(server: Server, config: HttpConfig) -> (String, JoinHandle<()>) {
        let app = router_with(Arc::new(server), config);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (format!("http://{address}/mcp"), handle)
    }

    #[tokio::test]
    async fn discovery_listing_and_calling_work_over_real_http() {
        let (url, handle) = spawn_http(server(), HttpConfig::new()).await;
        let client = Arc::new(Client::http(url).unwrap());

        let discovered = client.discover().await.unwrap();
        assert_eq!(discovered.fields.supported_versions, vec![PROTOCOL_VERSION]);

        let tools = client.tools().await.unwrap();
        let names: Vec<_> = tools.iter().map(|t| t.spec().name.to_string()).collect();
        assert_eq!(names, vec!["boom", "echo"]);

        // The kernel tool contract works unchanged over HTTP.
        let echo = tools.iter().find(|t| t.spec().name == "echo").unwrap();
        assert_eq!(
            echo.call(json!({ "text": "over http" })).await.unwrap(),
            "over http"
        );

        let boom = tools.iter().find(|t| t.spec().name == "boom").unwrap();
        let error = boom.call(json!({})).await.expect_err("the tool fails");
        assert!(matches!(error, ToolError::Execution { .. }));

        handle.abort();
    }

    #[tokio::test]
    async fn an_sse_server_is_understood_by_the_same_client() {
        let (url, handle) = spawn_http(server(), HttpConfig::new().with_streaming(true)).await;
        let client = Arc::new(Client::http(url).unwrap());

        let discovered = client.discover().await.unwrap();
        assert_eq!(discovered.fields.supported_versions, vec![PROTOCOL_VERSION]);

        let tools = client.tools().await.unwrap();
        let echo = tools.iter().find(|t| t.spec().name == "echo").unwrap();
        assert_eq!(
            echo.call(json!({ "text": "streamed" })).await.unwrap(),
            "streamed"
        );

        handle.abort();
    }

    #[tokio::test]
    async fn an_unknown_tool_is_a_protocol_error_not_an_http_error() {
        let (url, handle) = spawn_http(server(), HttpConfig::new()).await;
        let client = Client::http(url).unwrap();
        let error = client
            .call_tool("nope", json!({}))
            .await
            .expect_err("unknown tool");
        assert!(matches!(error, Error::Protocol { .. }));
        handle.abort();
    }

    #[tokio::test]
    async fn an_unknown_method_arrives_as_404_with_a_json_rpc_body() {
        let (url, handle) = spawn_http(server(), HttpConfig::new()).await;
        // `resources/list` is not implemented; the server must answer 404 with a
        // JSON-RPC error, which the client surfaces as a typed protocol error.
        let exchange = HttpExchange {
            http: reqwest::Client::new(),
            url,
            next_id: AtomicI64::new(1),
            schemas: Mutex::new(BTreeMap::new()),
            progress: OnceLock::new(),
        };
        let mut params = Map::new();
        params.insert(
            "_meta".to_owned(),
            json!({
                META_PROTOCOL_VERSION: PROTOCOL_VERSION,
                "io.modelcontextprotocol/clientCapabilities": {}
            }),
        );
        let error = exchange
            .request("resources/list", params, Duration::from_secs(5))
            .await
            .expect_err("not implemented");
        assert!(matches!(
            error,
            Error::Protocol {
                code: crate::protocol::jsonrpc::METHOD_NOT_FOUND,
                ..
            }
        ));
        handle.abort();
    }

    #[tokio::test]
    async fn get_and_delete_are_method_not_allowed() {
        let (url, handle) = spawn_http(server(), HttpConfig::new()).await;
        let http = reqwest::Client::new();
        assert_eq!(http.get(&url).send().await.unwrap().status(), 405);
        assert_eq!(http.delete(&url).send().await.unwrap().status(), 405);
        handle.abort();
    }

    #[tokio::test]
    async fn a_browser_origin_is_refused_by_default() {
        let (url, handle) = spawn_http(server(), HttpConfig::new()).await;
        let response = reqwest::Client::new()
            .post(&url)
            .header(reqwest::header::ORIGIN, "https://evil.example")
            .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {} }))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 403);
        handle.abort();
    }

    #[tokio::test]
    async fn a_custom_path_is_honored() {
        let app = http::router_with(Arc::new(server()), HttpConfig::new().with_path("/rpc"));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let client = Client::http(format!("http://{address}/rpc")).unwrap();
        assert!(client.discover().await.is_ok());
        handle.abort();
    }

    #[tokio::test]
    async fn auto_mode_falls_back_to_a_legacy_http_peer() {
        // A pre-2026-07-28 HTTP server: it rejects the modern probe with a bare
        // 404 (no JSON-RPC body) and speaks the `initialize` handshake instead.
        // This exercises the client's backward-compatibility rule over real TCP,
        // which the in-process duplex tests cannot cover.
        let app = axum::Router::new().route(
            "/mcp",
            axum::routing::post(|body: axum::body::Bytes| async move {
                let value: Value = serde_json::from_slice(&body).unwrap();
                let method = value.get("method").and_then(Value::as_str).unwrap_or("");
                let id = value.get("id").cloned().unwrap_or(Value::Null);
                match method {
                    // Bare 4xx with an empty body: the client must fall back.
                    "server/discover" => (axum::http::StatusCode::NOT_FOUND, "").into_response(),
                    "initialize" => axum::Json(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "protocolVersion": LEGACY_PROTOCOL_VERSION,
                            "capabilities": { "tools": {} },
                            "serverInfo": { "name": "legacy-peer", "version": "0.0.1" }
                        }
                    }))
                    .into_response(),
                    "notifications/initialized" => axum::http::StatusCode::ACCEPTED.into_response(),
                    "tools/list" => axum::Json(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "tools": [{
                                "name": "echo",
                                "description": "Echo text.",
                                "inputSchema": { "type": "object" }
                            }]
                        }
                    }))
                    .into_response(),
                    "tools/call" => axum::Json(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "content": [{ "type": "text", "text": "legacy ok" }],
                            "isError": false
                        }
                    }))
                    .into_response(),
                    other => panic!("unexpected method on legacy peer: {other}"),
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let client = Arc::new(Client::http(format!("http://{address}/mcp")).unwrap());
        let discovered = client.discover().await.unwrap();
        assert_eq!(
            discovered.fields.supported_versions,
            vec![LEGACY_PROTOCOL_VERSION]
        );

        let tools = client.tools().await.unwrap();
        let names: Vec<_> = tools.iter().map(|t| t.spec().name.to_string()).collect();
        assert_eq!(names, vec!["echo"]);
        assert_eq!(tools[0].call(json!({})).await.unwrap(), "legacy ok");

        handle.abort();
    }

    /// The multi round-trip flow over real HTTP: each attempt is its own POST,
    /// so nothing but the echoed state ties them together. The peer is written
    /// by hand because this crate's server cannot produce `input_required` yet.
    #[tokio::test]
    async fn input_required_is_fulfilled_across_separate_posts() {
        use crate::client::ElicitationHandler;
        use crate::protocol::mrtr::{
            ElicitParams, ElicitResult, InputRequest, InputRequests, InputRequiredResult,
        };
        use crate::protocol::types::{CacheHint, CallToolResult, DiscoverResult};
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct City;

        #[async_trait]
        impl ElicitationHandler for City {
            async fn elicit(&self, _params: &ElicitParams) -> Result<ElicitResult, Error> {
                let mut content = Map::new();
                content.insert("city".to_owned(), json!("Paris"));
                Ok(ElicitResult::accept(content))
            }
        }

        let calls = Arc::new(AtomicUsize::new(0));
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let app = axum::Router::new().route(
            "/mcp",
            axum::routing::post({
                let calls = Arc::clone(&calls);
                let seen = Arc::clone(&seen);
                move |body: axum::body::Bytes| {
                    let calls = Arc::clone(&calls);
                    let seen = Arc::clone(&seen);
                    async move {
                        let value: Value = serde_json::from_slice(&body).unwrap();
                        seen.lock().unwrap().push(value.clone());
                        let id = value["id"].clone();
                        let result = match value["method"].as_str().unwrap_or("") {
                            "server/discover" => serde_json::to_value(DiscoverResult::new(
                                vec![PROTOCOL_VERSION.to_owned()],
                                crate::protocol::types::ServerCapabilities::default(),
                                CacheHint::no_cache(),
                            ))
                            .unwrap(),
                            "tools/call" => {
                                if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                                    let mut requests = InputRequests::new();
                                    requests.insert(
                                        "ask-1".to_owned(),
                                        InputRequest::Elicit {
                                            params: ElicitParams::form(
                                                "Which city?",
                                                json!({ "type": "object" }),
                                            ),
                                        },
                                    );
                                    serde_json::to_value(InputRequiredResult::new(
                                        requests,
                                        Some("opaque-blob".to_owned()),
                                    ))
                                    .unwrap()
                                } else {
                                    serde_json::to_value(CallToolResult::text("booked")).unwrap()
                                }
                            }
                            other => panic!("unexpected method: {other}"),
                        };
                        axum::Json(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let client = Client::http(format!("http://{address}/mcp"))
            .unwrap()
            .with_elicitation(Arc::new(City));
        let result = client.call_tool("book_flight", json!({})).await.unwrap();
        assert_eq!(result.fields.content[0].as_text(), Some("booked"));

        let attempts: Vec<_> = seen
            .lock()
            .unwrap()
            .iter()
            .filter(|entry| entry["method"] == "tools/call")
            .cloned()
            .collect();
        assert_eq!(attempts.len(), 2);
        assert_ne!(attempts[0]["id"], attempts[1]["id"]);
        assert_eq!(attempts[1]["params"]["requestState"], "opaque-blob");
        assert_eq!(
            attempts[1]["params"]["inputResponses"]["ask-1"]["content"]["city"],
            "Paris"
        );

        handle.abort();
    }

    /// A tool whose arguments are designated for header mirroring.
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
                        "nested": {
                            "type": "object",
                            "properties": {
                                "tenant": { "type": "string", "x-mcp-header": "Tenant" }
                            }
                        },
                        "query": { "type": "string" }
                    }
                }),
            )
        }

        async fn call(&self, _args: Value) -> Result<String, ToolError> {
            Ok("rows".to_owned())
        }
    }

    /// A tool whose annotation is invalid: `number` may not be mirrored.
    struct BadHeader;

    #[async_trait]
    impl Tool for BadHeader {
        fn spec(&self) -> ToolSpec {
            ToolSpec::new(
                "bad_header",
                "Invalid annotation.",
                json!({
                    "type": "object",
                    "properties": {
                        "ratio": { "type": "number", "x-mcp-header": "Ratio" }
                    }
                }),
            )
        }

        async fn call(&self, _args: Value) -> Result<String, ToolError> {
            Ok("never listed".to_owned())
        }
    }

    #[tokio::test]
    async fn designated_arguments_are_mirrored_and_accepted_by_our_server() {
        let server = Server::new(vec![Arc::new(Sql) as Arc<dyn Tool>]).unwrap();
        let (url, handle) = spawn_http(server, HttpConfig::new()).await;
        let client = Arc::new(Client::http(url).unwrap());
        let tools = client.tools().await.unwrap();
        assert_eq!(tools.len(), 1);

        // The server validates every designated header against the body, so a
        // successful call proves the client mirrored them correctly.
        let text = tools[0]
            .call(json!({
                "region": "us-west1",
                "limit": 42,
                "dry": true,
                "nested": { "tenant": "acme" },
                "query": "SELECT 1"
            }))
            .await
            .unwrap();
        assert_eq!(text, "rows");

        // Absent and null arguments omit their headers rather than sending blanks.
        assert_eq!(
            tools[0].call(json!({ "query": "SELECT 1" })).await.unwrap(),
            "rows"
        );
        assert_eq!(
            tools[0]
                .call(json!({ "region": null, "query": "SELECT 1" }))
                .await
                .unwrap(),
            "rows"
        );
        // Non-ASCII travels Base64-encoded and is decoded before comparison.
        assert_eq!(
            tools[0].call(json!({ "region": "上海" })).await.unwrap(),
            "rows"
        );

        drop(tools);
        drop(client);
        handle.abort();
    }

    /// A hand-written peer recording the exact headers, so the assertions check
    /// the wire bytes rather than inferring them from our own server accepting.
    #[tokio::test]
    async fn the_exact_param_headers_go_on_the_wire() {
        use crate::protocol::types::{
            CacheHint, CallToolResult, DiscoverResult, ServerCapabilities,
        };

        /// The mirrored headers of each request, in arrival order.
        type Mirrored = Arc<Mutex<Vec<Vec<(String, String)>>>>;

        let seen: Mirrored = Arc::new(Mutex::new(Vec::new()));
        let recorder = Arc::clone(&seen);
        let app = axum::Router::new().route(
            "/mcp",
            axum::routing::post(
                move |headers: axum::http::HeaderMap, body: axum::body::Bytes| {
                    let recorder = Arc::clone(&recorder);
                    async move {
                        let value: Value = serde_json::from_slice(&body).unwrap();
                        let mut mirrored: Vec<_> = headers
                            .iter()
                            .filter(|(name, _)| name.as_str().starts_with(HEADER_PARAM_PREFIX))
                            .map(|(name, value)| {
                                (name.to_string(), value.to_str().unwrap().to_owned())
                            })
                            .collect();
                        mirrored.sort();
                        recorder.lock().unwrap().push(mirrored);
                        let id = value["id"].clone();
                        let result = match value["method"].as_str().unwrap_or("") {
                            "server/discover" => serde_json::to_value(DiscoverResult::new(
                                vec![PROTOCOL_VERSION.to_owned()],
                                ServerCapabilities::default(),
                                CacheHint::no_cache(),
                            ))
                            .unwrap(),
                            "tools/list" => json!({
                                "tools": [{
                                    "name": "execute_sql",
                                    "description": "Run a query.",
                                    "inputSchema": {
                                        "type": "object",
                                        "properties": {
                                            "region": {
                                                "type": "string", "x-mcp-header": "Region"
                                            },
                                            "limit": {
                                                "type": "integer", "x-mcp-header": "Limit"
                                            },
                                            "dry": {
                                                "type": "boolean", "x-mcp-header": "Dry"
                                            }
                                        }
                                    }
                                }]
                            }),
                            "tools/call" => {
                                serde_json::to_value(CallToolResult::text("rows")).unwrap()
                            }
                            other => panic!("unexpected method: {other}"),
                        };
                        axum::Json(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
                    }
                },
            ),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let client = Arc::new(Client::http(format!("http://{address}/mcp")).unwrap());
        let tools = client.tools().await.unwrap();
        tools[0]
            .call(json!({ "region": "us-west1", "limit": 42, "dry": false }))
            .await
            .unwrap();
        // Absent arguments must produce no headers at all.
        tools[0].call(json!({})).await.unwrap();

        let recorded = seen.lock().unwrap().clone();
        // discover, list, call, call — only the calls carry parameter headers.
        assert_eq!(recorded.len(), 4);
        assert!(recorded[0].is_empty());
        assert!(recorded[1].is_empty());
        assert_eq!(
            recorded[2],
            vec![
                ("mcp-param-dry".to_owned(), "false".to_owned()),
                ("mcp-param-limit".to_owned(), "42".to_owned()),
                ("mcp-param-region".to_owned(), "us-west1".to_owned()),
            ]
        );
        assert!(recorded[3].is_empty());

        drop(tools);
        drop(client);
        handle.abort();
    }

    /// A peer that rejects the first call for a header mismatch, then accepts it
    /// once the client has re-listed. The schema changes between listings, which
    /// is exactly the situation the specification's re-list rule addresses.
    #[tokio::test]
    async fn a_header_mismatch_triggers_a_re_list_and_one_retry() {
        use crate::protocol::jsonrpc::HEADER_MISMATCH;
        use crate::protocol::types::{
            CacheHint, CallToolResult, DiscoverResult, ServerCapabilities,
        };
        use std::sync::atomic::{AtomicUsize, Ordering};

        let calls = Arc::new(AtomicUsize::new(0));
        let lists = Arc::new(AtomicUsize::new(0));
        let app = axum::Router::new().route(
            "/mcp",
            axum::routing::post({
                let calls = Arc::clone(&calls);
                let lists = Arc::clone(&lists);
                move |body: axum::body::Bytes| {
                    let calls = Arc::clone(&calls);
                    let lists = Arc::clone(&lists);
                    async move {
                        let value: Value = serde_json::from_slice(&body).unwrap();
                        let id = value["id"].clone();
                        match value["method"].as_str().unwrap_or("") {
                            "server/discover" => {
                                let result = serde_json::to_value(DiscoverResult::new(
                                    vec![PROTOCOL_VERSION.to_owned()],
                                    ServerCapabilities::default(),
                                    CacheHint::no_cache(),
                                ))
                                .unwrap();
                                axum::Json(json!({
                                    "jsonrpc": "2.0", "id": id, "result": result
                                }))
                            }
                            "tools/list" => {
                                // The second listing adds a designated parameter.
                                let extra = if lists.fetch_add(1, Ordering::SeqCst) == 0 {
                                    json!({})
                                } else {
                                    json!({ "region": {
                                        "type": "string", "x-mcp-header": "Region"
                                    } })
                                };
                                let mut properties = json!({ "query": { "type": "string" } });
                                properties.as_object_mut().unwrap().extend(
                                    extra.as_object().unwrap().clone(),
                                );
                                axum::Json(json!({
                                    "jsonrpc": "2.0", "id": id,
                                    "result": { "tools": [{
                                        "name": "execute_sql",
                                        "description": "Run a query.",
                                        "inputSchema": {
                                            "type": "object", "properties": properties
                                        }
                                    }] }
                                }))
                            }
                            "tools/call" => {
                                if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                                    axum::Json(json!({
                                        "jsonrpc": "2.0", "id": id,
                                        "error": {
                                            "code": HEADER_MISMATCH,
                                            "message": "required header `mcp-param-region` is missing"
                                        }
                                    }))
                                } else {
                                    // The retry must now carry the header.
                                    let result =
                                        serde_json::to_value(CallToolResult::text("rows")).unwrap();
                                    axum::Json(json!({
                                        "jsonrpc": "2.0", "id": id, "result": result
                                    }))
                                }
                            }
                            other => panic!("unexpected method: {other}"),
                        }
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let client = Arc::new(Client::http(format!("http://{address}/mcp")).unwrap());
        let tools = client.tools().await.unwrap();
        let text = tools[0]
            .call(json!({ "region": "us-west1", "query": "SELECT 1" }))
            .await
            .unwrap();
        assert_eq!(text, "rows");
        assert_eq!(lists.load(Ordering::SeqCst), 2, "the schema was re-read");
        assert_eq!(calls.load(Ordering::SeqCst), 2, "the call was retried once");

        drop(tools);
        drop(client);
        handle.abort();
    }

    /// A re-list triggered by a header mismatch must replace the cached listing,
    /// not leave the disproved one to expire. Otherwise the next `tools()` would
    /// hand back the very schema the server just rejected.
    #[tokio::test]
    async fn a_mismatch_re_list_replaces_the_cached_listing() {
        use crate::protocol::jsonrpc::HEADER_MISMATCH;
        use crate::protocol::types::{
            CacheHint, CallToolResult, DiscoverResult, ServerCapabilities,
        };
        use std::sync::atomic::{AtomicUsize, Ordering};

        let calls = Arc::new(AtomicUsize::new(0));
        let lists = Arc::new(AtomicUsize::new(0));
        let app = axum::Router::new().route(
            "/mcp",
            axum::routing::post({
                let calls = Arc::clone(&calls);
                let lists = Arc::clone(&lists);
                move |headers: axum::http::HeaderMap, body: axum::body::Bytes| {
                    let calls = Arc::clone(&calls);
                    let lists = Arc::clone(&lists);
                    async move {
                        let value: Value = serde_json::from_slice(&body).unwrap();
                        let id = value["id"].clone();
                        match value["method"].as_str().unwrap_or("") {
                            "server/discover" => {
                                let result = serde_json::to_value(DiscoverResult::new(
                                    vec![PROTOCOL_VERSION.to_owned()],
                                    ServerCapabilities::default(),
                                    // A long hint: without an explicit replacement
                                    // the stale listing would survive the retry.
                                    CacheHint {
                                        ttl_ms: 60_000,
                                        cache_scope: crate::protocol::types::CacheScope::Public,
                                    },
                                ))
                                .unwrap();
                                axum::Json(json!({
                                    "jsonrpc": "2.0", "id": id, "result": result
                                }))
                            }
                            "tools/list" => {
                                let listed = lists.fetch_add(1, Ordering::SeqCst);
                                // The first listing designates nothing; later ones
                                // designate `region`, and say so for a long time.
                                let properties = if listed == 0 {
                                    json!({ "query": { "type": "string" } })
                                } else {
                                    json!({
                                        "query": { "type": "string" },
                                        "region": {
                                            "type": "string", "x-mcp-header": "Region"
                                        }
                                    })
                                };
                                axum::Json(json!({
                                    "jsonrpc": "2.0", "id": id,
                                    "result": {
                                        "ttlMs": 60_000,
                                        "cacheScope": "public",
                                        "tools": [{
                                            "name": "execute_sql",
                                            "description": "Run a query.",
                                            "inputSchema": {
                                                "type": "object", "properties": properties
                                            }
                                        }]
                                    }
                                }))
                            }
                            "tools/call" => {
                                let attempt = calls.fetch_add(1, Ordering::SeqCst);
                                // What matters is the header, not the body: the body
                                // always carries `region` here.
                                let mirrored = headers.get("mcp-param-region").is_some();
                                // Reject while the client still mirrors nothing.
                                if attempt == 0 && !mirrored {
                                    axum::Json(json!({
                                        "jsonrpc": "2.0", "id": id,
                                        "error": {
                                            "code": HEADER_MISMATCH,
                                            "message": "required header `mcp-param-region` is missing"
                                        }
                                    }))
                                } else {
                                    let result =
                                        serde_json::to_value(CallToolResult::text("rows")).unwrap();
                                    axum::Json(json!({
                                        "jsonrpc": "2.0", "id": id, "result": result
                                    }))
                                }
                            }
                            other => panic!("unexpected method: {other}"),
                        }
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let client = Arc::new(Client::http(format!("http://{address}/mcp")).unwrap());
        let tools = client.tools().await.unwrap();
        let arguments = json!({ "region": "us-west1", "query": "SELECT 1" });
        assert_eq!(tools[0].call(arguments.clone()).await.unwrap(), "rows");

        // The listing was fetched twice: once initially, once for the re-list.
        assert_eq!(lists.load(Ordering::SeqCst), 2);
        // A fresh `tools()` is served from the replaced cache, so the spec it
        // hands out must describe the *new* schema. Asserting on the schema is
        // what pins this down: mirroring reads a separate schema store, so a
        // successful call alone would not notice a stale listing.
        let refreshed = client.tools().await.unwrap();
        assert!(
            refreshed[0].spec().input_schema["properties"]["region"]["x-mcp-header"]
                == json!("Region"),
            "the cached listing was replaced, not left stale"
        );
        assert_eq!(refreshed[0].call(arguments).await.unwrap(), "rows");
        assert_eq!(
            lists.load(Ordering::SeqCst),
            2,
            "the replaced listing was served from cache"
        );
        // Three POSTs in total: the rejected first attempt, its successful retry,
        // and the second call — which needed no retry of its own.
        assert_eq!(
            calls.load(Ordering::SeqCst),
            3,
            "the second call needed no retry"
        );

        drop(refreshed);
        drop(tools);
        drop(client);
        handle.abort();
    }

    #[tokio::test]
    async fn an_invalid_annotation_excludes_only_that_tool() {
        let server = Server::new(vec![
            Arc::new(Echo) as Arc<dyn Tool>,
            Arc::new(BadHeader),
            Arc::new(Sql),
        ])
        .unwrap();
        let (url, handle) = spawn_http(server, HttpConfig::new()).await;
        let client = Arc::new(Client::http(url).unwrap());
        let tools = client.tools().await.unwrap();
        let names: Vec<_> = tools.iter().map(|t| t.spec().name.to_string()).collect();
        assert_eq!(names, vec!["echo", "execute_sql"]);
        drop(tools);
        drop(client);
        handle.abort();
    }

    #[tokio::test]
    async fn stdio_ignores_an_invalid_annotation() {
        // The exclusion rule is specific to Streamable HTTP; over stdio the same
        // tool stays usable because no headers are involved.
        use crate::server::serve;
        use crate::transport::{Connection, Role};
        use tokio::io::{duplex, split};

        let server = Server::new(vec![Arc::new(BadHeader) as Arc<dyn Tool>]).unwrap();
        let (a, b) = duplex(64 * 1024);
        let (ar, aw) = split(a);
        let (br, bw) = split(b);
        let client = Arc::new(crate::client::Client::new(Connection::client(ar, aw)));
        let peer = tokio::spawn(serve(
            Connection::new(br, bw, Role::Server),
            Arc::new(server),
        ));
        let tools = client.tools().await.unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].spec().name, "bad_header");
        assert_eq!(
            tools[0].call(json!({ "ratio": 0.5 })).await.unwrap(),
            "never listed"
        );
        drop(tools);
        drop(client);
        peer.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn a_request_times_out_when_the_peer_never_answers() {
        // A listener that accepts but never responds: the deadline must fire.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let (_socket, _) = listener.accept().await.unwrap();
            std::future::pending::<()>().await;
        });
        let client = Client::http(format!("http://{address}/mcp"))
            .unwrap()
            .with_timeout(Duration::from_millis(100));
        let error = client.discover().await.expect_err("no answer");
        assert!(matches!(error, Error::Timeout));
        handle.abort();
    }

    /// Records progress updates, in arrival order.
    struct Recorder(std::sync::Mutex<Vec<f64>>);

    #[async_trait]
    impl ProgressHandler for Recorder {
        async fn progress(&self, update: &crate::protocol::notifications::ProgressParams) {
            self.0.lock().unwrap().push(update.progress);
        }
    }

    /// Reports two steps, then answers.
    struct Steps;

    #[async_trait]
    impl Tool for Steps {
        fn spec(&self) -> ToolSpec {
            ToolSpec::new("steps", "Reports progress.", json!({ "type": "object" }))
        }

        async fn call(&self, _args: Value) -> Result<String, ToolError> {
            for done in 1..=2 {
                crate::server::report_progress(done as f64, Some(2.0), Some("step")).await;
            }
            Ok("done".to_owned())
        }
    }

    #[tokio::test]
    async fn progress_arrives_over_the_sse_response_stream() {
        let server = Server::new(vec![Arc::new(Steps) as Arc<dyn Tool>]).unwrap();
        let (url, handle) = spawn_http(server, HttpConfig::new().with_streaming(true)).await;
        let recorder = Arc::new(Recorder(std::sync::Mutex::new(Vec::new())));
        let client = Arc::new(
            Client::http(url)
                .unwrap()
                .with_progress(Arc::clone(&recorder) as Arc<dyn ProgressHandler>),
        );

        let result = client.call_tool("steps", json!({})).await.unwrap();
        assert!(!result.fields.is_error);

        assert_eq!(
            recorder.0.lock().unwrap().clone(),
            vec![1.0, 2.0],
            "progress flows on the request's own SSE stream before the result"
        );
        handle.abort();
    }
}
