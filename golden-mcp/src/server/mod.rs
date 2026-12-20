//! The MCP server: exposing tools to a host over a transport.
//!
//! [`Server`](crate::server::Server) is the stateless request handler — one
//! request in, one response out, with no session between them.
//! [`serve`](crate::server::serve) drives it over a
//! [`Connection`](crate::transport::Connection), running calls concurrently and
//! honoring cancellation.
//!
//! Only the tool surface is implemented here: `server/discover`, `tools/list`
//! and `tools/call`. Subscription streams and the multi round-trip
//! `input_required` flow are not produced yet; unknown methods are reported as
//! not found.
//!
//! A tool may report progress on a call whose request carried a `progressToken`
//! by awaiting [`report_progress`]; the transports carry
//! those notifications before the response.
//!
//! ```ignore
//! use std::sync::Arc;
//! use golden_mcp::server::{Server, serve};
//! use golden_mcp::transport::stdio_server;
//!
//! # async fn run() -> Result<(), golden_mcp::Error> {
//! let server = Arc::new(Server::from_registered()?);
//! serve(stdio_server(), server).await
//! # }
//! ```

mod handler;
/// The Streamable HTTP transport, when the `http-server` feature is enabled.
#[cfg(feature = "http-server")]
pub mod http;
mod legacy;
mod progress;
mod run;

pub use handler::Server;
pub use progress::report_progress;
pub use run::serve;
