//! The MCP wire protocol: the JSON-RPC envelope, the MCP payloads, and the
//! bridge to the kernel's tool contract.
//!
//! Types only — no I/O. Transports and the client/server loops build on these.
//!
//! - [`jsonrpc`] is the envelope, kept untyped so unknown methods still decode.
//! - [`types`] holds the common shapes, the tool bridge, resources, prompts
//!   and completions.
//! - [`legacy`] covers the `initialize` lifecycle of protocol version
//!   `2025-06-18`, which stateless peers no longer use.
//! - [`notifications`], [`subscriptions`] and [`mrtr`] cover the out-of-band and
//!   multi round-trip flows.
//! - [`mapping`] converts between the wire types and the kernel's tool contract.
//! - `http` holds the Streamable HTTP header names and value encoding, and
//!   `headers` the `x-mcp-header` schema extension, when either HTTP feature is
//!   enabled.

mod capabilities;
mod completions;
mod content;
mod discovery;
#[cfg(any(feature = "http-client", feature = "http-server"))]
pub mod headers;
#[cfg(any(feature = "http-client", feature = "http-server"))]
pub mod http;
pub mod jsonrpc;
pub mod legacy;
pub mod mapping;
mod metadata;
pub mod mrtr;
pub mod notifications;
mod pagination;
mod prompts;
mod resources;
mod result;
pub mod subscriptions;
mod tools;
pub mod types;

pub use jsonrpc::{Id, Message, Notification, Outcome, Request, Response, RpcError};
pub use legacy::LEGACY_PROTOCOL_VERSION;
pub use types::PROTOCOL_VERSION;

// The wire `Tool` is deliberately not re-exported: the crate root already
// exports the kernel's `Tool` trait. Reach it at `protocol::types::Tool`.
