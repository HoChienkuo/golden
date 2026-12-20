//! The client core: correlating requests with responses over a transport.
//!
//! A background read loop owns the [`Connection`] and routes each response to
//! the request waiting on it, keyed by id through a one-shot channel. Callers
//! send requests with [`Client::request`], which allocates an id, registers a
//! one-shot, and waits under a deadline; on timeout it removes the waiter and
//! sends `notifications/cancelled`. Read EOF fails every pending request with
//! [`Error::TransportClosed`].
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
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::timeout;

use super::RemoteTool;
use crate::Error;
use crate::protocol::jsonrpc::{INVALID_PARAMS, INVALID_REQUEST, Id, Message, Outcome, Request};
use crate::protocol::notifications::CancelledParams;
use crate::protocol::types::{
    CallToolParams, CallToolResult, DiscoverResult, Implementation, ListToolsResult,
    METHOD_CALL_TOOL, METHOD_DISCOVER, METHOD_LIST_TOOLS, PaginatedParams, RequestMeta,
    RequestParams, ResultType,
};
use crate::transport::{Connection, Frame, Sender};

/// How long a request waits for its response unless [`Client::with_timeout`] says otherwise.
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

/// The waiters for in-flight requests, keyed by the id the response must echo.
type Pending = Arc<Mutex<HashMap<Id, oneshot::Sender<Result<Value, Error>>>>>;

/// A stateless MCP client over one connection.
///
/// Share it as `Arc<Client>` to list tools ([`Client::tools`]) and call them; each
/// returned [`RemoteTool`] holds a clone of the handle. The client speaks
/// [`PROTOCOL_VERSION`](crate::protocol::PROTOCOL_VERSION) only — legacy
/// `initialize` negotiation is not implemented.
pub struct Client {
    sender: Sender,
    pending: Pending,
    next_id: AtomicI64,
    timeout: Duration,
    info: Implementation,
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
            reader: Some(reader),
        }
    }

    /// Sets how long each request waits before timing out and cancelling.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Sets the software identity reported in request `_meta`.
    pub fn with_info(mut self, info: Implementation) -> Self {
        self.info = info;
        self
    }

    /// Discovers the server's supported versions and capabilities.
    pub async fn discover(&self) -> Result<DiscoverResult, Error> {
        let mut params = RequestParams::new();
        params.meta = self.meta();
        let value = self.request(METHOD_DISCOVER, to_map(params)?).await?;
        Ok(serde_json::from_value(value)?)
    }

    /// Lists every tool, following `nextCursor` across pages.
    ///
    /// Each tool becomes a [`RemoteTool`] sharing this client handle, ready to
    /// add to an agent's tool set.
    pub async fn tools(self: &Arc<Self>) -> Result<Vec<RemoteTool>, Error> {
        let mut tools = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let mut params = PaginatedParams::new();
            params.meta = self.meta();
            params.cursor = cursor.clone();
            let value = self.request(METHOD_LIST_TOOLS, to_map(params)?).await?;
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
        let mut params = match arguments {
            Some(map) => CallToolParams::new(name, map),
            None => CallToolParams::without_arguments(name),
        };
        params.meta = self.meta();
        let value = self.request(METHOD_CALL_TOOL, to_map(params)?).await?;
        decode_call_result(value)
    }

    /// Sends a request and waits for its response under the configured deadline.
    async fn request(&self, method: &str, params: Map<String, Value>) -> Result<Value, Error> {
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
        let (a, b) = duplex(64 * 1024);
        let (ar, aw) = split(a);
        let (br, bw) = split(b);
        let client = Arc::new(Client::new(Connection::client(ar, aw)).with_timeout(deadline));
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
}
