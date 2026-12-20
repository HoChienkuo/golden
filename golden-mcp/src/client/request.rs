//! The client core: correlating requests with responses over a transport.
//!
//! A background read loop owns the [`Connection`] and routes each response to
//! the request waiting on it, keyed by id through a one-shot channel. Callers
//! send requests through the public methods, which allocate an id, register a
//! one-shot, and wait under a deadline; on timeout the waiter is removed and
//! `notifications/cancelled` is sent. Read EOF fails every pending request with
//! [`Error::TransportClosed`].
//!
//! Protocol dialect is resolved once per connection ([`Mode`]): the stateless
//! revision declares version and capabilities in every request's `_meta`, while
//! the legacy `2025-06-18` revision negotiates them through `initialize` and
//! then sends bare parameters. After resolution, each method shapes its params
//! and reads results accordingly; the correlation machinery is shared.
//!
//! The client never writes responses (the transport enforces that), and a server
//! must not write requests, so any request or undecodable line arriving here is
//! ignored. Server notifications are not consumed yet; subscription handling is
//! future work.

use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Serialize;
use serde_json::{Map, Value};
use tokio::io::AsyncRead;
use tokio::sync::{OnceCell, oneshot};
use tokio::task::JoinHandle;
use tokio::time::timeout;

use super::RemoteTool;
use crate::Error;
use crate::protocol::jsonrpc::{
    INVALID_PARAMS, INVALID_REQUEST, Id, METHOD_NOT_FOUND, Message, Outcome, Request,
};
use crate::protocol::legacy::{
    InitializeParams, InitializeResult, LEGACY_PROTOCOL_VERSION, METHOD_INITIALIZE,
    initialized_notification,
};
use crate::protocol::notifications::CancelledParams;
use crate::protocol::types::{
    CacheHint, CallToolParams, CallToolResult, DiscoverResult, Implementation, ListToolsResult,
    METHOD_CALL_TOOL, METHOD_DISCOVER, METHOD_LIST_TOOLS, PROTOCOL_VERSION, PaginatedParams,
    RequestMeta, RequestParams, ResultMeta, ResultType,
};
use crate::transport::{Connection, Frame, Sender};

/// How long a request waits for its response unless [`Client::with_timeout`] says otherwise.
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

/// The waiters for in-flight requests, keyed by the id the response must echo.
type Pending = Arc<Mutex<HashMap<Id, oneshot::Sender<Result<Value, Error>>>>>;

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
    sender: Sender,
    pending: Pending,
    next_id: AtomicI64,
    timeout: Duration,
    info: Implementation,
    mode: Mode,
    resolved: OnceCell<Resolved>,
    reader: Option<JoinHandle<()>>,
}

