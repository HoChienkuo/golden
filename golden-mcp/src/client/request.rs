//! The client core: dialect negotiation and method shaping over a transport.
//!
//! Protocol logic lives here; getting bytes to the peer belongs to an
//! [`Exchange`](super::exchange::Exchange). Stdio correlates ids over one
//! long-lived connection, while Streamable HTTP carries each request in its own
//! POST — both satisfy the same seam, so this code is written once.
//!
//! Protocol dialect is resolved once per connection ([`Mode`]): the stateless
//! revision declares version and capabilities in every request's `_meta`, while
//! the legacy `2025-06-18` revision negotiates them through `initialize` and
//! then sends bare parameters. After resolution, each method shapes its params
//! and reads results accordingly.
//!
//! A call may answer `input_required` instead of a result. With an
//! [`ElicitationHandler`] installed the client gathers the answers and retries,
//! echoing the server's opaque state verbatim; each attempt is its own request
//! with its own id, so the flow stays stateless.
//!
//! A call may report progress while it runs: with a [`ProgressHandler`]
//! installed, each attempt advertises a fresh `progressToken` in its `_meta`
//! and the transport delivers matching `notifications/progress` to the handler
//! until the attempt completes.
//!
//! Other server notifications (subscriptions) are not consumed yet.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{Map, Value};
use tokio::io::AsyncRead;
use tokio::sync::OnceCell;

use super::RemoteTool;
use super::cache::{Cache, expiry};
use super::elicitation::ElicitationHandler;
use super::exchange::{Exchange, StdioExchange};
use super::progress::{Progress, ProgressHandler};
use crate::Error;
#[cfg(feature = "http-client")]
use crate::protocol::headers::header_params;
#[cfg(feature = "http-client")]
use crate::protocol::jsonrpc::HEADER_MISMATCH;
use crate::protocol::jsonrpc::{INVALID_PARAMS, INVALID_REQUEST, METHOD_NOT_FOUND};
use crate::protocol::legacy::{
    InitializeParams, InitializeResult, LEGACY_PROTOCOL_VERSION, METHOD_INITIALIZE,
    initialized_notification,
};
use crate::protocol::mrtr::{
    InputRequest, InputRequests, InputRequiredResult, InputResponse, InputResponseFields,
    InputResponses,
};
use crate::protocol::types::{
    CacheHint, CallToolParams, CallToolResult, DiscoverResult, ElicitationCapability,
    Implementation, ListToolsResult, METHOD_CALL_TOOL, METHOD_DISCOVER, METHOD_LIST_TOOLS,
    PROTOCOL_VERSION, PaginatedParams, ProgressToken, RequestMeta, RequestParams, ResultMeta,
    ResultType, Tool as WireTool,
};
use crate::transport::Connection;

/// How long a request waits for its response unless [`Client::with_timeout`] says otherwise.
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

/// How many attempts one call makes before giving up on `input_required`.
///
/// A server may re-ask indefinitely, so the bound is local policy rather than
/// anything the specification fixes.
const MAX_INPUT_ROUNDS: usize = 8;

/// Which protocol dialect the client should speak.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    /// Probe with `server/discover`; fall back to the legacy `initialize`
    /// handshake when the server does not know that method. The default.
    #[default]
    Auto,
    /// Speak only the stateless revision ([`PROTOCOL_VERSION`]).
    Stateless,
    /// Speak only the legacy revision ([`LEGACY_PROTOCOL_VERSION`]), opening
    /// with `initialize` and confirming with `notifications/initialized`.
    Legacy,
}

/// Retires a progress token when the attempt it guards leaves scope.
///
/// Held across the fallible send and decode, so any early return still marks
/// the token inactive and a report arriving afterwards is dropped.
struct TokenGuard<'a> {
    sink: Option<&'a Progress>,
    token: Option<&'a ProgressToken>,
}

impl<'a> TokenGuard<'a> {
    fn new(sink: Option<&'a Progress>, token: Option<&'a ProgressToken>) -> Self {
        Self { sink, token }
    }
}

impl Drop for TokenGuard<'_> {
    fn drop(&mut self) {
        if let (Some(sink), Some(token)) = (self.sink, self.token) {
            sink.finish(token);
        }
    }
}

/// The outcome of dialect resolution, cached for the connection's lifetime.
struct Resolved {
    /// Whether requests use the legacy dialect (bare params, no `_meta`).
    legacy: bool,
    /// The server's `initialize` answer, when a handshake happened. Used to
    /// synthesize [`Client::discover`] in legacy mode.
    init: Option<InitializeResult>,
}

/// An MCP client over one connection, speaking either protocol revision.
///
/// Share it as `Arc<Client>` to list tools ([`Client::tools`]) and call them; each
/// returned [`RemoteTool`] holds a clone of the handle. By default the client
/// probes for the stateless revision and falls back to legacy `initialize`
/// negotiation; pin the dialect with [`Client::with_mode`].
pub struct Client {
    exchange: Arc<dyn Exchange>,
    timeout: Duration,
    info: Implementation,
    mode: Mode,
    elicitation: Option<Arc<dyn ElicitationHandler>>,
    /// Where request-scoped progress goes, when a handler is installed.
    progress: Option<Arc<Progress>>,
    resolved: OnceCell<Resolved>,
    /// The last tool listing, while its freshness hint holds.
    tools_cache: Cache<Vec<WireTool>>,
    /// The last discovery answer, while its freshness hint holds.
    discover_cache: Cache<DiscoverResult>,
}

impl Client {
    /// Builds a client over `connection`, spawning its read loop.
    ///
    /// The read half must be `Send + 'static` because the loop runs as a task.
    pub fn new<R>(connection: Connection<R>) -> Self
    where
        R: AsyncRead + Unpin + Send + 'static,
    {
        Self::from_exchange(Arc::new(StdioExchange::new(connection)))
    }

    /// Builds a client over an arbitrary transport implementation.
    pub(crate) fn from_exchange(exchange: Arc<dyn Exchange>) -> Self {
        Self {
            exchange,
            timeout: DEFAULT_TIMEOUT,
            info: Implementation::new("golden-mcp", env!("CARGO_PKG_VERSION")),
            mode: Mode::Auto,
            elicitation: None,
            progress: None,
            resolved: OnceCell::new(),
            tools_cache: Cache::new(),
            discover_cache: Cache::new(),
        }
    }

    /// Sets how long each request waits before timing out and cancelling.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Sets the software identity reported in request `_meta` and `initialize`.
    pub fn with_info(mut self, info: Implementation) -> Self {
        self.info = info;
        self
    }

    /// Pins the protocol dialect, skipping [`Mode::Auto`] probing.
    pub fn with_mode(mut self, mode: Mode) -> Self {
        self.mode = mode;
        self
    }

    /// Answers the input a server requests mid-call through `handler`.
    ///
    /// Installing a handler declares the elicitation capability in every
    /// request's `_meta`, which is what permits a server to ask. Without one,
    /// an `input_required` result carrying real requests is a protocol error;
    /// load shedding (state but no requests) is still retried.
    pub fn with_elicitation(mut self, handler: Arc<dyn ElicitationHandler>) -> Self {
        self.elicitation = Some(handler);
        self
    }

    /// Reports progress on calls made through this client to `handler`.
    ///
    /// Installing a handler is what opts a call in: each attempt advertises a
    /// `progressToken` in its `_meta`, and the server may then report against
    /// it until that attempt completes. The token is unique to the attempt, so
    /// a retried call (after `input_required`) reports under a fresh token and
    /// the previous one stops being delivered. Without a handler no token is
    /// sent and the server has nothing to report under. The legacy revision
    /// has no `_meta`, so it carries no progress request.
    pub fn with_progress(mut self, handler: Arc<dyn ProgressHandler>) -> Self {
        let sink = Arc::new(Progress::new(handler));
        self.exchange.set_progress(Arc::clone(&sink));
        self.progress = Some(sink);
        self
    }

