//! The transport seam beneath the client's protocol logic.
//!
//! Dialect negotiation and method shaping are identical on every transport; only
//! how a request reaches the peer differs. [`Exchange`] isolates that difference
//! so stdio and Streamable HTTP share one [`Client`](crate::client::Client) core, and a
//! [`RemoteTool`](crate::client::RemoteTool) works over either without knowing which.
//!
//! Stdio correlates ids over one long-lived connection; HTTP carries each request
//! in its own POST, so it needs no correlation map at all.

use crate::client::subscription::SubscriptionEvent;
use crate::protocol::jsonrpc::Id;
use crate::protocol::subscriptions::ListenParams;
use crate::{Error, async_trait, client::Progress, protocol::Notification};
use serde_json::{Map, Value};
use std::{sync::Arc, time::Duration};
use tokio::sync::mpsc;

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

    /// Opens a `subscriptions/listen` stream.
    ///
    /// Unlike [`request`](Self::request), the answer is a stream of
    /// notifications followed, on a clean close, by the stream's result. The
    /// exchange allocates the id, routes notifications carrying it to the
    /// returned receiver, and delivers the close as
    /// [`SubscriptionEvent::Closed`].
    async fn listen(
        &self,
        params: ListenParams,
    ) -> Result<(Id, mpsc::Receiver<SubscriptionEvent>), Error> {
        let _ = params;
        Err(Error::Protocol {
            code: crate::protocol::jsonrpc::METHOD_NOT_FOUND,
            message: "subscriptions/listen is not supported by this transport".to_owned(),
            data: None,
        })
    }

    /// Cancels a subscription stream the caller no longer wants.
    ///
    /// Best effort: the transport drops the route and, where the revision has
    /// one, tells the server the request is cancelled. A transport that holds
    /// the stream in a task simply lets it end.
    fn cancel_listen(&self, _id: &Id) {}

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
