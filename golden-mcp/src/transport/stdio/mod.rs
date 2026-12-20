//! Newline framing, pipe ownership and stdio dispatch.

#[cfg(feature = "client")]
pub(crate) mod child;
mod connection;
#[cfg(feature = "client")]
mod exchange;
#[cfg(feature = "server")]
pub(crate) mod server;

#[cfg(feature = "server")]
pub use connection::stdio_server;
pub use connection::{Connection, Frame, Role, Sender};
#[cfg(feature = "client")]
pub(crate) use exchange::StdioExchange;