    /// Discards the cached discovery and tool listings.
    ///
    /// Both are otherwise reused until the server's `ttlMs` hint runs out. Call
    /// this when there is reason to believe the server changed sooner than its
    /// hint promised; the next read fetches again.
    pub fn invalidate_cache(&self) {
        self.tools_cache.clear();
        self.discover_cache.clear();
    }

    /// Discovers the server's supported versions and capabilities.
    ///
    /// The answer is reused while the server's `ttlMs` keeps it fresh, so a
    /// repeated call costs no round trip. In legacy mode it is synthesized from
    /// the cached `initialize` result, since `server/discover` does not exist in
    /// that revision and carries no hint to honor.
    pub async fn discover(&self) -> Result<DiscoverResult, Error> {
        let (resolved, probe) = self.resolve_with_probe().await?;
        if let Some(result) = probe {
            return Ok(result);
        }
        if resolved.legacy {
            let init = resolved.init.as_ref().expect("legacy resolution handshook");
            let mut result = DiscoverResult::new(
                vec![init.protocol_version.clone()],
                init.capabilities.clone(),
                CacheHint::no_cache(),
            );
            result.fields.instructions = init.instructions.clone();
            result.meta = Some(ResultMeta {
                server_info: Some(init.server_info.clone()),
                extra: Map::new(),
            });
            return Ok(result);
        }
        if let Some(cached) = self.discover_cache.load() {
            return Ok(cached);
        }
        self.fetch_discovery().await
    }

    async fn fetch_discovery(&self) -> Result<DiscoverResult, Error> {
        let mut params = RequestParams::new();
        params.meta = self.meta();
        let value = self.send_request(METHOD_DISCOVER, to_map(params)?).await?;
        let result: DiscoverResult = decode_complete(value)?;
        if let Some(expires_at) = expiry(result.fields.ttl_ms) {
            self.discover_cache.store(result.clone(), expires_at);
        }
        Ok(result)
    }

    /// Lists every tool, following `nextCursor` across pages.
    ///
    /// Listings are limited to 1,024 pages and 65,536 advertised tools.
    /// Repeated cursors or exceeding either limit return [`Error::Pagination`].
    ///
    /// Each tool becomes a [`RemoteTool`] sharing this client handle, ready to
    /// add to an agent's tool set.
    ///
    /// The listing is reused while the server's `ttlMs` keeps it fresh, so a
    /// repeated call costs no round trip; [`Client::invalidate_cache`] discards
    /// it early. Handles already handed out stay callable either way.
    ///
    /// Over Streamable HTTP a tool whose `x-mcp-header` annotations violate the
    /// specification is excluded and reported on stderr, so one malformed
    /// definition cannot take the usable tools down with it. Stdio ignores the
    /// annotations entirely.
    pub async fn tools(self: &Arc<Self>) -> Result<Vec<RemoteTool>, Error> {
        if let Some(cached) = self.tools_cache.load() {
            return Ok(self.wrap(&cached));
        }
        let (wire, expires_at) = self.list_tools_wire().await?;
        let tools = self.wrap(&wire);
        if let Some(expires_at) = expires_at {
            self.tools_cache.store(wire, expires_at);
        }
        Ok(tools)
    }

    /// Wraps advertisements as tools calling through this handle.
    fn wrap(self: &Arc<Self>, wire: &[WireTool]) -> Vec<RemoteTool> {
        wire.iter()
            .map(|tool| RemoteTool::new(Arc::clone(self), tool))
            .collect()
    }

    /// Fetches every page, keeping the usable advertisements and their freshness.
    ///
    /// Each page is independently cacheable and its clock starts when it arrives,
    /// so the assembled listing is fresh only while *every* page still is: the
    /// earliest deadline wins, and one immediately-stale page makes the whole
    /// listing uncacheable. Re-fetching from the first page also keeps the
    /// snapshot consistent, which resuming mid-list would not.
    async fn list_tools_wire(&self) -> Result<(Vec<WireTool>, Option<Instant>), Error> {
        let legacy = self.resolved().await?.legacy;
        let mut tools = Vec::new();
        let mut cursor: Option<String> = None;
        let mut expires_at: Option<Instant> = None;
        const MAX_PAGES: usize = 1024;
        const MAX_TOOLS: usize = 65_536;
        let mut seen = HashSet::new();
        let mut remaining = MAX_TOOLS;
        let mut cacheable = true;
        loop {
            let params = if legacy {
                let mut map = Map::new();
                if let Some(cursor) = &cursor {
                    map.insert("cursor".to_owned(), Value::String(cursor.clone()));
                }
                map
            } else {
                let mut params = PaginatedParams::new();
                params.meta = self.meta();
                params.cursor = cursor.clone();
                to_map(params)?
            };
            let value = self.send_request(METHOD_LIST_TOOLS, params).await?;
            let result: ListToolsResult = decode_complete(value)?;
            match expiry(result.fields.ttl_ms) {
                Some(page) => {
                    expires_at = Some(expires_at.map_or(page, |earlier| earlier.min(page)));
                }
                None => cacheable = false,
            }
            remaining = remaining
                .checked_sub(result.fields.tools.len())
                .ok_or(Error::Pagination("too many tools"))?;
            for wire in result.fields.tools {
                if self.advertises(&wire) {
                    tools.push(wire);
                }
            }
            match result.fields.next_cursor {
                Some(next) => {
                    if !seen.insert(next.clone()) {
                        return Err(Error::Pagination("repeated cursor"));
                    }
                    if seen.len() >= MAX_PAGES {
                        return Err(Error::Pagination("too many pages"));
                    }
                    cursor = Some(next);
                }
                None => break,
            }
        }
        Ok((tools, cacheable.then_some(expires_at).flatten()))
    }

