//! The transport seam beneath the client's protocol logic.
//!
//! Dialect negotiation and method shaping are identical on every transport; only
//! how a request reaches the peer differs. [`Exchange`] isolates that difference
//! so stdio and Streamable HTTP share one [`Client`](super::Client) core, and a
//! [`RemoteTool`](super::RemoteTool) works over either without knowing which.
//!
//! Stdio correlates ids over one long-lived connection; HTTP carries each request
//! in its own POST, so it needs no correlation map at all.

use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use serde_json::{Map, Value};
use tokio::io::AsyncRead;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::timeout;

use super::progress::Progress;
use crate::Error;
use crate::async_trait;
use crate::protocol::jsonrpc::{Id, Message, Notification, Outcome, Request};
use crate::protocol::notifications::{CancelledParams, METHOD_PROGRESS, ProgressParams};
use crate::transport::{Connection, Frame, Sender};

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
        let reader = tokio::spawn(read_loop(
            connection,
            Arc::clone(&pending),
            Arc::clone(&progress),
        ));
        Self {
            sender,
            pending,
            next_id: AtomicI64::new(1),
            reader: Some(reader),
            progress,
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

    fn set_progress(&self, progress: Arc<Progress>) {
        // A second handler would be a builder called twice; the first wins, which
        // matches the read loop already holding this cell.
        let _ = self.progress.set(progress);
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
/// Progress notifications are delivered as they arrive; every other notification,
/// server-sent request (forbidden) and undecodable line is ignored.
async fn read_loop<R>(mut connection: Connection<R>, pending: Pending, progress: ProgressCell)
where
    R: AsyncRead + Unpin,
{
    while let Some(frame) = connection.recv().await {
        match frame {
            Frame::Message(Message::Response(response)) => {
                let Some(id) = response.id else { continue };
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
                }
            }
            Frame::Message(Message::Notification(note)) => {
                if note.method != METHOD_PROGRESS {
                    continue;
                }
                let Some(progress) = progress.get() else {
                    continue;
                };
                let Some(params) = note.params else { continue };
                if let Ok(update) = serde_json::from_value::<ProgressParams>(Value::Object(params))
                {
                    progress.deliver(update).await;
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
