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

use crate::Error;
use crate::async_trait;
use crate::client::Client;
use crate::client::Progress;
use crate::client::subscription::{SUBSCRIPTION_BUFFER, SubscriptionEvent};
use crate::protocol::headers::{HeaderParam, header_params, is_safe_integer};
use crate::protocol::http::{
    ACCEPT_BOTH, CONTENT_TYPE_SSE, HEADER_METHOD, HEADER_NAME, HEADER_PARAM_PREFIX,
    HEADER_PROTOCOL_VERSION, encode_header_value,
};
use crate::protocol::jsonrpc::{Id, Message, Notification, Outcome, Request, Response};
use crate::protocol::legacy::LEGACY_PROTOCOL_VERSION;
use crate::protocol::notifications::{METHOD_PROGRESS, ProgressParams, ServerNotification};
use crate::protocol::types::{META_PROTOCOL_VERSION, METHOD_CALL_TOOL, PROTOCOL_VERSION};
use crate::transport::exchange::Exchange;
use tokio::sync::mpsc;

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

    async fn listen(
        &self,
        params: crate::protocol::subscriptions::ListenParams,
    ) -> Result<(Id, mpsc::Receiver<SubscriptionEvent>), Error> {
        let id = Id::Number(self.next_id.fetch_add(1, Ordering::Relaxed));
        let request = crate::protocol::jsonrpc::Request::new(
            id.clone(),
            crate::protocol::subscriptions::METHOD_LISTEN,
            serde_json::to_value(params)?
                .as_object()
                .cloned()
                .unwrap_or_default(),
        );
        let body = serde_json::to_value(&request)?;
        let response = self
            .send(body, request.method.as_str(), request.params.as_ref())
            .await?;
        let status = response.status();
        let streaming = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.starts_with(CONTENT_TYPE_SSE));
        if !streaming {
            // A rejected listen (bad version or params) answers as a plain
            // JSON error rather than opening a stream.
            let bytes = response
                .bytes()
                .await
                .map_err(|error| Error::Network(error.to_string()))?;
            if let Ok(parsed) = serde_json::from_slice::<Response>(&bytes) {
                return match parsed.outcome {
                    Outcome::Result(value) => {
                        // A non-streaming result cannot be a live subscription.
                        Err(Error::Protocol {
                            code: crate::protocol::jsonrpc::INVALID_REQUEST,
                            message: "server answered subscriptions/listen without a stream"
                                .to_owned(),
                            data: Some(value),
                        })
                    }
                    Outcome::Error(error) => Err(Error::from(error)),
                };
            }
            return Err(Error::Http {
                status: status.as_u16(),
                message: String::from_utf8_lossy(&bytes).into_owned(),
            });
        }

        let (tx, rx) = mpsc::channel(SUBSCRIPTION_BUFFER);
        let id_for_task = id.clone();
        tokio::spawn(async move {
            read_subscription_stream(response, id_for_task, tx).await;
        });
        Ok((id, rx))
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

/// Reads a listen's SSE response, routing notifications to the subscriber.
///
/// The acknowledgement and every change are forwarded as
/// [`SubscriptionEvent::Notification`]; the closing `ListenResult` ends the
/// stream as [`SubscriptionEvent::Closed`] and the task returns. An abrupt
/// transport end simply drops the sender, so the subscriber sees `None`.
async fn read_subscription_stream(
    response: reqwest::Response,
    id: Id,
    tx: mpsc::Sender<SubscriptionEvent>,
) {
    let mut events = response.bytes_stream().eventsource();
    while let Some(event) = events.next().await {
        let Ok(event) = event else {
            return;
        };
        if event.data.is_empty() {
            continue;
        }
        let Ok(message) = serde_json::from_str::<Message>(&event.data) else {
            continue;
        };
        match message {
            Message::Notification(note) => {
                let decoded = ServerNotification::from_notification(note);
                // Only the stream this task owns is forwarded; anything else
                // belongs to a different request on this connection.
                if decoded.subscription_id() == Some(&id)
                    && tx
                        .send(SubscriptionEvent::Notification(decoded))
                        .await
                        .is_err()
                {
                    // The subscriber dropped: nothing more to send.
                    return;
                }
            }
            Message::Response(parsed) => {
                if parsed.id.as_ref() != Some(&id) {
                    continue;
                }
                // The closing result ends the stream.
                let _ = tx.send(SubscriptionEvent::Closed).await;
                return;
            }
            Message::Request(_) => {}
        }
    }
}

/// End-to-end tests over a real TCP socket: this crate's axum server on one side
/// and this crate's reqwest client on the other. Nothing here is mocked, so it
/// exercises header mirroring, content negotiation and SSE framing for real.
#[cfg(all(test, feature = "http-server"))]
mod integration;
