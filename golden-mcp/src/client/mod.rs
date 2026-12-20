//! The MCP client: consuming remote tools as kernel [`Tool`] values.
//!
//! [`Client`](crate::client::Client) correlates requests with responses over a
//! [`Connection`](crate::transport::Connection);
//! [`Client::tools`](crate::client::Client::tools) turns each advertisement into
//! a [`RemoteTool`](crate::client::RemoteTool), which implements the kernel tool
//! contract and can be handed straight to an agent's tool set.
//! [`StdioClient`](crate::client::StdioClient) owns a server running as a child
//! process.
//!
//! The dialect is negotiated once per connection: by default the client probes
//! `server/discover` and falls back to the legacy `2025-06-18` `initialize`
//! handshake when the server does not know that method.
//! [`Mode`](crate::client::Mode) pins one revision instead of probing.
//!
//! A call that answers `input_required` is fulfilled through an
//! [`ElicitationHandler`](crate::client::ElicitationHandler) installed with
//! [`Client::with_elicitation`](crate::client::Client::with_elicitation): the
//! client gathers the answers and retries the call, echoing the server's opaque
//! state. Without a handler no elicitation capability is declared, and a server
//! that asks anyway is a protocol error.
//!
//! Discovery and tool listings are cached for as long as the server's `ttlMs`
//! hint keeps them fresh, so a repeated read costs no round trip. Call results
//! are never cached. [`Client::invalidate_cache`](crate::client::Client::invalidate_cache)
//! discards both listings early.
//!
//! Request-scoped progress notifications are delivered to a
//! [`ProgressHandler`](crate::client::ProgressHandler) installed with
//! [`Client::with_progress`](crate::client::Client::with_progress): each call
//! attempt advertises a `progressToken` and the server may report against it
//! until that attempt completes. Without a handler no token is sent.
//!
//! Only discovery/handshake, `tools/list` and `tools/call` are issued; other
//! server notifications (subscriptions) are not consumed yet.
//!
//! ```ignore
//! use golden_mcp::client::StdioClient;
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let server = StdioClient::spawn("my-mcp-server", ["--stdio"])?;
//! let tools = server.client().tools().await?;
//! for tool in &tools {
//!     println!("{}", tool.spec().name);
//! }
//! drop(tools);
//! server.shutdown().await?;
//! # Ok(())
//! # }
//! ```

mod cache;
mod elicitation;
mod exchange;
/// The Streamable HTTP client transport, when `http-client` is enabled.
#[cfg(feature = "http-client")]
mod http;
mod progress;
mod remote_tool;
mod request;
mod stdio;

pub use elicitation::ElicitationHandler;
pub use progress::ProgressHandler;
pub use remote_tool::RemoteTool;
pub use request::{Client, Mode};
pub use stdio::StdioClient;
