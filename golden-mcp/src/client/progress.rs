//! Receiving progress notifications for a call in flight.
//!
//! A client opts in per request by putting a `progressToken` in its `_meta`; the
//! server may then report against that token until the request completes.
//! Installing a [`ProgressHandler`] with
//! [`Client::with_progress`](super::Client::with_progress) is what makes this
//! client send a token at all — without one it asks for nothing and a server has
//! no token to report under.
//!
//! Tokens are minted here and must be unique across active requests, so they come
//! from one counter per client. The registry below also enforces the other half of
//! the rule: a notification is delivered only while its token belongs to a request
//! still in flight. A late report arriving after completion is dropped rather than
//! handed to the handler.

use std::collections::HashSet;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

use crate::async_trait;
use crate::protocol::notifications::ProgressParams;
use crate::protocol::types::ProgressToken;

/// Observes progress on a request this client has in flight.
///
/// Called once per notification, in arrival order, before the call's result is
/// returned. Returning is awaited on the transport's read path, so an
/// implementation should hand the update to a UI or channel rather than block.
///
/// ```ignore
/// use std::sync::Arc;
/// use golden_mcp::async_trait;
/// use golden_mcp::client::{Client, ProgressHandler};
/// use golden_mcp::protocol::notifications::ProgressParams;
///
/// struct Print;
///
/// #[async_trait]
/// impl ProgressHandler for Print {
///     async fn progress(&self, update: &ProgressParams) {
///         println!("{:?} {:?}", update.progress, update.message);
///     }
/// }
///
/// # async fn run() -> Result<(), Box<dyn std::error::Error>> {
/// let client = Client::http("http://127.0.0.1:8080/mcp")?.with_progress(Arc::new(Print));
/// # Ok(())
/// # }
/// ```
#[async_trait]
pub trait ProgressHandler: Send + Sync {
    /// Observes one update on an in-flight request.
    async fn progress(&self, update: &ProgressParams);
}

/// The handler plus the tokens whose requests are still running.
///
/// Shared with the transport, which delivers notifications from its own read
/// path and so cannot borrow the client.
pub(crate) struct Progress {
    state: Mutex<ProgressState>,
    next: AtomicI64,
}

struct ProgressState {
    handler: Arc<dyn ProgressHandler>,
    active: HashSet<ProgressToken>,
}

impl Progress {
    /// Reports to `handler`, with no requests in flight yet.
    pub(crate) fn new(handler: Arc<dyn ProgressHandler>) -> Self {
        Self {
            state: Mutex::new(ProgressState {
                handler,
                active: HashSet::new(),
            }),
            next: AtomicI64::new(1),
        }
    }

    /// Keeps the transport's registry and token sequence when replacing the handler.
    pub(super) fn replace_handler(&self, handler: Arc<dyn ProgressHandler>) {
        let previous = std::mem::replace(&mut self.lock().handler, handler);
        drop(previous);
    }

    /// Mints a token and marks it active, returning it for the request's `_meta`.
    pub(crate) fn begin(&self) -> ProgressToken {
        let token = ProgressToken::Number(self.next.fetch_add(1, Ordering::Relaxed));
        self.lock().active.insert(token.clone());
        token
    }

    /// Retires a token, so any later report against it is ignored.
    pub(crate) fn finish(&self, token: &ProgressToken) {
        self.lock().active.remove(token);
    }

    /// Delivers an update, but only for a request still in flight.
    ///
    /// A token this client never minted, or one already retired, is dropped: the
    /// specification allows notifications only for an active request, and a peer
    /// reporting after completion must not reach the handler.
    pub(crate) async fn deliver(&self, update: ProgressParams) {
        let handler = {
            let state = self.lock();
            if !state.active.contains(&update.progress_token) {
                return;
            }
            Arc::clone(&state.handler)
        };
        handler.progress(&update).await;
    }

    /// Locks the active set, tolerating a panic in another holder.
    fn lock(&self) -> std::sync::MutexGuard<'_, ProgressState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Counts the updates a handler actually sees.
    struct Counting(AtomicUsize);

    #[async_trait]
    impl ProgressHandler for Counting {
        async fn progress(&self, _update: &ProgressParams) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn progress() -> (Arc<Progress>, Arc<Counting>) {
        let handler = Arc::new(Counting(AtomicUsize::new(0)));
        let sink = Arc::new(Progress::new(
            Arc::clone(&handler) as Arc<dyn ProgressHandler>
        ));
        (sink, handler)
    }

    #[tokio::test]
    async fn minted_tokens_are_unique() {
        let (sink, _) = progress();
        assert_ne!(sink.begin(), sink.begin());
    }

    #[tokio::test]
    async fn an_active_token_is_delivered() {
        let (sink, handler) = progress();
        let token = sink.begin();
        sink.deliver(ProgressParams::new(token, 1.0)).await;
        assert_eq!(handler.0.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_finished_token_is_ignored() {
        let (sink, handler) = progress();
        let token = sink.begin();
        sink.finish(&token);
        sink.deliver(ProgressParams::new(token, 1.0)).await;
        assert_eq!(
            handler.0.load(Ordering::SeqCst),
            0,
            "no report after completion"
        );
    }

    #[tokio::test]
    async fn an_unknown_token_is_ignored() {
        let (sink, handler) = progress();
        sink.begin();
        sink.deliver(ProgressParams::new(
            ProgressToken::String("not-mine".to_owned()),
            1.0,
        ))
        .await;
        assert_eq!(handler.0.load(Ordering::SeqCst), 0);
    }
}
