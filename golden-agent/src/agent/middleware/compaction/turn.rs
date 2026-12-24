use crate::llm::chat::Message;

/// A contiguous run of messages sharing one `run_id` — one conversation turn.
///
/// Keeping whole turns together prevents a compaction from separating an
/// assistant's `tool_calls` from the `role=tool` message that answers them,
/// which providers reject.
#[derive(Debug, Clone)]
pub struct Turn {
    /// The run that produced these messages, if any.
    pub run_id: Option<String>,
    /// The messages in this turn, in order.
    pub messages: Vec<Message>,
}