impl Client {
    /// Builds a client over `connection`, spawning its read loop.
    ///
    /// The read half must be `Send + 'static` because the loop runs as a task.
    pub fn new<R>(connection: Connection<R>) -> Self
    where
        R: AsyncRead + Unpin + Send + 'static,
    {
        let sender = connection.sender();
        let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
        let reader = tokio::spawn(read_loop(connection, Arc::clone(&pending)));
        Self {
            sender,
            pending,
            next_id: AtomicI64::new(1),
            timeout: DEFAULT_TIMEOUT,
            info: Implementation::new("golden-mcp", env!("CARGO_PKG_VERSION")),
            mode: Mode::Auto,
            resolved: OnceCell::new(),
            reader: Some(reader),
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

    /// Discovers the server's supported versions and capabilities.
    ///
    /// In legacy mode this is synthesized from the cached `initialize` result,
    /// since `server/discover` does not exist in that revision.
    pub async fn discover(&self) -> Result<DiscoverResult, Error> {
        let resolved = self.resolved().await?;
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
        let mut params = RequestParams::new();
        params.meta = self.meta();
        let value = self.send_request(METHOD_DISCOVER, to_map(params)?).await?;
        Ok(serde_json::from_value(value)?)
    }

    /// Lists every tool, following `nextCursor` across pages.
    ///
    /// Each tool becomes a [`RemoteTool`] sharing this client handle, ready to
    /// add to an agent's tool set.
    pub async fn tools(self: &Arc<Self>) -> Result<Vec<RemoteTool>, Error> {
        let legacy = self.resolved().await?.legacy;
        let mut tools = Vec::new();
        let mut cursor: Option<String> = None;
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
            let result: ListToolsResult = serde_json::from_value(value)?;
            for wire in &result.fields.tools {
                tools.push(RemoteTool::new(Arc::clone(self), wire));
            }
            match result.fields.next_cursor {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }
        Ok(tools)
    }

    /// Calls a tool, returning its result with any in-band failure flag intact.
    ///
    /// Transport and protocol failures are [`Error`]; a tool that failed while
    /// running comes back as `Ok` with `is_error` set, so the caller decides how
    /// to surface it. The multi round-trip `input_required` flow is not fulfilled
    /// here yet and is reported as an error.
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
        let legacy = self.resolved().await?.legacy;
        let params = if legacy {
            let mut map = Map::new();
            map.insert("name".to_owned(), Value::String(name.to_owned()));
            if let Some(arguments) = arguments {
                map.insert("arguments".to_owned(), Value::Object(arguments));
            }
            map
        } else {
            let mut params = match arguments {
                Some(map) => CallToolParams::new(name, map),
                None => CallToolParams::without_arguments(name),
            };
            params.meta = self.meta();
            to_map(params)?
        };
        let value = self.send_request(METHOD_CALL_TOOL, params).await?;
        decode_call_result(value)
    }

    /// Resolves the dialect once, caching the outcome for later calls.
    async fn resolved(&self) -> Result<&Resolved, Error> {
        self.resolved
            .get_or_try_init(|| async { self.negotiate().await })
            .await
    }

    /// Chooses the dialect according to [`Mode`].
    async fn negotiate(&self) -> Result<Resolved, Error> {
        match self.mode {
            Mode::Stateless => Ok(Resolved {
                legacy: false,
                init: None,
            }),
            Mode::Legacy => self.handshake().await,
            Mode::Auto => {
                let mut params = RequestParams::new();
                params.meta = self.meta();
                match self.send_request(METHOD_DISCOVER, to_map(params)?).await {
                    Ok(_) => Ok(Resolved {
                        legacy: false,
                        init: None,
                    }),
                    // Only an unknown method means "stateless not spoken"; other
                    // errors are real failures and must not trigger a fallback.
                    Err(Error::Protocol { code, .. }) if code == METHOD_NOT_FOUND => {
                        self.handshake().await
                    }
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
                self.sender
                    .send(Message::Notification(initialized_notification()))
                    .await?;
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

    /// Sends a request and waits for its response under the configured deadline.
    ///
    /// Parameters arrive already shaped for the resolved dialect; this layer
    /// only correlates ids and enforces the timeout.
    async fn send_request(&self, method: &str, params: Map<String, Value>) -> Result<Value, Error> {
        let id = Id::Number(self.next_id.fetch_add(1, Ordering::Relaxed));
        let (tx, rx) = oneshot::channel();
        self.lock().insert(id.clone(), tx);

        let request = Request::new(id.clone(), method, params);
        if let Err(error) = self.sender.send(Message::Request(request)).await {
            self.lock().remove(&id);
            return Err(error);
        }

        match timeout(self.timeout, rx).await {
            Ok(Ok(result)) => result,
            // The read loop dropped the waiter: the transport closed.
            Ok(Err(_)) => Err(Error::TransportClosed),
            Err(_) => {
                self.lock().remove(&id);
                let cancelled = CancelledParams::new(id).into_notification();
                let _ = self.sender.send(Message::Notification(cancelled)).await;
                Err(Error::Timeout)
            }
        }
    }

    /// The request `_meta` declaring this client's version and identity.
    fn meta(&self) -> RequestMeta {
        RequestMeta::new().with_client_info(self.info.clone())
    }

    /// Locks the waiter map, recovering from a poisoned lock rather than
    /// panicking: a panic elsewhere must not wedge every later request.
    fn lock(
        &self,
    ) -> std::sync::MutexGuard<'_, HashMap<Id, oneshot::Sender<Result<Value, Error>>>> {
        self.pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        if let Some(reader) = self.reader.take() {
            reader.abort();
        }
    }
}

/// Routes responses to their waiters until EOF, then fails whatever is left.
async fn read_loop<R>(mut connection: Connection<R>, pending: Pending)
where
    R: AsyncRead + Unpin,
{
    while let Some(frame) = connection.recv().await {
        if let Frame::Message(Message::Response(response)) = frame {
            let Some(id) = response.id else { continue };
            let waiter = pending
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(&id);
            if let Some(waiter) = waiter {
                let outcome = match response.outcome {
                    Outcome::Result(value) => Ok(value),
                    Outcome::Error(error) => Err(Error::from(error)),
                };
                let _ = waiter.send(outcome);
            }
        }
        // Notifications, server-sent requests (forbidden) and undecodable lines
        // are ignored: this client only consumes responses for now.
    }

    let mut pending = pending
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    for (_, waiter) in pending.drain() {
        let _ = waiter.send(Err(Error::TransportClosed));
    }
}

/// Serializes parameters into the object `Request::params` expects.
fn to_map<T: Serialize>(params: T) -> Result<Map<String, Value>, Error> {
    let value = serde_json::to_value(params)?;
    Ok(value.as_object().cloned().unwrap_or_default())
}

/// Reads a call response, rejecting result types this client cannot honor.
///
/// An unrecognized `resultType` must be treated as invalid; `input_required`
/// needs an elicitation handler this client does not have yet.
fn decode_call_result(value: Value) -> Result<CallToolResult, Error> {
    let result_type = match value.get("resultType") {
        Some(found) => serde_json::from_value::<ResultType>(found.clone())?,
        None => ResultType::complete(),
    };
    match result_type {
        ResultType::Complete(_) => Ok(serde_json::from_value(value)?),
        ResultType::InputRequired(_) => Err(Error::Protocol {
            code: INVALID_REQUEST,
            message: "server requested input; this client has no elicitation handler".to_owned(),
            data: None,
        }),
        ResultType::Other(name) => Err(Error::Protocol {
            code: INVALID_REQUEST,
            message: format!("unrecognized resultType: {name}"),
            data: None,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_unrecognized_result_type_is_invalid() {
        let value = json!({ "resultType": "something_new", "content": [] });
        let error = decode_call_result(value).expect_err("unknown resultType is invalid");
        assert!(matches!(error, Error::Protocol { .. }));
        assert!(error.to_string().contains("something_new"));
    }

    #[test]
    fn input_required_is_reported_without_an_elicitation_handler() {
        let value = json!({ "resultType": "input_required", "requestState": "blob" });
        let error = decode_call_result(value).expect_err("input_required is not fulfilled");
        assert!(error.to_string().contains("elicitation"));
    }

    #[test]
    fn an_absent_result_type_reads_as_complete() {
        let value = json!({ "content": [{ "type": "text", "text": "hi" }] });
        let result = decode_call_result(value).expect("a complete call result");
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
    use crate::server::{Server, serve};
    use crate::tool::{Tool, ToolError, ToolSpec};
    use crate::transport::Role;
    use serde_json::json;
    use tokio::io::{duplex, split};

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
}

/// Negotiation tests against a hand-written `2025-06-18`-only peer.
///
/// The peer below is deliberately independent of this crate's server: it speaks
/// only the legacy revision and answers `server/discover` with an error, so these
/// tests prove interop with a real older host rather than with our own code.
#[cfg(test)]
mod legacy_peer {
    use super::*;
    use crate::protocol::jsonrpc::{INTERNAL_ERROR, Response, RpcError};
    use crate::protocol::types::{ServerCapabilities, ToolsCapability};
    use crate::tool::Tool;
    use crate::transport::Role;
    use serde_json::json;
    use tokio::io::{duplex, split};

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
