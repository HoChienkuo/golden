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

mod headers;
mod sse;

use crate::protocol::jsonrpc::{
    HEADER_MISMATCH, METHOD_NOT_FOUND, Message, Outcome, PARSE_ERROR, Response, RpcError,
    UNSUPPORTED_PROTOCOL_VERSION,
};
use crate::server::Server;
use crate::transport::progress::progress_token;
use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response as HttpResponse};
use axum::routing::post;
use headers::validate_headers;
use serde::Deserialize;
use serde_json::Value;
use sse::{reported_sse, sse_response};
use std::sync::Arc;

/// The endpoint path a Streamable HTTP server exposes unless configured otherwise.
const DEFAULT_PATH: &str = "/mcp";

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

#[cfg(test)]
mod tests;
