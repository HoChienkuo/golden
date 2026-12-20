//! The MCP wire protocol: the JSON-RPC envelope, the MCP payloads, and the
//! bridge to the kernel's tool contract.
//!
//! Types only — no I/O. Transports and the client/server loops build on these.

pub mod jsonrpc;
pub mod mapping;
pub mod types;

pub use jsonrpc::{Id, Message, Notification, Outcome, Request, Response, RpcError};
pub use types::PROTOCOL_VERSION;

// The wire `Tool` is deliberately not re-exported: the crate root already
// exports the kernel's `Tool` trait. Reach it at `protocol::types::Tool`.
