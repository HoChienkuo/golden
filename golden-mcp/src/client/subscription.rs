//! Client-side subscriptions: consuming notifications from `subscriptions/listen`.
//!
//! A subscription is a long-lived stream rather than a single request/response.
//! [`Client::subscribe`](super::Client::subscribe) sends the request, waits for
//! the server's acknowledgement, and returns a [`Subscription`] that yields every
//! notification the server pushes until it closes the stream.
//!
//! The transport delivers notifications as they arrive and routes them by
//! subscription id, so a stream may share a connection with ordinary requests
//! and other subscriptions. Dropping the [`Subscription`] cancels it.
//!
//! A change notification makes the cached listing stale, so this module also
//! owns the invalidation: whenever `tools/list_changed` arrives, the client's
//! tool cache is cleared so the next [`Client::tools`](super::Client::tools)
//! re-reads the listing.

use std::sync::Arc;

use tokio::sync::mpsc;

use super::Client;
use crate::protocol::jsonrpc::Id;
use crate::protocol::notifications::ServerNotification;
use crate::protocol::subscriptions::{ListenParams, SubscriptionFilter};
use crate::transport::exchange::Exchange;

/// How many notifications a subscription buffers before its reader must catch up.
pub(crate) const SUBSCRIPTION_BUFFER: usize = 16;

/// One event from an open subscription stream.
#[derive(Clone, Debug, PartialEq)]
pub enum SubscriptionEvent {
    /// A notification the client subscribed to.
    Notification(ServerNotification),
    /// The server closed the stream cleanly with a `ListenResult`.
    Closed,
}

/// An open `subscriptions/listen` stream.
///
/// Yield notifications with [`Subscription::next`]. Dropping it cancels the
/// stream: the transport stops routing to it and the server sees the request
/// cancelled. The stream ends on [`SubscriptionEvent::Closed`] when the server
/// tears it down, or by returning `None` from [`next`](Subscription::next) when
/// the transport closes first.
pub struct Subscription {
    id: Id,
    events: mpsc::Receiver<SubscriptionEvent>,
    /// Used to invalidate the tool cache on a list-changed notification.
    client: Arc<Client>,
    /// Cancels the stream on the transport when this handle is dropped.
    exchange: Arc<dyn Exchange>,
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.exchange.cancel_listen(&self.id);
    }
}

impl std::fmt::Debug for Subscription {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Subscription")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

impl Subscription {
    /// Builds a subscription bound to `id` over `events`.
    pub(crate) fn new(
        id: Id,
        events: mpsc::Receiver<SubscriptionEvent>,
        client: Arc<Client>,
        exchange: Arc<dyn Exchange>,
    ) -> Self {
        Self {
            id,
            events,
            client,
            exchange,
        }
    }

    /// The id of the `subscriptions/listen` request that opened this stream.
    pub fn id(&self) -> &Id {
        &self.id
    }

