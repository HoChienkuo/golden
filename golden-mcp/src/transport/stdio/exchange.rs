//! Correlate stdio requests with responses on a shared connection.
use crate::Error;
use crate::async_trait;
use crate::client::Progress;
use crate::client::subscription::{SubscriptionEvent, SubscriptionRoutes};
use crate::protocol::jsonrpc::{Id, Message, Notification, Outcome, Request};
use crate::protocol::notifications::{
    CancelledParams, METHOD_PROGRESS, ProgressParams, ServerNotification,
};
use crate::protocol::subscriptions::ListenParams;
use crate::transport::exchange::Exchange;
use crate::transport::{Connection, Frame, Sender};
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::io::AsyncRead;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::timeout;

/// The waiters for in-flight stdio requests, keyed by the id the response echoes.
type Pending = Arc<Mutex<HashMap<Id, oneshot::Sender<Result<Value, Error>>>>>;

/// The progress sink, installed after the read loop is already running.
type ProgressCell = Arc<OnceLock<Arc<Progress>>>;

/// Stdio: one connection, a background read loop, ids correlating responses.
pub(crate) struct StdioExchange {
    sender: Sender,
    pending: Pending,
    next_id: AtomicI64,
    reader: Option<JoinHandle<()>>,
    /// Where progress goes, shared with the read loop. Set once, before any
    /// request carries a token, so the loop never sees a half-installed sink.
    progress: Arc<OnceLock<Arc<Progress>>>,
    /// Where subscription notifications go, keyed by the stream id.
    routes: Arc<SubscriptionRoutes>,
}

impl StdioExchange {
    /// Builds the exchange over `connection`, spawning its read loop.
    ///
    /// Must run inside a Tokio runtime: both halves are owned by tasks.
    pub(crate) fn new<R>(connection: Connection<R>) -> Self
    where
        R: AsyncRead + Unpin + Send + 'static,
    {
        let sender = connection.sender();
        let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
        let progress = Arc::new(OnceLock::new());
        let routes = Arc::new(SubscriptionRoutes::new());
        let reader = tokio::spawn(read_loop(
            connection,
            Arc::clone(&pending),
            Arc::clone(&progress),
            Arc::clone(&routes),
        ));
        Self {
            sender,
            pending,
            next_id: AtomicI64::new(1),
            reader: Some(reader),
            progress,
            routes,
        }
    }

    /// Locks the waiter map, recovering from a poisoned lock rather than
    /// panicking: a panic elsewhere must not wedge every later request.
    fn lock(
        &self,
    ) -> std::sync::MutexGuard<'_, HashMap<Id, oneshot::Sender<Result<Value, Error>>>> {
        self.pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

// Dropping the caller's future must also release its waiter.
struct Waiter<'a> {
    exchange: &'a StdioExchange,
    id: Id,
    sent: bool,
}

impl Drop for Waiter<'_> {
    fn drop(&mut self) {
        let pending = self.exchange.lock().remove(&self.id);
        if pending.is_some() && self.sent {
            // Cancellation is best effort, even when the writer is blocked.
            self.exchange
                .sender
                .try_notify(CancelledParams::new(self.id.clone()).into_notification());
        }
    }
}

#[async_trait]
impl Exchange for StdioExchange {
    async fn request(
        &self,
        method: &str,
        params: Map<String, Value>,
        deadline: Duration,
    ) -> Result<Value, Error> {
        let id = Id::Number(self.next_id.fetch_add(1, Ordering::Relaxed));
        let (tx, rx) = oneshot::channel();
        self.lock().insert(id.clone(), tx);

        let request = Request::new(id.clone(), method, params);
        let mut waiter = Waiter {
            exchange: self,
            id,
            sent: false,
        };
        timeout(deadline, async {
            self.sender.send(Message::Request(request)).await?;
            waiter.sent = true;
            rx.await.map_err(|_| Error::TransportClosed)?
        })
        .await
        .map_err(|_| Error::Timeout)?
    }

    async fn notify(&self, notification: Notification) -> Result<(), Error> {
        self.sender.send(Message::Notification(notification)).await
    }

