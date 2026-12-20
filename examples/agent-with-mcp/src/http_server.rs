//! The same weather tools served over Streamable HTTP, merged into a Golden app.
//!
//! This demonstrates the kernel's router-merge hook: `run_with` assembles the
//! macro-registered web routes as usual, then hands the router to a closure that
//! merges the MCP endpoint before serving. The MCP surface and any ordinary
//! Golden routes coexist on one port with no special casing.
//!
//! Run it, then point an HTTP client at `http://127.0.0.1:<port>/mcp`:
//!
//! ```ignore
//! let client = std::sync::Arc::new(golden_mcp::client::Client::http(
//!     "http://127.0.0.1:8090/mcp",
//! )?);
//! let tools = client.tools().await?;
//! ```
//!
//! Set `MCP_HTTP_PORT` to choose the port (default 8090).

// Linking the shared tools module registers its `#[tool]` entries with inventory.
#[allow(unused_imports)]
use agent_with_mcp::tools as _;
use golden_mcp::server::{Server, http};
use std::sync::Arc;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let port: u16 = std::env::var("MCP_HTTP_PORT")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(8090);

    let server = Arc::new(
        Server::from_registered()?
            .with_info(golden_mcp::protocol::types::Implementation::new(
                "mcp-weather-http",
                env!("CARGO_PKG_VERSION"),
            ))
            .with_instructions("Weather lookups and temperature conversion."),
    );

    eprintln!(
        "serving {} tools over HTTP on port {port}",
        golden_mcp::registered_tools()?.len()
    );

    // `run_with` builds its own runtime, so this entry point stays synchronous.
    // The closure merges the MCP router into the assembled application router.
    golden_boot::run_with(port, async {}, |router| router.merge(http::router(server)))?;
    Ok(())
}
