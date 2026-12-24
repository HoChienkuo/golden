/// When a compaction is triggered.
#[derive(Clone, Debug)]
pub enum Trigger {
    /// Compact only when the model reports a context-overflow error.
    ///
    /// This is the default for [`Compacting::new`](super::Compacting::new). Use
    /// it as a fallback, or alone when no budget information is available.
    OnError,
    /// Compact when input occupancy reaches this fraction of the context window.
    ///
    /// `Ratio(0.8)` means "compact once 80% of the window is used".
    Ratio(f64),
    /// Compact when the estimated input token count reaches this value.
    Tokens(usize),
    /// Compact when any of the contained triggers fires.
    ///
    /// [`Compacting::default`](super::Compacting::default) uses
    /// `Any([Ratio(0.8), OnError])`: the ratio is the primary trigger and an
    /// overflow error is the fallback.
    Any(Vec<Trigger>),
}

impl Trigger {
    pub(super) fn matches(&self, occupancy: f64, estimated_tokens: u64) -> bool {
        match self {
            Trigger::OnError => false,
            Trigger::Ratio(ratio) => occupancy >= *ratio,
            Trigger::Tokens(limit) => estimated_tokens >= *limit as u64,
            Trigger::Any(triggers) => triggers
                .iter()
                .any(|trigger| trigger.matches(occupancy, estimated_tokens)),
        }
    }
}