    /// Calls a tool, returning its result with any in-band failure flag intact.
    ///
    /// Transport and protocol failures are [`Error`]; a tool that failed while
    /// running comes back as `Ok` with `is_error` set, so the caller decides how
    /// to surface it.
    ///
    /// An `input_required` answer is fulfilled through the handler installed by
    /// [`Client::with_elicitation`] and the call retried, up to a local bound of
    /// attempts ([`Error::TooManyRoundTrips`]). The legacy revision has no such
    /// flow, so there it stays an error.
    pub async fn call_tool(&self, name: &str, arguments: Value) -> Result<CallToolResult, Error> {
        let arguments = match arguments {
            Value::Object(map) => Some(map),
            Value::Null => None,
            _ => {
                return Err(Error::Protocol {
                    code: INVALID_PARAMS,
                    message: "tool arguments must be a JSON object".to_owned(),
                    data: None,
                });
            }
        };
        if self.resolved().await?.legacy {
            let mut map = Map::new();
            map.insert("name".to_owned(), Value::String(name.to_owned()));
            if let Some(arguments) = arguments {
                map.insert("arguments".to_owned(), Value::Object(arguments));
            }
            let value = self.send_request(METHOD_CALL_TOOL, map).await?;
            return decode_complete(value);
        }

        // Each attempt is a fresh request: the exchange allocates a new id, which
        // is what the specification requires of a retry. Only the answers and the
        // server's opaque state carry over, and only into the next attempt.
        let mut retry = InputResponseFields::default();
        #[cfg(feature = "http-client")]
        let mut refreshed = false;
        for _ in 0..MAX_INPUT_ROUNDS {
            let mut params = match &arguments {
                Some(map) => CallToolParams::new(name, map.clone()),
                None => CallToolParams::without_arguments(name),
            };
            params.meta = self.meta();
            params.retry = retry.clone();
            // Each attempt opts in under a fresh token; the guard retires it on
            // every exit path, including early errors, so a late report is dropped.
            let token = match &self.progress {
                Some(sink) => {
                    let token = sink.begin();
                    params.meta.progress_token = Some(token.clone());
                    Some(token)
                }
                None => None,
            };
            let _retire = TokenGuard::new(self.progress.as_deref(), token.as_ref());
            let value = match self.send_request(METHOD_CALL_TOOL, to_map(params)?).await {
                Ok(value) => value,
                // A header mismatch means the mirrored arguments disagreed with
                // the body, usually because the schema changed since listing.
                // Re-read it and retry once; a second mismatch is a real failure.
                #[cfg(feature = "http-client")]
                Err(Error::Protocol { code, .. })
                    if code == HEADER_MISMATCH && !refreshed && self.exchange.mirrors_headers() =>
                {
                    self.refresh_schemas().await?;
                    refreshed = true;
                    continue;
                }
                Err(error) => return Err(error),
            };
            match classify_result(&value)? {
                ResultType::Complete(_) => return Ok(serde_json::from_value(value)?),
                ResultType::Other(name) => return Err(unrecognized_result_type(name)),
                ResultType::InputRequired(_) => {
                    let required: InputRequiredResult = serde_json::from_value(value)?;
                    let responses = match &required.input_requests {
                        Some(requests) => {
                            let handler = self
                                .elicitation
                                .as_ref()
                                .ok_or_else(no_elicitation_handler)?;
                            Some(fulfill(handler.as_ref(), requests).await?)
                        }
                        // Load shedding: the server asks for nothing, only that
                        // the call be retried later carrying its state.
                        None => None,
                    };
                    retry = InputResponseFields {
                        input_responses: responses,
                        request_state: required.request_state,
                    };
                }
            }
        }
        Err(Error::TooManyRoundTrips {
            limit: MAX_INPUT_ROUNDS,
        })
    }

    /// Re-reads the tool schemas after a header mismatch, so a retry can mirror
    /// the current annotations.
    ///
    /// The specification asks a client to re-list when a server rejects mirrored
    /// headers: the schema may have changed since the listing this client cached.
    /// That cached listing is what the mismatch disproves, so it is replaced by
    /// the fresh one rather than left to expire — otherwise the next [`Client::tools`]
    /// would hand back the very schemas the server just rejected. The caller's
    /// tool handles stay valid throughout.
    #[cfg(feature = "http-client")]
    async fn refresh_schemas(&self) -> Result<(), Error> {
        let (wire, expires_at) = self.list_tools_wire().await?;
        match expires_at {
            Some(expires_at) => self.tools_cache.store(wire, expires_at),
            None => self.tools_cache.clear(),
        }
        Ok(())
    }

    /// Whether an advertisement is usable on this transport, caching its schema.
    ///
    /// Streamable HTTP must exclude a tool whose `x-mcp-header` annotations are
    /// invalid; every other transport accepts it and needs no schema.
    fn advertises(&self, wire: &crate::protocol::types::Tool) -> bool {
        if !self.exchange.mirrors_headers() {
            return true;
        }
        #[cfg(feature = "http-client")]
        if let Err(reason) = header_params(&wire.input_schema) {
            eprintln!("[mcp client] rejecting tool `{}`: {reason}", wire.name);
            return false;
        }
        self.exchange
            .remember_schema(&wire.name, &wire.input_schema);
        true
    }

    /// Resolves the dialect once, caching the outcome for later calls.
    async fn resolved(&self) -> Result<&Resolved, Error> {
        Ok(self.resolve_with_probe().await?.0)
    }

    // Only the caller that performed the probe can use a zero-TTL result.
    async fn resolve_with_probe(&self) -> Result<(&Resolved, Option<DiscoverResult>), Error> {
        let mut probe = None;
        let resolved = self
            .resolved
            .get_or_try_init(|| self.negotiate(&mut probe))
            .await?;
        Ok((resolved, probe))
    }

    /// Chooses the dialect according to [`Mode`].
    async fn negotiate(&self, probe: &mut Option<DiscoverResult>) -> Result<Resolved, Error> {
        match self.mode {
            Mode::Stateless => Ok(Resolved {
                legacy: false,
                init: None,
            }),
            Mode::Legacy => self.handshake().await,
            Mode::Auto => {
                match self.fetch_discovery().await {
                    Ok(result) => {
                        *probe = Some(result);
                        Ok(Resolved {
                            legacy: false,
                            init: None,
                        })
                    }
                    // Only an unknown method means "stateless not spoken"; other
                    // errors are real failures and must not trigger a fallback.
                    Err(Error::Protocol { code, .. }) if code == METHOD_NOT_FOUND => {
                        self.handshake().await
                    }
                    // Over HTTP a pre-2026-07-28 server rejects the modern probe
                    // with a bare 4xx and no recognizable JSON-RPC error body,
                    // which surfaces as `Error::Http`. A modern server's 400/404
                    // always carries a JSON-RPC error and is handled above, so it
                    // never reaches this arm.
                    Err(Error::Http {
                        status: 400 | 404 | 405,
                        ..
                    }) => self.handshake().await,
                    Err(error) => Err(error),
                }
            }
        }
    }

    /// Performs the legacy `initialize` handshake and confirms it.
    async fn handshake(&self) -> Result<Resolved, Error> {
        let params = InitializeParams::new(self.info.clone());
        let value = self
            .send_request(METHOD_INITIALIZE, to_map(params)?)
            .await?;
        let init: InitializeResult = serde_json::from_value(value)?;
        match init.protocol_version.as_str() {
            LEGACY_PROTOCOL_VERSION => {
                tokio::time::timeout(
                    self.timeout,
                    self.exchange.notify(initialized_notification()),
                )
                .await
                .map_err(|_| Error::Timeout)??;
                Ok(Resolved {
                    legacy: true,
                    init: Some(init),
                })
            }
            // A server answering initialize with the native version speaks
            // stateless; no confirmation notification exists in that revision.
            PROTOCOL_VERSION => Ok(Resolved {
                legacy: false,
                init: Some(init),
            }),
            other => Err(Error::UnsupportedVersion {
                requested: other.to_owned(),
                supported: vec![
                    PROTOCOL_VERSION.to_owned(),
                    LEGACY_PROTOCOL_VERSION.to_owned(),
                ],
            }),
        }
    }

    /// Sends a request through the transport under the configured deadline.
    ///
    /// Parameters arrive already shaped for the resolved dialect; id allocation
    /// and correlation belong to the [`Exchange`].
    async fn send_request(&self, method: &str, params: Map<String, Value>) -> Result<Value, Error> {
        self.exchange.request(method, params, self.timeout).await
    }

    /// The request `_meta` declaring this client's version and identity.
    ///
    /// Capabilities are declared per request in this revision, so elicitation
    /// appears only once a handler can actually answer it.
    fn meta(&self) -> RequestMeta {
        let mut meta = RequestMeta::new().with_client_info(self.info.clone());
        if self.elicitation.is_some() {
            meta.client_capabilities.elicitation = Some(ElicitationCapability {
                form: Some(Map::new()),
                url: Some(Map::new()),
            });
        }
        meta
    }
}

