//! Transports carry the protocol's [`Message`](crate::protocol::Message) values
//! between peers.
//!
//! The MCP framing is transport-agnostic: one compact JSON message per line, no
//! embedded newlines, no batching. [`stdio`] implements that framing over any
//! [`AsyncRead`](tokio::io::AsyncRead) / [`AsyncWrite`](tokio::io::AsyncWrite)
//! pair, so it works over a child process's pipes, a Unix socket or a TCP stream
//! alike. Only the process lifecycle (spawning, stdin EOF as the shutdown
//! signal) is specific to stdio; the framing here does not depend on it.

pub mod stdio;

pub use stdio::{Connection, Frame, Role, Sender};

#[cfg(feature = "server")]
pub use stdio::stdio_server;
