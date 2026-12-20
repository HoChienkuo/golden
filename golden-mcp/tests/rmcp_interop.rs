//! Exercise the shared 2025-06-18 handshake over newline-framed byte streams.
//! rmcp 2.2's service API requires initialize as the first request.
#![cfg(all(feature = "client", feature = "server"))]

use golden_mcp::{
    async_trait,
    client::{Client, Mode},
    server::Server,
    tool::{Tool, ToolError, ToolSpec},
    transport::Connection,
};
use rmcp::{
    ErrorData, RoleServer, ServerHandler, ServiceExt, model as sdk, service::RequestContext,
};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{duplex, split},
    time::timeout,
};

const LIMIT: Duration = Duration::from_secs(10);
const TEXT: &str = "Beijing\n北京 🌤";

fn schema() -> Value {
    json!({"type":"object","properties":{"text":{"type":"string"}},"required":["text"]})
}

struct GoldenEcho;

#[async_trait]
impl Tool for GoldenEcho {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new("echo", "Echo text", schema())
    }

    async fn call(&self, args: Value) -> Result<String, ToolError> {
        args["text"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| ToolError::invalid_arguments("echo", "text required"))
    }
}

#[tokio::test]
async fn rmcp_client_calls_golden_server() {
    timeout(LIMIT, async {
        let (peer, local) = duplex(8192);
        let (read, write) = split(local);
        let server = Server::new(vec![Arc::new(GoldenEcho)]).unwrap();
        let task = tokio::spawn(server.run(Connection::server(read, write)));
        let mut client = ().serve(peer).await.unwrap();
        assert_eq!(
            client.peer_info().unwrap().protocol_version,
            sdk::ProtocolVersion::V_2025_06_18
        );
        let tools = client.list_all_tools().await.unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "echo");
        assert_eq!(tools[0].input_schema["required"], json!(["text"]));
        let call = sdk::CallToolRequestParams::new("echo");
        let failed = client.call_tool(call.clone()).await.unwrap();
        assert_eq!(failed.is_error, Some(true));
        let result = client
            .call_tool(
                call.with_arguments(serde_json::Map::from_iter([("text".into(), json!(TEXT))])),
            )
            .await
            .unwrap();
        assert!(!result.is_error.unwrap_or_default());
        assert_eq!(result.content[0].as_text().unwrap().text, TEXT);
        client.close().await.unwrap();
        drop(client);
        task.await.unwrap().unwrap();
    })
    .await
    .expect("rmcp client or Golden server stalled");
}

struct SdkEcho;

impl ServerHandler for SdkEcho {
    fn get_info(&self) -> sdk::ServerInfo {
        sdk::ServerInfo::new(sdk::ServerCapabilities::builder().enable_tools().build())
    }

    async fn list_tools(
        &self,
        _: Option<sdk::PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<sdk::ListToolsResult, ErrorData> {
        Ok(sdk::ListToolsResult::with_all_items(vec![sdk::Tool::new(
            "echo",
            "Echo text",
            schema().as_object().unwrap().clone(),
        )]))
    }

    async fn call_tool(
        &self,
        request: sdk::CallToolRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<sdk::CallToolResult, ErrorData> {
        assert_eq!(request.name, "echo");
        let text = request
            .arguments
            .as_ref()
            .and_then(|args| args.get("text"))
            .and_then(Value::as_str);
        Ok(match text {
            Some(text) => sdk::CallToolResult::success(vec![sdk::ContentBlock::text(text)]),
            None => sdk::CallToolResult::error(vec![sdk::ContentBlock::text("text required")]),
        })
    }
}

#[tokio::test]
async fn golden_client_calls_rmcp_server() {
    timeout(LIMIT, async {
        let (peer, local) = duplex(8192);
        let task = tokio::spawn(async move {
            SdkEcho.serve(peer).await.unwrap().waiting().await.unwrap();
        });
        let (read, write) = split(local);
        let client = Arc::new(Client::new(Connection::client(read, write)).with_mode(Mode::Legacy));
        let info = client.discover().await.unwrap();
        assert_eq!(info.fields.supported_versions, ["2025-06-18"]);
        assert!(info.fields.capabilities.tools.is_some());
        let tools = client.tools().await.unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].spec().name.as_ref(), "echo");
        assert_eq!(tools[0].spec().input_schema, schema());
        assert!(matches!(
            tools[0].call(json!({})).await,
            Err(ToolError::Execution { .. })
        ));
        assert_eq!(tools[0].call(json!({"text":TEXT})).await.unwrap(), TEXT);
        drop(tools);
        drop(client);
        task.await.unwrap();
    })
    .await
    .expect("Golden client or rmcp server stalled");
}
