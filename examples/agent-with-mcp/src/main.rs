//! An agent whose tools come from a remote MCP server instead of this process.
//!
//! The sibling `mcp-weather-server` binary is spawned over stdio; its tools are
//! listed, wrapped as kernel `Tool` values, and handed to the agent exactly like
//! locally registered ones. No adapter code sits between MCP and the agent loop.
//!
//! Set `DEEPSEEK_API_KEY` to run the agent. Without it the example still lists
//! and calls the remote tools directly, so the MCP half is observable on its own.

use golden_agent::{Agent, ChatRequest, DeepSeekLlm, DeepSeekModel, Message, ToolSet};
use golden_mcp::client::StdioClient;
use golden_mcp::tool::Tool;
use serde_json::json;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Both binaries build into the same target directory, so the server sits
    // next to this executable. Override with MCP_SERVER to use another one.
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

    // Every `Arc<Client>` must be gone for the child to see stdin EOF.
    drop(client);
    server.shutdown().await?;
    Ok(())
}