/// Answers every request the server asked for, keyed by its own identifiers.
async fn fulfill(
    handler: &dyn ElicitationHandler,
    requests: &InputRequests,
) -> Result<InputResponses, Error> {
    let mut responses = InputResponses::new();
    for (key, request) in requests {
        let response = match request {
            InputRequest::Elicit { params } => InputResponse::Elicit(handler.elicit(params).await?),
            // Roots and sampling were deprecated; anything else is unfulfillable.
            InputRequest::Other(_) => {
                return Err(Error::Protocol {
                    code: INVALID_REQUEST,
                    message: "server requested an input kind this client cannot fulfill".to_owned(),
                    data: None,
                });
            }
        };
        responses.insert(key.clone(), response);
    }
    Ok(responses)
}

/// Serializes parameters into the object `Request::params` expects.
fn to_map<T: Serialize>(params: T) -> Result<Map<String, Value>, Error> {
    let value = serde_json::to_value(params)?;
    Ok(value.as_object().cloned().unwrap_or_default())
}

/// Reads a result's discriminator; an absent `resultType` means `complete`.
fn classify_result(value: &Value) -> Result<ResultType, Error> {
    match value.get("resultType") {
        Some(found) => Ok(serde_json::from_value::<ResultType>(found.clone())?),
        None => Ok(ResultType::complete()),
    }
}

/// The failure for a server asking for input nobody can gather.
fn no_elicitation_handler() -> Error {
    Error::Protocol {
        code: INVALID_REQUEST,
        message: "server requested input; this client has no elicitation handler".to_owned(),
        data: None,
    }
}

/// The failure for a result type this crate does not know, which must be invalid.
fn unrecognized_result_type(name: String) -> Error {
    Error::Protocol {
        code: INVALID_REQUEST,
        message: format!("unrecognized resultType: {name}"),
        data: None,
    }
}

