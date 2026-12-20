//! The Streamable HTTP client transport: one POST per JSON-RPC message.
//!
//! Unlike stdio there is no long-lived connection to correlate: each request is
//! its own POST and the answer arrives in that response, either as a single JSON
//! object or as an SSE stream scoped to the request. Both shapes are accepted, as
//! the specification requires of clients.
//!
//! SSE is parsed by [`eventsource_stream`], not hand-written framing. Request
//! notifications that precede the final response are skipped — this client does
//! not consume notifications yet.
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

use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use eventsource_stream::Eventsource;
use futures_util::StreamExt;
use serde_json::{Map, Value};
use tokio::time::timeout;

use super::Client;
use super::exchange::Exchange;
use crate::Error;
use crate::async_trait;
use crate::protocol::http::{
    ACCEPT_BOTH, CONTENT_TYPE_SSE, HEADER_METHOD, HEADER_NAME, HEADER_PROTOCOL_VERSION,
    encode_header_value,
};
use crate::protocol::jsonrpc::{Id, Message, Notification, Outcome, Request, Response};
use crate::protocol::legacy::LEGACY_PROTOCOL_VERSION;
use crate::protocol::types::{META_PROTOCOL_VERSION, PROTOCOL_VERSION};

/// Streamable HTTP: every message is a POST to one endpoint.
pub(crate) struct HttpExchange {
    http: reqwest::Client,
    url: String,
    next_id: AtomicI64,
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

        request
            .json(&body)
            .send()
            .await
            .map_err(|error| Error::Network(error.to_string()))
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
            if let Message::Response(parsed) = message {
                if parsed.id.as_ref() != id {
                    continue;
                }
                return match parsed.outcome {
                    Outcome::Result(value) => Ok(value),
                    Outcome::Error(error) => Err(Error::from(error)),
                };
            }
            // Request-scoped notifications may precede the response; this client
            // does not consume them yet.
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
    use crate::protocol::types::PROTOCOL_VERSION;
    use crate::server::http::{HttpConfig, router_with};
    use crate::server::{Server, http};
    use crate::tool::{Tool, ToolError, ToolSpec};
    use axum::response::IntoResponse;
    use serde_json::json;
    use std::sync::Arc;
    use tokio::task::JoinHandle;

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
}
