//! A minimal MCP stdio server: registered `#[tool]` functions, nothing else.
//!
//! Run it directly to talk MCP over stdin/stdout, or let `agent-with-mcp` spawn
//! it. Diagnostics go to stderr, which is never protocol traffic.

use golden_mcp::server::Server;
use golden_mcp::tool;
use golden_mcp::transport::stdio_server;

/// Get the current weather for a city, in the given unit.
#[tool]
async fn get_weather(
    #[param(description = "City name, e.g. Beijing")] city: String,
    #[param(description = "Temperature unit: celsius or fahrenheit")] unit: Option<String>,
) -> String {
    let unit = unit.unwrap_or_else(|| "celsius".to_string());
    format!("The weather in {city} is 20 degrees {unit}")
}

/// Convert degrees Celsius to Fahrenheit.
#[tool]
async fn to_fahrenheit(
    #[param(description = "Temperature in degrees Celsius")] celsius: f64,
) -> String {
    format!("{} °F", celsius * 1.8 + 32.0)
}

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
