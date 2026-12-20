//! A remote MCP tool presented as a kernel [`Tool`].
//!
//! This is the whole point of the client feature: once a server's advertisement
//! is wrapped, an agent can call it exactly like a locally registered `#[tool]`,
//! with no adapter code in between. The spec is captured once at construction so
//! `spec()` never needs a round trip.
//!
//! Failures are translated to the kernel's vocabulary, which is what the agent
//! loop consumes: an in-band `isError` result becomes
//! [`ToolError::Execution`](crate::tool::ToolError::Execution), while transport
//! and protocol failures become [`ToolError::Other`](crate::tool::ToolError::Other)
//! wrapping the typed [`Error`](crate::Error) so callers can still downcast it.

use std::sync::Arc;

use serde_json::Value;

use super::Client;
use crate::async_trait;
use crate::protocol::mapping::{call_result_text, spec_from_tool};
use crate::protocol::types::Tool as WireTool;
use crate::tool::{Tool, ToolError, ToolSpec};

/// One tool advertised by a remote server, callable through a shared client.
///
/// Build these with [`Client::tools`] rather than by hand; add them to an
/// agent's tool set like any other [`Tool`].
pub struct RemoteTool {
    client: Arc<Client>,
    spec: ToolSpec,
}

impl RemoteTool {
    /// Wraps a server advertisement, caching its neutral spec.
    ///
    /// `return_direct` stays `false`: whether a result ends the agent run is the
    /// application's decision, never a remote server's.
    pub fn new(client: Arc<Client>, wire: &WireTool) -> Self {
        Self {
            client,
            spec: spec_from_tool(wire),
        }
    }

    /// The client handle this tool calls through.
    pub fn client(&self) -> &Arc<Client> {
        &self.client
    }
}

#[async_trait]
impl Tool for RemoteTool {
    fn spec(&self) -> ToolSpec {
        self.spec.clone()
    }

    async fn call(&self, arguments: Value) -> Result<String, ToolError> {
        let name = self.spec.name.to_string();
        match self.client.call_tool(&name, arguments).await {
            Ok(result) if result.fields.is_error => {
                Err(ToolError::execution(name, call_result_text(&result)))
            }
            Ok(result) => Ok(call_result_text(&result)),
            Err(error) => Err(ToolError::other(name, error)),
        }
    }
}

#[cfg(all(test, feature = "server"))]
mod tests {
    use super::*;
    use crate::server::{Server, serve};
    use crate::transport::{Connection, Role};
    use serde_json::json;
    use tokio::io::{duplex, split};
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

    /// Connects a client to a server over an in-memory duplex pair.
    fn connected(server: Server) -> (Arc<Client>, JoinHandle<Result<(), crate::Error>>) {
        let (a, b) = duplex(64 * 1024);
        let (ar, aw) = split(a);
        let (br, bw) = split(b);
        let client = Arc::new(Client::new(Connection::client(ar, aw)));
        let handle = tokio::spawn(serve(
            Connection::new(br, bw, Role::Server),
            Arc::new(server),
        ));
        (client, handle)
    }

    #[tokio::test]
    async fn the_cached_spec_never_returns_direct() {
        let (a, _b) = duplex(1024);
        let (ar, aw) = split(a);
        let client = Arc::new(Client::new(Connection::client(ar, aw)));
        let wire: WireTool = serde_json::from_value(json!({
            "name": "remote",
            "title": "Remote",
            "description": "Does things.",
            "inputSchema": { "type": "object" },
            "annotations": { "readOnlyHint": true }
        }))
        .unwrap();
        let tool = RemoteTool::new(client, &wire);
        let spec = tool.spec();
        assert_eq!(spec.name, "remote");
        assert_eq!(spec.description, "Does things.");
        assert!(!spec.return_direct);
        assert!(spec.annotations.read_only);
    }

    #[tokio::test]
    async fn a_successful_call_returns_the_rendered_text() {
        let (client, handle) = connected(Server::new(vec![Arc::new(Echo)]).unwrap());
        let tools = client.tools().await.unwrap();
        let text = tools[0].call(json!({ "text": "hello" })).await.unwrap();
        assert_eq!(text, "hello");
        drop(tools);
        drop(client);
        handle.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn an_in_band_failure_becomes_an_execution_error() {
        let (client, handle) = connected(Server::new(vec![Arc::new(Boom)]).unwrap());
        let tools = client.tools().await.unwrap();
        let error = tools[0].call(json!({})).await.expect_err("the tool fails");
        assert!(matches!(error, ToolError::Execution { .. }));
        assert!(error.to_string().contains("exploded"));
        drop(tools);
        drop(client);
        handle.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn a_transport_failure_keeps_the_typed_source() {
        let (client, handle) = connected(Server::new(vec![Arc::new(Echo)]).unwrap());
        let tools = client.tools().await.unwrap();
        // Ending the server closes the transport under the still-live client.
        handle.abort();
        drop(handle);
        let error = tools[0]
            .call(json!({ "text": "hi" }))
            .await
            .expect_err("the transport is gone");
        assert!(matches!(error, ToolError::Other { .. }));
        let source = std::error::Error::source(&error).expect("a wrapped cause");
        assert!(source.downcast_ref::<crate::Error>().is_some());
        drop(tools);
        drop(client);
    }
}
