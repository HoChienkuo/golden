//! The MCP wire protocol: the JSON-RPC envelope, the MCP payloads, and the
//! bridge to the kernel's tool contract.
//!
//! Types only — no I/O. Transports and the client/server loops build on these.
//!
//! - [`jsonrpc`] is the envelope, kept untyped so unknown methods still decode.
//! - [`types`] holds the common shapes and the tool bridge.
//! - [`notifications`], [`subscriptions`] and [`mrtr`] cover the out-of-band and
//!   multi round-trip flows.
//! - [`mapping`] converts between the wire types and the kernel's tool contract.

pub mod jsonrpc;
pub mod mapping;
pub mod mrtr;
pub mod notifications;
pub mod subscriptions;
pub mod types;

pub use jsonrpc::{Id, Message, Notification, Outcome, Request, Response, RpcError};
pub use types::PROTOCOL_VERSION;

// The wire `Tool` is deliberately not re-exported: the crate root already
// exports the kernel's `Tool` trait. Reach it at `protocol::types::Tool`.
