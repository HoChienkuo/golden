//! The MCP payloads carried inside the JSON-RPC envelope.
//!
//! Modeled on protocol version [`PROTOCOL_VERSION`], which is stateless: there
//! is no `initialize` handshake and no session. Every request declares its
//! version and capabilities in `_meta`, so a server can answer any single
//! request without remembering earlier ones.
//!
//! This module holds the common shapes plus the tool bridge: discovery, tool
//! listing and tool calls. Notifications live in [`super::notifications`],
//! subscription streams in [`super::subscriptions`], and the multi round-trip
//! `input_required` flow in [`super::mrtr`]. Resources, prompts and completion
//! are not modeled yet; unknown fields are preserved meanwhile.
//!
//! Roots, sampling and logging were deprecated in this version and are
//! deliberately absent.

pub use super::capabilities::*;
pub use super::content::*;
pub use super::discovery::*;
pub use super::metadata::*;
pub use super::pagination::*;
pub use super::result::*;
pub use super::tools::*;

#[cfg(test)]
mod tests;
