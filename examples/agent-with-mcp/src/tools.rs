//! The weather tools shared by every server binary in this example.
//!
//! Each `#[tool]` registers itself with `inventory`, so any binary that links
//! this module exposes the same tool surface through `Server::from_registered`.

use golden_mcp::tool;

/// Get the current weather for a city, in the given unit.
#[tool]
pub async fn get_weather(
    #[param(description = "City name, e.g. Beijing")] city: String,
    #[param(description = "Temperature unit: celsius or fahrenheit")] unit: Option<String>,
) -> String {
    let unit = unit.unwrap_or_else(|| "celsius".to_string());
    format!("The weather in {city} is 20 degrees {unit}")
}

/// Convert degrees Celsius to Fahrenheit.
#[tool]
pub async fn to_fahrenheit(
    #[param(description = "Temperature in degrees Celsius")] celsius: f64,
) -> String {
    format!("{} °F", celsius * 1.8 + 32.0)
}
