//! Streamable HTTP transport.
#[cfg(feature = "http-client")]
mod client;
#[cfg(feature = "http-server")]
pub mod server;
