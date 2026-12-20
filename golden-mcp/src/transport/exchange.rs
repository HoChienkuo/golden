//! The transport seam beneath the client's protocol logic.
//!
//! Dialect negotiation and method shaping are identical on every transport; only
//! how a request reaches the peer differs. [`Exchange`] isolates that difference
//! so stdio and Streamable HTTP share one [`Client`](crate::client::Client) core, and a
//! [`RemoteTool`](crate::client::RemoteTool) works over either without knowing which.
//!
//! Stdio correlates ids over one long-lived connection; HTTP carries each request
//! in its own POST, so it needs no correlation map at all.

use crate::{Error, async_trait, client::Progress, protocol::Notification};
use serde_json::{Map, Value};
use std::{sync::Arc, time::Duration};

/// How one request/notification pair reaches the peer.
#[async_trait]
pub(crate) trait Exchange: Send + Sync {
    /// Sends a request and returns its raw result payload.
    ///
    /// Parameters arrive already shaped for the negotiated dialect. A JSON-RPC
    /// error comes back as [`Error::Protocol`]; `deadline` bounds the wait.
    async fn request(
        &self,
        method: &str,
        params: Map<String, Value>,
        deadline: Duration,
    ) -> Result<Value, Error>;

    /// Sends a notification, which expects no response.
    async fn notify(&self, notification: Notification) -> Result<(), Error>;

    /// Whether this transport requires `x-mcp-header` annotations to be honored.
    ///
    /// Only Streamable HTTP mirrors arguments into headers, so only there must an
    /// invalid annotation exclude a tool from listing. Stdio may ignore them.
    fn mirrors_headers(&self) -> bool {
        false
    }

    /// Caches an advertised schema for transports that mirror arguments.
    ///
    /// A call's parameter headers can only be derived from the tool's
    /// `inputSchema`, which arrives with the listing rather than the call. Stdio
    /// has no use for it and drops it.
    fn remember_schema(&self, _name: &str, _schema: &Value) {}

    /// Installs the sink that progress notifications are delivered to.
    ///
    /// Called once when a [`ProgressHandler`](crate::client::ProgressHandler) is attached,
    /// before any request is sent. A transport that cannot carry notifications
    /// leaves this unimplemented and simply never delivers.
    fn set_progress(&self, _progress: Arc<Progress>) {}
}