    async fn listen(
        &self,
        params: ListenParams,
    ) -> Result<(Id, mpsc::Receiver<SubscriptionEvent>), Error> {
        let id = Id::Number(self.next_id.fetch_add(1, Ordering::Relaxed));
        // Register before sending, so a notification racing ahead of the
        // acknowledgement still finds its route.
        let rx = self.routes.register(id.clone());
        let map = serde_json::to_value(params)?
            .as_object()
            .cloned()
            .unwrap_or_default();
        let request = Request::new(
            id.clone(),
            crate::protocol::subscriptions::METHOD_LISTEN,
            map,
        );
        self.sender.send(Message::Request(request)).await?;
        Ok((id, rx))
    }

    fn set_progress(&self, progress: Arc<Progress>) {
        // The client replaces handlers inside this shared sink.
        let _ = self.progress.set(progress);
    }

    fn cancel_listen(&self, id: &Id) {
        self.routes.remove(id);
        // Tell the server the request is over, so it stops pushing changes.
        self.sender
            .try_notify(CancelledParams::new(id.clone()).into_notification());
    }
}

impl Drop for StdioExchange {
    fn drop(&mut self) {
        if let Some(reader) = self.reader.take() {
            reader.abort();
        }
    }
}

/// Routes responses to their waiters until EOF, then fails whatever is left.
///
/// Progress notifications are delivered as they arrive; a notification naming a
/// subscription stream is routed to that stream's subscriber. Every other
/// notification, server-sent request (forbidden) and undecodable line is
/// ignored.
async fn read_loop<R>(
    mut connection: Connection<R>,
    pending: Pending,
    progress: ProgressCell,
    routes: Arc<SubscriptionRoutes>,
) where
    R: AsyncRead + Unpin,
{
    while let Some(frame) = connection.recv().await {
        match frame {
            Frame::Message(Message::Response(response)) => {
                let Some(id) = response.id else { continue };
                // A listen request is answered only when the stream closes, and
                // that result is routed to the subscriber rather than a waiter.
                let waiter = pending
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .remove(&id);
                if let Some(waiter) = waiter {
                    let outcome = match response.outcome {
                        Outcome::Result(value) => Ok(value),
                        Outcome::Error(error) => Err(Error::from(error)),
                    };
                    let _ = waiter.send(outcome);
                } else if routes.deliver(&id, SubscriptionEvent::Closed) {
                    // The clean close of a subscribed stream.
                }
            }
            Frame::Message(Message::Notification(note)) => {
                if note.method == METHOD_PROGRESS {
                    let Some(progress) = progress.get() else {
                        continue;
                    };
                    let Some(params) = note.params else { continue };
                    if let Ok(update) =
                        serde_json::from_value::<ProgressParams>(Value::Object(params))
                    {
                        progress.deliver(update).await;
                    }
                    continue;
                }
                // A notification on a subscription stream names its stream id.
                let decoded = ServerNotification::from_notification(note);
                if let Some(stream) = decoded.subscription_id().cloned() {
                    routes.deliver(&stream, SubscriptionEvent::Notification(decoded));
                }
            }
            _ => {}
        }
    }

    let mut pending = pending
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    for (_, waiter) in pending.drain() {
        let _ = waiter.send(Err(Error::TransportClosed));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn stalled_writer_cannot_block_timeouts_or_cancellation() {
        let (stream, _peer) = tokio::io::duplex(1);
        let (read, write) = tokio::io::split(stream);
        let exchange = StdioExchange::new(Connection::client(read, write));
        let requests =
            (0..40).map(|_| exchange.request("ping", Map::new(), Duration::from_millis(20)));
        let results = timeout(
            Duration::from_secs(2),
            futures_util::future::join_all(requests),
        )
        .await
        .unwrap();
        assert!(results.iter().all(|r| matches!(r, Err(Error::Timeout))));
        assert!(exchange.lock().is_empty());
    }

    #[tokio::test]
    async fn dropping_request_removes_waiter() {
        let (stream, _peer) = tokio::io::duplex(256);
        let (read, write) = tokio::io::split(stream);
        let exchange = StdioExchange::new(Connection::client(read, write));
        let mut request = exchange.request("ping", Map::new(), Duration::from_secs(30));
        assert!(futures_util::poll!(&mut request).is_pending());
        assert_eq!(exchange.lock().len(), 1);
        drop(request);
        assert!(exchange.lock().is_empty());
    }
}