    /// Waits for the next event on the stream.
    ///
    /// Returns `None` once the transport has closed and nothing further will
    /// arrive, which is distinct from [`SubscriptionEvent::Closed`]: the former
    /// is an abrupt close, the latter a clean server teardown.
    ///
    /// A `tools/list_changed` notification also invalidates the client's tool
    /// cache, so the next [`Client::tools`](super::Client::tools) re-reads it.
    pub async fn next(&mut self) -> Option<SubscriptionEvent> {
        let event = self.events.recv().await?;
        if let SubscriptionEvent::Notification(ServerNotification::ToolsListChanged(_)) = &event {
            self.client.invalidate_cache();
        }
        Some(event)
    }
}

/// A sender into the channel the transport routes to, shared by both transports.
pub(crate) type SubscriptionSender = mpsc::Sender<SubscriptionEvent>;

impl Client {
    /// Opens a subscription stream for the types in `filter`.
    ///
    /// Sends `subscriptions/listen` and returns a [`Subscription`] reading the
    /// stream. The first event is the server's
    /// [`SubscriptionsAcknowledged`](crate::protocol::notifications::ServerNotification::SubscriptionsAcknowledged)
    /// notification, naming the types it agreed to send; subscribed changes
    /// follow until the server closes the stream.
    ///
    /// Only the stateless revision has this flow; the legacy revision has no
    /// `subscriptions/listen`, so this is an error there.
    ///
    /// A `tools/list_changed` notification invalidates the cached tool listing
    /// automatically, so the next [`Client::tools`](super::Client::tools) call
    /// re-reads it without the caller having to react.
    pub async fn subscribe(
        self: &Arc<Self>,
        filter: SubscriptionFilter,
    ) -> Result<Subscription, crate::Error> {
        if self.resolved().await?.legacy {
            return Err(crate::Error::Protocol {
                code: crate::protocol::jsonrpc::METHOD_NOT_FOUND,
                message: "subscriptions/listen does not exist in the legacy revision".to_owned(),
                data: None,
            });
        }
        let mut params = ListenParams::new(filter);
        params.meta = self.meta();
        let (id, events) = self.exchange.listen(params).await?;
        Ok(Subscription::new(
            id,
            events,
            Arc::clone(self),
            self.exchange(),
        ))
    }
}

/// Builds the `subscriptionId`-keyed routing table for one client's streams.
///
/// Shared between the client and its transport: the client registers a channel
/// when it opens a stream and the transport pushes notifications into it as they
/// arrive. Keyed by the request id, which the server echoes as the stream id.
pub(crate) struct SubscriptionRoutes {
    routes: std::sync::Mutex<std::collections::HashMap<Id, SubscriptionSender>>,
}

impl SubscriptionRoutes {
    /// An empty routing table.
    pub(crate) fn new() -> Self {
        Self {
            routes: std::sync::Mutex::new(std::collections::HashMap::new()),
        }
    }

    /// Registers `sender` for `id`, returning the receiver the caller reads.
    pub(crate) fn register(&self, id: Id) -> mpsc::Receiver<SubscriptionEvent> {
        let (tx, rx) = mpsc::channel(SUBSCRIPTION_BUFFER);
        self.routes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(id, tx);
        rx
    }

    /// Delivers a notification to the stream it names, if any subscriber is open.
    ///
    /// Returns whether it matched a live route, so a transport can tell a
    /// subscription notification from one it should handle itself.
    pub(crate) fn deliver(&self, id: &Id, event: SubscriptionEvent) -> bool {
        let routes = self
            .routes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match routes.get(id) {
            Some(tx) => tx.try_send(event).is_ok(),
            None => false,
        }
    }

    /// Removes the route for `id`, cancelling its stream.
    pub(crate) fn remove(&self, id: &Id) {
        self.routes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::notifications::ListChangedParams;

    #[test]
    fn a_registered_route_receives_the_event_for_its_id() {
        let routes = SubscriptionRoutes::new();
        let mut rx = routes.register(Id::Number(3));
        let params = ListChangedParams {
            params: crate::protocol::notifications::NotificationParams::default()
                .on_stream(Id::Number(3)),
        };
        let event = SubscriptionEvent::Notification(ServerNotification::ToolsListChanged(params));
        assert!(routes.deliver(&Id::Number(3), event.clone()));
        assert_eq!(rx.try_recv().unwrap(), event);
    }

    #[test]
    fn an_unknown_id_is_not_delivered() {
        let routes = SubscriptionRoutes::new();
        let params = ListChangedParams::default();
        let event = SubscriptionEvent::Notification(ServerNotification::ToolsListChanged(params));
        assert!(!routes.deliver(&Id::Number(99), event));
    }

    #[test]
    fn removing_a_route_stops_delivery() {
        let routes = SubscriptionRoutes::new();
        let _rx = routes.register(Id::String("s".to_owned()));
        routes.remove(&Id::String("s".to_owned()));
        let event = SubscriptionEvent::Notification(ServerNotification::ToolsListChanged(
            ListChangedParams::default(),
        ));
        assert!(!routes.deliver(&Id::String("s".to_owned()), event));
    }
}
