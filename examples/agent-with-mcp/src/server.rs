//! A minimal MCP stdio server: registered `#[tool]` functions, nothing else.
//!
//! Run it directly to talk MCP over stdin/stdout, or let `agent-with-mcp` spawn
//! it. Diagnostics go to stderr, which is never protocol traffic.

// Linking the shared tools module registers its `#[tool]` entries with inventory.
#[allow(unused_imports)]
use agent_with_mcp::tools as _;
use golden_mcp::server::Server;
use golden_mcp::transport::stdio_server;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let server = Server::from_registered()?
        .with_info(golden_mcp::protocol::types::Implementation::new(
            "mcp-weather-server",
            env!("CARGO_PKG_VERSION"),
        ))
        .with_instructions("Weather lookups and temperature conversion.");

    eprintln!(
        "serving {} tools over stdio",
        golden_mcp::registered_tools()?.len()
    );
    server.run(stdio_server()).await?;
    Ok(())
}
