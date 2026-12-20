//! Model Context Protocol (MCP) support for Golden.
//!
//! `golden-mcp` bridges the kernel's provider-neutral tool contract and MCP:
//! the `server` half exposes tools registered with [`#[tool]`](macro@tool) to
//! MCP hosts, and the `client` half consumes remote MCP tools as [`Tool`]
//! values that an agent can call through `ToolSet::with_tool`.
//!
//! The crate is also a tool-macro host: an application that depends only on
//! `golden-mcp` can register tools with [`#[tool]`](macro@tool), exactly like
//! one depending on `golden-agent`.
//!
//! [`protocol`] holds the wire types for MCP version
//! [`PROTOCOL_VERSION`](protocol::PROTOCOL_VERSION), which is stateless: no
//! handshake, no session, capabilities declared per request.
//!
//! ```ignore
//! use golden_mcp::tool;
//!
//! /// Convert degrees Celsius to Fahrenheit.
//! #[tool]
//! async fn to_fahrenheit(celsius: f64) -> String {
//!     format!("{} °F", celsius * 1.8 + 32.0)
//! }
//! ```

// `#[tool]` locates its host crate with `proc-macro-crate`. A consumer that
// depends only on `golden-mcp` gets paths rooted at `::golden_mcp`; the alias
// keeps those paths working inside this crate itself.
extern crate self as golden_mcp;

mod error;
pub mod protocol;
pub mod transport;

/// The MCP server exposing tools to a host.
#[cfg(feature = "server")]
pub mod server;

/// The MCP client consuming remote tools as kernel [`Tool`] values.
#[cfg(feature = "client")]
pub mod client;

/// The tool contract, re-exported from the kernel's `tool` domain.
pub mod tool {
    pub use golden_kernel::tool::{
        FromToolSpec, Tool, ToolAnnotations, ToolDefinition, ToolError, ToolSpec, input_schema,
        parse_arguments, registered_tools, render_tools, tool_specs,
    };
}

pub use async_trait::async_trait;
pub use error::Error;
/// Reports progress on the tool call currently running, when the client asked.
#[cfg(feature = "server")]
pub use server::report_progress;
pub use tool::{
    FromToolSpec, Tool, ToolAnnotations, ToolDefinition, ToolError, ToolSpec, input_schema,
    parse_arguments, registered_tools, render_tools, tool_specs,
};

#[doc(inline)]
pub use schemars::JsonSchema;

#[doc(inline)]
pub use golden_macros::tool;

#[doc(hidden)]
pub use golden_kernel::__private;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Echo the text back to prove `#[tool]` resolves through this facade.
    #[tool]
    async fn facade_probe(text: String) -> String {
        text
    }

    #[tokio::test]
    async fn tool_macro_registers_and_calls_through_the_facade() {
        let tools = registered_tools().expect("the probe tool is registered");
        let probe = tools
            .iter()
            .find(|tool| tool.name == "facade_probe")
            .expect("the probe tool is collected by name");
        assert_eq!(probe.spec().annotations, ToolAnnotations::CONSERVATIVE);
        let result = probe
            .call(json!({ "text": "hello mcp" }))
            .await
            .expect("the probe tool echoes its argument");
        assert_eq!(result, "hello mcp");
    }
}
