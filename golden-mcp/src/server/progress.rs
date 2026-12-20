//! Reporting progress from inside a running tool.
//!
//! The kernel's tool contract is one-shot — `call(args) -> Result<String, ToolError>`
//! takes no channel to report on — so a tool cannot be handed a reporter as an
//! argument without changing every implementation in the ecosystem. Instead the
//! server scopes a task-local around the call and [`report_progress`] reads it.
//! A tool body reaches the reporter through the ambient task rather than through
//! its signature, which keeps the kernel contract untouched.
//!
//! Nothing is reported unless the client asked: a request carrying no
//! `progressToken` gets no reporter, and [`report_progress`] then does nothing.
//! That is what makes the specification's rule true by construction — a progress
//! notification may only reference a token from an active request.
//!
//! ```ignore
//! use golden_mcp::{report_progress, tool};
//!
//! /// Reindex a repository, reporting how far along the walk is.
//! #[tool]
//! async fn reindex(root: String) -> String {
//!     for done in 1..=3 {
//!         report_progress(done as f64, Some(3.0), Some("walking")).await;
//!     }
//!     format!("indexed {root}")
//! }
//! ```

use tokio::sync::mpsc;
use tokio::task_local;

use crate::protocol::jsonrpc::Notification;
use crate::protocol::notifications::ProgressParams;
use crate::protocol::types::ProgressToken;

task_local! {
    /// The reporter for the call currently running on this task, if any.
    static REPORTER: Reporter;
}

/// Where a running call sends its progress notifications.
///
/// Cloning shares the monotonic cursor, so every report from one call is ordered
/// against the others regardless of which clone made it.
#[derive(Clone)]
pub(crate) struct Reporter {
    token: ProgressToken,
    events: mpsc::Sender<Notification>,
    /// The last value sent, so a later report can be checked against it.
    last: std::sync::Arc<std::sync::Mutex<Option<f64>>>,
}

impl Reporter {
    /// Reports to `events` under the token the client supplied.
    pub(crate) fn new(token: ProgressToken, events: mpsc::Sender<Notification>) -> Self {
        Self {
            token,
            events,
            last: std::sync::Arc::new(std::sync::Mutex::new(None)),
        }
    }

    /// Sends one update, unless it would break the ordering the protocol requires.
    ///
    /// `progress` must increase with every notification, so a value that does not
    /// exceed the previous one is dropped rather than put on the wire. A closed
    /// channel means the request already finished; nothing more may be sent for it.
    async fn report(&self, progress: f64, total: Option<f64>, message: Option<String>) {
        {
            let mut last = self
                .last
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(previous) = *last
                && progress <= previous
            {
                return;
            }
            *last = Some(progress);
        }
        let mut params = ProgressParams::new(self.token.clone(), progress);
        params.total = total;
        params.message = message;
        // A failed send means the receiver is gone: the call completed or was
        // cancelled, and the specification forbids reporting after completion.
        let _ = self.events.send(params.into_notification()).await;
    }
}

/// Runs `future` with `reporter` installed as the ambient progress sink.
pub(crate) async fn scoped<F>(reporter: Reporter, future: F) -> F::Output
where
    F: Future,
{
    REPORTER.scope(reporter, future).await
}

/// Reports progress on the tool call currently running, if the client asked for it.
///
/// Does nothing when the caller supplied no `progressToken`, when called outside
/// a tool call, or once the call has finished — a tool may keep running after its
/// request was cancelled, and must not report then.
///
/// `progress` must increase across calls; a value that does not exceed the last
/// one reported is dropped, because the protocol requires monotonic progress.
/// `total` may be omitted when the amount of work is unknown, and `message`
/// should describe the current step for a human reader.
pub async fn report_progress(progress: f64, total: Option<f64>, message: Option<&str>) {
    // `try_with` rather than `with`: outside a scoped call there is no reporter,
    // and that is a normal situation rather than an error.
    let Ok(reporter) = REPORTER.try_with(Clone::clone) else {
        return;
    };
    reporter
        .report(progress, total, message.map(str::to_owned))
        .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Collects everything a reporter puts on its channel.
    fn channel() -> (mpsc::Sender<Notification>, mpsc::Receiver<Notification>) {
        mpsc::channel(16)
    }

    #[tokio::test]
    async fn reporting_outside_a_call_does_nothing() {
        // No scope installed: this must be a no-op, not a panic.
        report_progress(1.0, None, None).await;
    }

    #[tokio::test]
    async fn a_report_carries_the_token_and_the_optional_fields() {
        let (tx, mut rx) = channel();
        let reporter = Reporter::new(ProgressToken::String("t-1".to_owned()), tx);
        scoped(reporter, async {
            report_progress(0.5, Some(2.0), Some("halfway")).await;
        })
        .await;
        let note = rx.recv().await.expect("one notification");
        assert_eq!(note.method, "notifications/progress");
        let params = note.params.expect("progress params");
        assert_eq!(params["progressToken"], "t-1");
        assert_eq!(params["progress"], 0.5);
        assert_eq!(params["total"], 2.0);
        assert_eq!(params["message"], "halfway");
    }

    #[tokio::test]
    async fn a_non_increasing_value_is_dropped() {
        let (tx, mut rx) = channel();
        let reporter = Reporter::new(ProgressToken::Number(7), tx);
        scoped(reporter, async {
            report_progress(2.0, None, None).await;
            report_progress(2.0, None, None).await; // equal: not an increase
            report_progress(1.0, None, None).await; // lower: still not an increase
            report_progress(3.0, None, None).await;
        })
        .await;
        let first = rx.recv().await.unwrap();
        assert_eq!(first.params.unwrap()["progress"], 2.0);
        let second = rx.recv().await.unwrap();
        assert_eq!(second.params.unwrap()["progress"], 3.0);
        assert!(
            rx.try_recv().is_err(),
            "only the increasing reports survive"
        );
    }

    #[tokio::test]
    async fn nothing_is_reported_once_the_receiver_is_gone() {
        let (tx, rx) = channel();
        let reporter = Reporter::new(ProgressToken::Number(1), tx);
        drop(rx); // the request finished
        scoped(reporter, async {
            report_progress(1.0, None, None).await;
        })
        .await;
        // Reaching here without hanging or panicking is the assertion: a closed
        // channel must not wedge the tool.
    }

    #[tokio::test]
    async fn clones_share_one_ordering_cursor() {
        let (tx, mut rx) = channel();
        let reporter = Reporter::new(ProgressToken::Number(1), tx);
        let clone = reporter.clone();
        scoped(reporter, async move {
            clone.report(5.0, None, None).await;
            // Same cursor, so a lower value from the other clone is still dropped.
            report_progress(4.0, None, None).await;
        })
        .await;
        assert_eq!(rx.recv().await.unwrap().params.unwrap()["progress"], 5.0);
        assert!(rx.try_recv().is_err());
    }
}
