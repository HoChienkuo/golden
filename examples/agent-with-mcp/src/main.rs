//! An agent whose tools come from a remote MCP server instead of this process.
//!
//! By default the sibling `mcp-weather-server` binary is spawned over stdio; set
//! `MCP_HTTP_URL` (e.g. `http://127.0.0.1:8090/mcp`, served by `mcp-weather-http`)
//! to consume the same tools over Streamable HTTP instead. Either way the tools
//! are listed, wrapped as kernel `Tool` values, and handed to the agent exactly
//! like locally registered ones. No adapter code sits between MCP and the agent.
//!
//! Set `DEEPSEEK_API_KEY` to run the agent. Without it the example still lists
//! and calls the remote tools directly, so the MCP half is observable on its own.

use golden_agent::{Agent, ChatRequest, DeepSeekLlm, DeepSeekModel, Message, ToolSet};
use golden_mcp::client::{Client, StdioClient};
use golden_mcp::tool::Tool;
use serde_json::json;
use std::sync::Arc;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // HTTP when MCP_HTTP_URL is set; otherwise spawn the stdio sibling. The stdio
    // child is kept in `stdio_guard` so it can be shut down gracefully at the end.
    let mut stdio_guard: Option<StdioClient> = None;
    let client: Arc<Client> = match std::env::var("MCP_HTTP_URL") {
        Ok(url) => Arc::new(Client::http(url)?),
        Err(_) => {
            // Both binaries build into the same target directory, so the server
            // sits next to this executable. Override with MCP_SERVER to use another.
            let server = match std::env::var("MCP_SERVER") {
                Ok(command) => {
                    let mut parts = command.split_whitespace();
                    let program = parts.next().ok_or("MCP_SERVER is empty")?;
                    StdioClient::spawn(program, parts.collect::<Vec<_>>())?
                }
                Err(_) => {
                    let mut path = std::env::current_exe()?;
                    path.pop();
                    path.push(format!(
                        "mcp-weather-server{}",
                        std::env::consts::EXE_SUFFIX
                    ));
                    StdioClient::spawn(path, Vec::<String>::new())?
                }
            };
            let client = server.client().clone();
            stdio_guard = Some(server);
            client
        }
    };

    let discovered = client.discover().await?;
    println!(
        "server versions: {:?}",
        discovered.fields.supported_versions
    );

    let tools = client.tools().await?;
    for tool in &tools {
        println!("remote tool: {}", tool.spec().name);
    }

    // A direct call, proving the bridge works without a model in the loop.
    if let Some(weather) = tools.iter().find(|t| t.spec().name == "get_weather") {
        let answer = weather.call(json!({ "city": "Beijing" })).await?;
        println!("get_weather -> {answer}");
    }

    if std::env::var("DEEPSEEK_API_KEY").is_ok() {
        let mut set = ToolSet::new();
        for tool in tools {
            set = set.with_tool(tool);
        }

        let agent = Agent::builder()
            .model(DeepSeekLlm::from_env())
            .request(ChatRequest::new(DeepSeekModel::Flash.as_str()))
            .tools(set)
            .system_prompt("You answer concisely and call tools when needed.")
            .max_steps(8)
            .build()?;

        let result = agent
            .invoke(Message::user(
                "What's the weather in Beijing, in fahrenheit? Convert if needed.",
            ))
            .await?;
        println!("\n{}", result.text());

        // The agent owns the tool set, which owns the last client references.
        drop(agent);
    } else {
        eprintln!("set DEEPSEEK_API_KEY to run the agent loop");
        drop(tools);
    }

    // Every `Arc<Client>` must be gone for the stdio child to see stdin EOF.
    drop(client);
    if let Some(server) = stdio_guard {
        server.shutdown().await?;
    }
    Ok(())
}