/// Decode methods which do not support multi-round-trip input.
fn decode_complete<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, Error> {
    match classify_result(&value)? {
        ResultType::Complete(_) => Ok(serde_json::from_value(value)?),
        ResultType::InputRequired(_) => Err(no_elicitation_handler()),
        ResultType::Other(name) => Err(unrecognized_result_type(name)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_unrecognized_result_type_is_invalid() {
        let value = json!({ "resultType": "something_new", "content": [] });
        let error =
            decode_complete::<CallToolResult>(value).expect_err("unknown resultType is invalid");
        assert!(matches!(error, Error::Protocol { .. }));
        assert!(error.to_string().contains("something_new"));
    }

    #[test]
    fn input_required_is_reported_without_an_elicitation_handler() {
        let value = json!({ "resultType": "input_required", "requestState": "blob" });
        let error =
            decode_complete::<CallToolResult>(value).expect_err("input_required is not fulfilled");
        assert!(error.to_string().contains("elicitation"));
    }

    #[test]
    fn an_absent_result_type_reads_as_complete() {
        let value = json!({ "content": [{ "type": "text", "text": "hi" }] });
        let result = decode_complete::<CallToolResult>(value).expect("a complete call result");
        assert!(!result.fields.is_error);
        assert_eq!(result.fields.content[0].as_text(), Some("hi"));
    }

    #[tokio::test]
    async fn non_object_arguments_are_rejected_before_sending() {
        let (a, _b) = tokio::io::duplex(1024);
        let (ar, aw) = tokio::io::split(a);
        let client = Client::new(Connection::client(ar, aw));
        let error = client
            .call_tool("echo", json!([1, 2, 3]))
            .await
            .expect_err("an array is not a valid argument object");
        assert!(matches!(
            error,
            Error::Protocol {
                code: INVALID_PARAMS,
                ..
            }
        ));
    }
}

/// Integration tests exercising the client against this crate's own server over
/// an in-memory duplex stream, so no external process or network is needed.
#[cfg(all(test, feature = "server"))]
mod integration {
    use super::*;
    use crate::async_trait;
    use crate::protocol::jsonrpc::Notification;
    use crate::server::{Server, serve};
    use crate::tool::{Tool, ToolError, ToolSpec};
    use crate::transport::Role;
    use serde_json::json;
    use tokio::io::{duplex, split};
    use tokio::task::JoinHandle;

    #[tokio::test]
    async fn repeated_cursor_stops_listing() {
        use crate::protocol::{Message, Response};
        use crate::transport::Frame;
        let (a, b) = duplex(4096);
        let (ar, aw) = split(a);
        let (br, bw) = split(b);
        let client = Client::new(Connection::client(ar, aw)).with_mode(Mode::Stateless);
        let mut peer = Connection::server(br, bw);
        let reply = async {
            for _ in 0..2 {
                let Some(Frame::Message(Message::Request(req))) = peer.recv().await else {
                    panic!("missing request")
                };
                peer.send(Message::Response(Response::result(
                    req.id,
                    json!({"tools":[],"nextCursor":"same"}),
                )))
                .await
                .unwrap();
            }
        };
        let (result, ()) = tokio::join!(client.list_tools_wire(), reply);
        assert!(
            matches!(result, Err(Error::Pagination("repeated cursor"))),
            "{result:?}"
        );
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

    struct Named(&'static str);

    #[async_trait]
    impl Tool for Named {
        fn spec(&self) -> ToolSpec {
            ToolSpec::new(self.0, "A named tool.", json!({ "type": "object" }))
        }

        async fn call(&self, _args: Value) -> Result<String, ToolError> {
            Ok(self.0.to_owned())
        }
    }

    /// Connects a client to a server over a duplex pair, returning the shared
    /// client and the server task handle.
    fn connected(server: Server) -> (Arc<Client>, JoinHandle<Result<(), Error>>) {
        connected_with(server, DEFAULT_TIMEOUT)
    }

    /// Like [`connected`], but with an explicit request deadline.
    fn connected_with(
        server: Server,
        deadline: Duration,
    ) -> (Arc<Client>, JoinHandle<Result<(), Error>>) {
        connected_builder(server, |client| client.with_timeout(deadline))
    }

    /// Like [`connected`], but pinning the protocol dialect.
    fn connected_mode(server: Server, mode: Mode) -> (Arc<Client>, JoinHandle<Result<(), Error>>) {
        connected_builder(server, |client| client.with_mode(mode))
    }

    /// Builds the duplex pair, applying `configure` before the client is shared.
    fn connected_builder(
        server: Server,
        configure: impl FnOnce(Client) -> Client,
    ) -> (Arc<Client>, JoinHandle<Result<(), Error>>) {
        let (a, b) = duplex(64 * 1024);
        let (ar, aw) = split(a);
        let (br, bw) = split(b);
        let client = Arc::new(configure(Client::new(Connection::client(ar, aw))));
        let server_conn = Connection::new(br, bw, Role::Server);
        let handle = tokio::spawn(serve(server_conn, Arc::new(server)));
        (client, handle)
    }

    #[tokio::test]
    async fn discover_returns_the_server_capabilities() {
        let (client, handle) = connected(Server::new(vec![Arc::new(Echo)]).unwrap());
        let result = client.discover().await.unwrap();
        assert!(result.fields.capabilities.tools.is_some());
        assert_eq!(
            result.fields.supported_versions,
            vec![crate::protocol::PROTOCOL_VERSION]
        );
        drop(client);
        handle.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn tools_follows_the_cursor_across_pages() {
        let server = Server::new(vec![
            Arc::new(Named("alpha")) as Arc<dyn Tool>,
            Arc::new(Named("beta")),
            Arc::new(Named("gamma")),
        ])
        .unwrap()
        .with_page_size(1);
        let (client, handle) = connected(server);
        let tools = client.tools().await.unwrap();
        let names: Vec<_> = tools.iter().map(|t| t.spec().name.to_string()).collect();
        assert_eq!(names, vec!["alpha", "beta", "gamma"]);
        drop(client);
        drop(tools);
        handle.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn call_tool_returns_text_and_in_band_errors() {
        let (client, handle) =
            connected(Server::new(vec![Arc::new(Echo) as Arc<dyn Tool>, Arc::new(Boom)]).unwrap());

        let ok = client
            .call_tool("echo", json!({ "text": "hi mcp" }))
            .await
            .unwrap();
        assert!(!ok.fields.is_error);
        assert_eq!(ok.fields.content[0].as_text(), Some("hi mcp"));

        let failed = client.call_tool("boom", json!({})).await.unwrap();
        assert!(failed.fields.is_error);

        drop(client);
        handle.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn an_unknown_tool_name_is_a_protocol_error() {
        let (client, handle) = connected(Server::new(vec![Arc::new(Echo)]).unwrap());
        let error = client
            .call_tool("nope", json!({}))
            .await
            .expect_err("unknown tool");
        assert!(matches!(
            error,
            Error::Protocol {
                code: INVALID_PARAMS,
                ..
            }
        ));
        drop(client);
        handle.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn a_request_times_out_and_is_cancelled() {
        let (client, handle) = connected_with(
            Server::new(vec![Arc::new(Slow)]).unwrap(),
            Duration::from_millis(50),
        );
        let error = client
            .call_tool("slow", json!({}))
            .await
            .expect_err("times out");
        assert!(matches!(error, Error::Timeout));
        drop(client);
        handle.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn pinned_stateless_mode_skips_negotiation() {
        let (client, handle) =
            connected_mode(Server::new(vec![Arc::new(Echo)]).unwrap(), Mode::Stateless);
        let result = client.discover().await.unwrap();
        assert_eq!(
            result.fields.supported_versions,
            vec![crate::protocol::PROTOCOL_VERSION]
        );
        let ok = client
            .call_tool("echo", json!({ "text": "stateless" }))
            .await
            .unwrap();
        assert_eq!(ok.fields.content[0].as_text(), Some("stateless"));
        drop(client);
        handle.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn pinned_legacy_mode_lists_calls_and_synthesizes_discover() {
        let (client, handle) = connected_mode(
            Server::new(vec![Arc::new(Echo) as Arc<dyn Tool>, Arc::new(Boom)])
                .unwrap()
                .with_instructions("be concise"),
            Mode::Legacy,
        );

        // `server/discover` does not exist in this revision, so the answer is
        // rebuilt from the cached handshake.
        let discovered = client.discover().await.unwrap();
        assert_eq!(
            discovered.fields.supported_versions,
            vec![crate::protocol::LEGACY_PROTOCOL_VERSION]
        );
        assert!(discovered.fields.capabilities.tools.is_some());
        assert_eq!(
            discovered.fields.instructions.as_deref(),
            Some("be concise")
        );

        let tools = client.tools().await.unwrap();
        let names: Vec<_> = tools.iter().map(|t| t.spec().name.to_string()).collect();
        assert_eq!(names, vec!["boom", "echo"]);

        let ok = client
            .call_tool("echo", json!({ "text": "legacy" }))
            .await
            .unwrap();
        assert!(!ok.fields.is_error);
        assert_eq!(ok.fields.content[0].as_text(), Some("legacy"));

        let failed = client.call_tool("boom", json!({})).await.unwrap();
        assert!(failed.fields.is_error);

        drop(client);
        drop(tools);
        handle.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn auto_mode_resolves_stateless_against_our_server() {
        let (client, handle) = connected(Server::new(vec![Arc::new(Echo)]).unwrap());
        // The default probe succeeds, so no handshake is needed and the native
        // version is what the server advertises.
        let result = client.discover().await.unwrap();
        assert_eq!(
            result.fields.supported_versions,
            vec![crate::protocol::PROTOCOL_VERSION]
        );
        let tools = client.tools().await.unwrap();
        assert_eq!(tools.len(), 1);
        drop(client);
        drop(tools);
        handle.await.unwrap().unwrap();
    }

    /// Counts the methods a client actually puts on the wire.
    ///
    /// Freshness is about round trips avoided, so the assertion has to be on
    /// requests sent rather than on the values handed back.
    struct Counting {
        inner: Arc<dyn Exchange>,
        seen: Sent,
    }

    /// The methods a client sent, in order.
    type Sent = Arc<std::sync::Mutex<Vec<String>>>;

    #[async_trait]
    impl Exchange for Counting {
        async fn request(
            &self,
            method: &str,
            params: Map<String, Value>,
            deadline: Duration,
        ) -> Result<Value, Error> {
            self.seen.lock().unwrap().push(method.to_owned());
            self.inner.request(method, params, deadline).await
        }

        async fn notify(&self, notification: Notification) -> Result<(), Error> {
            self.inner.notify(notification).await
        }
    }

    /// Connects a client whose every request is recorded, over the same duplex
    /// pair the other integration tests use.
    fn counted(
        server: Server,
        configure: impl FnOnce(Client) -> Client,
    ) -> (Arc<Client>, Sent, JoinHandle<Result<(), Error>>) {
        let (a, b) = duplex(64 * 1024);
        let (ar, aw) = split(a);
        let (br, bw) = split(b);
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let exchange = Arc::new(Counting {
            inner: Arc::new(StdioExchange::new(Connection::client(ar, aw))),
            seen: Arc::clone(&seen),
        });
        let client = Arc::new(configure(Client::from_exchange(exchange)));
        let handle = tokio::spawn(serve(
            Connection::new(br, bw, Role::Server),
            Arc::new(server),
        ));
        (client, seen, handle)
    }

    /// How many times `method` was sent.
    fn count(seen: &Sent, method: &str) -> usize {
        seen.lock()
            .unwrap()
            .iter()
            .filter(|sent| *sent == method)
            .count()
    }

    #[tokio::test]
    async fn a_fresh_listing_is_reused_without_another_request() {
        let server = Server::new(vec![Arc::new(Echo) as Arc<dyn Tool>])
            .unwrap()
            .with_cache_hint(CacheHint {
                ttl_ms: 60_000,
                cache_scope: crate::protocol::types::CacheScope::Public,
            });
        let (client, seen, handle) = counted(server, |c| c);
        let first = client.tools().await.unwrap();
        let second = client.tools().await.unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(second[0].spec().name, "echo");
        assert_eq!(
            count(&seen, METHOD_LIST_TOOLS),
            1,
            "the second listing came from the cache"
        );
        // A cached listing must still produce callable handles.
        assert_eq!(second[0].call(json!({ "text": "hi" })).await.unwrap(), "hi");
        drop(first);
        drop(second);
        drop(client);
        handle.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn a_zero_ttl_listing_is_fetched_every_time() {
        // The default hint is `no_cache`, so nothing may be reused.
        let (client, seen, handle) = counted(Server::new(vec![Arc::new(Echo)]).unwrap(), |c| c);
        client.tools().await.unwrap();
        client.tools().await.unwrap();
        assert_eq!(count(&seen, METHOD_LIST_TOOLS), 2);
        drop(client);
        handle.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn invalidating_forces_a_refetch() {
        let server = Server::new(vec![Arc::new(Echo) as Arc<dyn Tool>])
            .unwrap()
            .with_cache_hint(CacheHint {
                ttl_ms: 60_000,
                cache_scope: crate::protocol::types::CacheScope::Private,
            });
        let (client, seen, handle) = counted(server, |c| c);
        client.tools().await.unwrap();
        client.discover().await.unwrap();
        client.invalidate_cache();
        client.tools().await.unwrap();
        client.discover().await.unwrap();
        assert_eq!(count(&seen, METHOD_LIST_TOOLS), 2);
        // The first discovery reuses the fresh probe until invalidation.
        assert_eq!(count(&seen, METHOD_DISCOVER), 2);
        drop(client);
        handle.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn auto_discovery_uses_the_probe_once_even_without_a_ttl() {
        let (client, seen, handle) = counted(Server::new(vec![]).unwrap(), |c| c);
        for n in 1..=2 {
            client.discover().await.unwrap();
            assert_eq!(count(&seen, METHOD_DISCOVER), n);
        }
        drop(client);
        handle.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn a_fresh_discovery_is_reused_without_another_request() {
        let server = Server::new(vec![Arc::new(Echo) as Arc<dyn Tool>])
            .unwrap()
            .with_cache_hint(CacheHint {
                ttl_ms: 60_000,
                cache_scope: crate::protocol::types::CacheScope::Public,
            });
        let (client, seen, handle) = counted(server, |c| c.with_mode(Mode::Stateless));
        let first = client.discover().await.unwrap();
        let second = client.discover().await.unwrap();
        assert_eq!(
            first.fields.supported_versions,
            second.fields.supported_versions
        );
        assert_eq!(count(&seen, METHOD_DISCOVER), 1);
        drop(client);
        handle.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn one_stale_page_makes_the_whole_listing_uncacheable() {
        // Every page carries this server's single hint, so a zero TTL on any of
        // them must defeat caching for the assembled list, not just that page.
        let server = Server::new(vec![
            Arc::new(Named("alpha")) as Arc<dyn Tool>,
            Arc::new(Named("beta")),
        ])
        .unwrap()
        .with_page_size(1);
        let (client, seen, handle) = counted(server, |c| c);
        let tools = client.tools().await.unwrap();
        assert_eq!(tools.len(), 2, "both pages were still fetched");
        client.tools().await.unwrap();
        assert_eq!(
            count(&seen, METHOD_LIST_TOOLS),
            4,
            "two pages per listing, neither listing cached"
        );
        drop(tools);
        drop(client);
        handle.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn a_cached_listing_survives_as_callable_handles_after_invalidation() {
        let server = Server::new(vec![Arc::new(Echo) as Arc<dyn Tool>])
            .unwrap()
            .with_cache_hint(CacheHint {
                ttl_ms: 60_000,
                cache_scope: crate::protocol::types::CacheScope::Public,
            });
        let (client, _seen, handle) = counted(server, |c| c);
        let held = client.tools().await.unwrap();
        client.invalidate_cache();
        // Handles already handed out keep working: the cache bounds freshness of
        // listings, never the validity of a tool the caller already holds.
        assert_eq!(
            held[0].call(json!({ "text": "still here" })).await.unwrap(),
            "still here"
        );
        drop(held);
        drop(client);
        handle.await.unwrap().unwrap();
    }

    /// Records the progress updates the client delivers, in arrival order.
    struct Recorder(std::sync::Mutex<Vec<(f64, Option<String>)>>);

    #[async_trait]
    impl ProgressHandler for Recorder {
        async fn progress(&self, update: &crate::protocol::notifications::ProgressParams) {
            self.0
                .lock()
                .unwrap()
                .push((update.progress, update.message.clone()));
        }
    }

    /// Reports three ordered steps, then answers.
    struct Steps;

    #[async_trait]
    impl Tool for Steps {
        fn spec(&self) -> ToolSpec {
            ToolSpec::new("steps", "Reports progress.", json!({ "type": "object" }))
        }

        async fn call(&self, _args: Value) -> Result<String, ToolError> {
            for done in 1..=3 {
                crate::server::report_progress(done as f64, Some(3.0), Some("step")).await;
            }
            Ok("done".to_owned())
        }
    }

    #[tokio::test]
    async fn progress_reaches_the_handler_over_stdio() {
        let recorder = Arc::new(Recorder(std::sync::Mutex::new(Vec::new())));
        let handler = Arc::clone(&recorder) as Arc<dyn ProgressHandler>;
        let server = Server::new(vec![Arc::new(Steps) as Arc<dyn Tool>]).unwrap();
        let (client, handle) = connected_builder(server, |client| client.with_progress(handler));

        client.call_tool("steps", json!({})).await.unwrap();

        let seen = recorder.0.lock().unwrap().clone();
        assert_eq!(
            seen,
            vec![
                (1.0, Some("step".to_owned())),
                (2.0, Some("step".to_owned())),
                (3.0, Some("step".to_owned())),
            ]
        );
        drop(client);
        handle.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn no_handler_means_no_progress_is_reported() {
        // `Steps` reports unconditionally; without a handler installed the
        // client sends no token, so the server has nothing to report under and
        // the call still completes.
        let server = Server::new(vec![Arc::new(Steps) as Arc<dyn Tool>]).unwrap();
        let (client, handle) = connected(server);
        let result = client.call_tool("steps", json!({})).await.unwrap();
        assert_eq!(result.fields.content.len(), 1);
        assert!(!result.fields.is_error);
        drop(client);
        handle.await.unwrap().unwrap();
    }
}

/// Negotiation tests against a hand-written `2025-06-18`-only peer.
///
/// The peer below is deliberately independent of this crate's server: it speaks
/// only the legacy revision and answers `server/discover` with an error, so these
/// tests prove interop with a real older host rather than with our own code.
#[cfg(test)]
mod legacy_peer {
    use super::*;
    use crate::protocol::jsonrpc::{INTERNAL_ERROR, Message, Response, RpcError};
    use crate::protocol::types::{ServerCapabilities, ToolsCapability};
    use crate::tool::Tool;
    use crate::transport::{Frame, Role};
    use serde_json::json;
    use std::sync::Mutex;
    use tokio::io::{duplex, split};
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
                        METHOD_DISCOVER => Response::error(
                            id,
                            RpcError::new(peer.discover_code, "not spoken here"),
                        ),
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
                        _ => Response::error(
                            id,
                            RpcError::invalid_request("session not initialized"),
                        ),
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
}

/// Multi round-trip tests against a hand-written `2026-07-28` peer that asks for
/// input before finishing a call.
///
/// This crate's own server cannot produce `input_required` yet (the kernel tool
/// contract is one-shot), so the peer below is written independently to prove the
/// client honors the flow as specified rather than as we happen to implement it.
#[cfg(test)]
mod mrtr_peer {
    use super::*;
    use crate::async_trait;
    use crate::protocol::jsonrpc::{Message, Response};
    use crate::protocol::mrtr::{ElicitAction, ElicitParams, ElicitResult};
    use crate::protocol::types::{META_CLIENT_CAPABILITIES, ServerCapabilities, ToolsCapability};
    use crate::transport::{Frame, Role};
    use serde_json::json;
    use std::sync::Mutex;
    use tokio::io::{duplex, split};
    use tokio::task::JoinHandle;

    /// Everything the peer received, in arrival order, as raw JSON.
    type Seen = Arc<Mutex<Vec<Value>>>;

    /// Which elicitation mode the peer asks in.
    #[derive(Clone, Copy, PartialEq)]
    enum Ask {
        Form,
        Url,
    }

    /// How the peer behaves, so one implementation covers every branch of the
    /// client's retry loop.
    #[derive(Clone, Copy)]
    struct Peer {
        /// How many calls answer `input_required` before one completes.
        rounds: usize,
        /// Whether the deferred answers carry `inputRequests` or only state.
        shedding: bool,
        /// The elicitation mode requested when not shedding.
        ask: Ask,
        /// The opaque state handed out, if any.
        state: Option<&'static str>,
        /// An input kind this crate does not model, instead of elicitation.
        unmodeled: bool,
    }

    impl Default for Peer {
        fn default() -> Self {
            Self {
                rounds: 1,
                shedding: false,
                ask: Ask::Form,
                state: Some("opaque-blob"),
                unmodeled: false,
            }
        }
    }

    /// Records a message so tests can inspect the exact wire shape sent.
    fn record<T: Serialize>(seen: &Seen, message: &T) {
        seen.lock()
            .unwrap()
            .push(serde_json::to_value(message).unwrap());
    }

    /// The result the peer answers a call with on attempt `call` (1-based).
    fn answer(peer: Peer, call: usize) -> Value {
        if call > peer.rounds {
            return serde_json::to_value(CallToolResult::text("done")).unwrap();
        }
        let state = peer.state.map(str::to_owned);
        if peer.shedding {
            return serde_json::to_value(InputRequiredResult::shedding(
                peer.state.expect("shedding carries state"),
            ))
            .unwrap();
        }
        let mut requests = InputRequests::new();
        let request = if peer.unmodeled {
            InputRequest::Other(json!({
                "method": "sampling/createMessage",
                "params": { "maxTokens": 16 }
            }))
        } else {
            let params = match peer.ask {
                Ask::Form => ElicitParams::form(
                    "Which city?",
                    json!({ "type": "object", "properties": { "city": { "type": "string" } } }),
                ),
                Ask::Url => ElicitParams::url("Sign in", "https://example.com/login"),
            };
            InputRequest::Elicit { params }
        };
        requests.insert(format!("ask-{call}"), request);
        serde_json::to_value(InputRequiredResult::new(requests, state)).unwrap()
    }

    /// A stateless peer: real discovery, then a call that defers `rounds` times.
    async fn run_peer<R>(mut connection: Connection<R>, seen: Seen, peer: Peer)
    where
        R: AsyncRead + Unpin,
    {
        let mut calls = 0;
        while let Some(frame) = connection.recv().await {
            let Frame::Message(Message::Request(request)) = frame else {
                continue;
            };
            record(&seen, &request);
            let id = request.id.clone();
            let result = match request.method.as_str() {
                METHOD_DISCOVER => serde_json::to_value(DiscoverResult::new(
                    vec![PROTOCOL_VERSION.to_owned()],
                    ServerCapabilities {
                        tools: Some(ToolsCapability { list_changed: None }),
                        ..ServerCapabilities::default()
                    },
                    CacheHint::no_cache(),
                ))
                .unwrap(),
                METHOD_CALL_TOOL => {
                    calls += 1;
                    answer(peer, calls)
                }
                other => panic!("unexpected method on the MRTR peer: {other}"),
            };
            connection
                .send(Message::Response(Response::result(id, result)))
                .await
                .unwrap();
        }
    }

    /// Connects a client to the hand-rolled peer over a duplex pair.
    fn peered(
        peer: Peer,
        configure: impl FnOnce(Client) -> Client,
    ) -> (Arc<Client>, JoinHandle<()>, Seen) {
        let (a, b) = duplex(64 * 1024);
        let (ar, aw) = split(a);
        let (br, bw) = split(b);
        let client = Arc::new(configure(Client::new(Connection::client(ar, aw))));
        let seen: Seen = Arc::new(Mutex::new(Vec::new()));
        let handle = tokio::spawn(run_peer(
            Connection::new(br, bw, Role::Server),
            Arc::clone(&seen),
            peer,
        ));
        (client, handle, seen)
    }

    /// Answers every elicitation with the same submitted city.
    struct City(&'static str);

    #[async_trait]
    impl ElicitationHandler for City {
        async fn elicit(&self, _params: &ElicitParams) -> Result<ElicitResult, Error> {
            let mut content = Map::new();
            content.insert("city".to_owned(), json!(self.0));
            Ok(ElicitResult::accept(content))
        }
    }

    /// Records what it was asked and declines.
    struct Decline(Arc<Mutex<Vec<ElicitParams>>>);

    #[async_trait]
    impl ElicitationHandler for Decline {
        async fn elicit(&self, params: &ElicitParams) -> Result<ElicitResult, Error> {
            self.0.lock().unwrap().push(params.clone());
            Ok(ElicitResult::decline())
        }
    }

    /// The `tools/call` requests the peer saw, in order.
    fn calls(seen: &Seen) -> Vec<Value> {
        seen.lock()
            .unwrap()
            .iter()
            .filter(|entry| entry["method"] == METHOD_CALL_TOOL)
            .cloned()
            .collect()
    }

    #[tokio::test]
    async fn a_fulfilled_form_completes_the_call() {
        let (client, handle, seen) = peered(Peer::default(), |c| {
            c.with_elicitation(Arc::new(City("Paris")))
        });
        let result = client.call_tool("book_flight", json!({})).await.unwrap();
        assert!(!result.fields.is_error);
        assert_eq!(result.fields.content[0].as_text(), Some("done"));

        let attempts = calls(&seen);
        assert_eq!(attempts.len(), 2);
        // The first attempt carries neither retry field.
        assert!(attempts[0]["params"].get("inputResponses").is_none());
        assert!(attempts[0]["params"].get("requestState").is_none());
        // The retry echoes the state verbatim and answers under the server's key.
        assert_eq!(attempts[1]["params"]["requestState"], "opaque-blob");
        assert_eq!(
            attempts[1]["params"]["inputResponses"]["ask-1"]["action"],
            "accept"
        );
        assert_eq!(
            attempts[1]["params"]["inputResponses"]["ask-1"]["content"]["city"],
            "Paris"
        );
        // A retry must use a different id, and the arguments are repeated.
        assert_ne!(attempts[0]["id"], attempts[1]["id"]);
        assert_eq!(attempts[0]["params"]["name"], "book_flight");
        assert_eq!(attempts[1]["params"]["name"], "book_flight");

        drop(client);
        handle.await.unwrap();
    }

    #[tokio::test]
    async fn each_round_carries_only_that_round_s_answers() {
        let peer = Peer {
            rounds: 3,
            ..Peer::default()
        };
        let (client, handle, seen) = peered(peer, |c| c.with_elicitation(Arc::new(City("Rome"))));
        client.call_tool("book_flight", json!({})).await.unwrap();

        let attempts = calls(&seen);
        assert_eq!(attempts.len(), 4);
        for (index, attempt) in attempts.iter().enumerate() {
            if index == 0 {
                assert!(attempt["params"]["inputResponses"].is_null());
                continue;
            }
            // Round N answers ask-N only; earlier keys must not accumulate.
            let answers = attempt["params"]["inputResponses"].as_object().unwrap();
            assert_eq!(answers.len(), 1);
            assert!(answers.contains_key(&format!("ask-{index}")));
        }
        let ids: Vec<_> = attempts.iter().map(|entry| entry["id"].clone()).collect();
        for (index, id) in ids.iter().enumerate() {
            assert!(!ids[..index].contains(id), "retry ids must be fresh");
        }

        drop(client);
        handle.await.unwrap();
    }

    #[tokio::test]
    async fn url_mode_is_offered_to_the_handler() {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let peer = Peer {
            ask: Ask::Url,
            ..Peer::default()
        };
        let (client, handle, seen) = peered(peer, |c| {
            c.with_elicitation(Arc::new(Decline(Arc::clone(&asked))))
        });
        client.call_tool("book_flight", json!({})).await.unwrap();

        let params = asked.lock().unwrap().clone();
        assert_eq!(params.len(), 1);
        assert!(matches!(&params[0], ElicitParams::Url { url, .. }
            if url == "https://example.com/login"));
        let attempts = calls(&seen);
        assert_eq!(
            attempts[1]["params"]["inputResponses"]["ask-1"]["action"],
            "decline"
        );
        assert!(
            attempts[1]["params"]["inputResponses"]["ask-1"]
                .get("content")
                .is_none()
        );

        drop(client);
        handle.await.unwrap();
    }

    #[tokio::test]
    async fn load_shedding_retries_without_a_handler() {
        let peer = Peer {
            rounds: 2,
            shedding: true,
            state: Some("later"),
            ..Peer::default()
        };
        let (client, handle, seen) = peered(peer, |c| c);
        let result = client.call_tool("book_flight", json!({})).await.unwrap();
        assert_eq!(result.fields.content[0].as_text(), Some("done"));

        let attempts = calls(&seen);
        assert_eq!(attempts.len(), 3);
        for attempt in &attempts[1..] {
            assert_eq!(attempt["params"]["requestState"], "later");
            assert!(attempt["params"].get("inputResponses").is_none());
        }

        drop(client);
        handle.await.unwrap();
    }

    #[tokio::test]
    async fn absent_state_is_not_invented_on_the_retry() {
        let peer = Peer {
            state: None,
            ..Peer::default()
        };
        let (client, handle, seen) = peered(peer, |c| c.with_elicitation(Arc::new(City("Oslo"))));
        client.call_tool("book_flight", json!({})).await.unwrap();
        let attempts = calls(&seen);
        assert!(attempts[1]["params"].get("requestState").is_none());
        assert_eq!(
            attempts[1]["params"]["inputResponses"]["ask-1"]["action"],
            "accept"
        );
        drop(client);
        handle.await.unwrap();
    }

    #[tokio::test]
    async fn real_requests_without_a_handler_are_an_error() {
        let (client, handle, seen) = peered(Peer::default(), |c| c);
        let error = client
            .call_tool("book_flight", json!({}))
            .await
            .expect_err("no handler can gather the input");
        assert!(matches!(error, Error::Protocol { .. }));
        assert!(error.to_string().contains("elicitation"));
        // Nothing is retried: the client cannot answer, so it stops at once.
        assert_eq!(calls(&seen).len(), 1);
        drop(client);
        handle.await.unwrap();
    }

    #[tokio::test]
    async fn an_unfulfillable_input_kind_is_an_error() {
        let peer = Peer {
            unmodeled: true,
            ..Peer::default()
        };
        let (client, handle, _seen) = peered(peer, |c| c.with_elicitation(Arc::new(City("Bern"))));
        let error = client
            .call_tool("book_flight", json!({}))
            .await
            .expect_err("sampling cannot be fulfilled");
        assert!(error.to_string().contains("cannot fulfill"));
        drop(client);
        handle.await.unwrap();
    }

    #[tokio::test]
    async fn endless_asking_hits_the_local_round_trip_bound() {
        let peer = Peer {
            rounds: usize::MAX,
            ..Peer::default()
        };
        let (client, handle, seen) = peered(peer, |c| c.with_elicitation(Arc::new(City("Lima"))));
        let error = client
            .call_tool("book_flight", json!({}))
            .await
            .expect_err("the peer never finishes");
        match error {
            Error::TooManyRoundTrips { limit } => assert_eq!(limit, MAX_INPUT_ROUNDS),
            other => panic!("expected TooManyRoundTrips, got {other:?}"),
        }
        assert_eq!(calls(&seen).len(), MAX_INPUT_ROUNDS);
        drop(client);
        handle.await.unwrap();
    }

    #[tokio::test]
    async fn the_capability_is_declared_only_with_a_handler() {
        let (client, handle, seen) = peered(Peer::default(), |c| {
            c.with_elicitation(Arc::new(City("Cairo")))
        });
        client.call_tool("book_flight", json!({})).await.unwrap();
        for entry in seen.lock().unwrap().iter() {
            let capabilities = &entry["params"]["_meta"][META_CLIENT_CAPABILITIES];
            assert!(capabilities["elicitation"].is_object(), "{entry}");
            assert!(capabilities["elicitation"]["form"].is_object());
            assert!(capabilities["elicitation"]["url"].is_object());
        }
        drop(client);
        handle.await.unwrap();

        let peer = Peer {
            shedding: true,
            state: Some("later"),
            ..Peer::default()
        };
        let (client, handle, seen) = peered(peer, |c| c);
        client.call_tool("book_flight", json!({})).await.unwrap();
        for entry in seen.lock().unwrap().iter() {
            let capabilities = &entry["params"]["_meta"][META_CLIENT_CAPABILITIES];
            assert!(capabilities.get("elicitation").is_none(), "{entry}");
        }
        drop(client);
        handle.await.unwrap();
    }

    #[tokio::test]
    async fn an_unrecognized_result_type_stops_the_loop() {
        // The peer answers a call with a result type this crate cannot honor;
        // the client must reject it rather than retry or read it as complete.
        let (a, b) = duplex(64 * 1024);
        let (ar, aw) = split(a);
        let (br, bw) = split(b);
        let client = Arc::new(
            Client::new(Connection::client(ar, aw))
                .with_mode(Mode::Stateless)
                .with_elicitation(Arc::new(City("Doha"))),
        );
        let handle = tokio::spawn(async move {
            let mut connection = Connection::new(br, bw, Role::Server);
            while let Some(Frame::Message(Message::Request(request))) = connection.recv().await {
                let result = json!({ "resultType": "something_new", "content": [] });
                connection
                    .send(Message::Response(Response::result(request.id, result)))
                    .await
                    .unwrap();
            }
        });
        let error = client
            .call_tool("book_flight", json!({}))
            .await
            .expect_err("an unknown resultType is invalid");
        assert!(error.to_string().contains("something_new"));
        drop(client);
        handle.await.unwrap();
    }

    /// A handler failure aborts the call instead of retrying with a bad answer.
    #[tokio::test]
    async fn a_handler_failure_aborts_the_call() {
        struct Broken;

        #[async_trait]
        impl ElicitationHandler for Broken {
            async fn elicit(&self, _params: &ElicitParams) -> Result<ElicitResult, Error> {
                Err(Error::TransportClosed)
            }
        }

        let (client, handle, seen) =
            peered(Peer::default(), |c| c.with_elicitation(Arc::new(Broken)));
        let error = client
            .call_tool("book_flight", json!({}))
            .await
            .expect_err("the handler failed");
        assert!(matches!(error, Error::TransportClosed));
        assert_eq!(calls(&seen).len(), 1);
        drop(client);
        handle.await.unwrap();
    }

    /// The action vocabulary survives the round trip unchanged.
    #[tokio::test]
    async fn a_cancelled_elicitation_is_reported_as_cancel() {
        struct Cancel;

        #[async_trait]
        impl ElicitationHandler for Cancel {
            async fn elicit(&self, _params: &ElicitParams) -> Result<ElicitResult, Error> {
                Ok(ElicitResult::cancel())
            }
        }

        let (client, handle, seen) =
            peered(Peer::default(), |c| c.with_elicitation(Arc::new(Cancel)));
        client.call_tool("book_flight", json!({})).await.unwrap();
        let attempts = calls(&seen);
        let answer = &attempts[1]["params"]["inputResponses"]["ask-1"];
        assert_eq!(answer["action"], "cancel");
        assert_eq!(
            serde_json::from_value::<ElicitResult>(answer.clone())
                .unwrap()
                .action,
            ElicitAction::Cancel
        );
        drop(client);
        handle.await.unwrap();
    }
}
