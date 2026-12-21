use serde::{Deserialize, Serialize};

use crate::llm::chat::{Content, Message, Role, ToolCall};

/// A persisted message with its metadata.
///
/// One row in the `messages` table. The provider-neutral [`Message`] is what
/// the model sees; [`CheckpointMessage`] wraps it with the metadata persistence
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CheckpointMessage {
    /// The unique id of this record (uuid v7 / ulid).
    pub id: String,

    /// The conversation this message belongs to.
    pub thread_id: String,

    /// The agent run that produced this message.
    ///
    /// One `invoke` / `stream` call = one `run_id`. Consecutive messages
    /// sharing a `run_id` form a single turn (user -> assistant -> tool ...),
    /// which compaction strategies use to keep turns intact.
    pub run_id: String,

    /// Monotonic sequence number within the thread.
    ///
    /// Strictly increasing per `thread_id`. Used as a tiebreaker when two
    /// messages share a `created_at`.
    pub seq: u64,

    /// The role of the message author.
    pub role: Role,

    /// Optional author name supplied to the model.
    #[serde(default)]
    pub name: Option<String>,

    /// The message content.
    pub content: Content,

    /// The tool calls requested by the model (assistant messages).
    pub tool_calls: Vec<ToolCall>,

    /// The id of the tool call this message responds to (tool messages).
    pub tool_call_id: Option<String>,

    /// The reasoning (thinking) the model produced (assistant messages).
    ///
    /// Persisted so that later turns (and runs) can replay it to providers that
    /// require it alongside tool calls.
    #[serde(default)]
    pub reasoning: Option<String>,

    /// The provider's opaque signature for [`Self::reasoning`], if any.
    #[serde(default)]
    pub reasoning_signature: Option<String>,

    /// The creation timestamp (unix seconds).
    pub created_at: i64,

    /// Whether this message is fed to the model as context.
    ///
    /// `true` (the default) for normal messages.
    pub is_context: bool,
}

impl CheckpointMessage {
    /// Wraps a plain message with its persistence metadata.
    pub fn new(
        id: impl Into<String>,
        thread_id: impl Into<String>,
        run_id: impl Into<String>,
        seq: u64,
        message: Message,
        created_at: i64,
    ) -> Self {
        Self {
            id: id.into(),
            thread_id: thread_id.into(),
            run_id: run_id.into(),
            seq,
            role: message.role,
            name: message.name,
            content: message.content,
            tool_calls: message.tool_calls,
            tool_call_id: message.tool_call_id,
            reasoning: message.reasoning,
            reasoning_signature: message.reasoning_signature,
            created_at,
            is_context: true,
        }
    }

    /// Converts a [`Message`] to a stored row, generating a fresh id and
    /// timestamp. `seq` is left at 0 and assigned later by
    /// [`Checkpointer::append`](crate::Checkpointer::append).
    pub fn from_message(msg: &Message, thread_id: &str, run_id: &str) -> Self {
        Self {
            id: msg
                .id
                .clone()
                .unwrap_or_else(|| uuid::Uuid::now_v7().to_string()),
            thread_id: thread_id.to_string(),
            run_id: msg.run_id.clone().unwrap_or_else(|| run_id.to_string()),
            seq: 0,
            role: msg.role,
            name: msg.name.clone(),
            content: msg.content.clone(),
            tool_calls: msg.tool_calls.clone(),
            tool_call_id: msg.tool_call_id.clone(),
            reasoning: msg.reasoning.clone(),
            reasoning_signature: msg.reasoning_signature.clone(),
            created_at: msg.created_at.unwrap_or_else(|| {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs() as i64)
                    .unwrap_or(0)
            }),
            is_context: msg.is_context,
        }
    }
}

impl From<CheckpointMessage> for Message {
    /// Extracts the model-facing message.
    ///
    /// The persistence metadata (`id`, `run_id`, `seq`, `created_at`,
    /// `is_context`) is dropped.
    fn from(stored: CheckpointMessage) -> Self {
        Message {
            role: stored.role,
            content: stored.content,
            name: stored.name,
            tool_calls: stored.tool_calls,
            tool_call_id: stored.tool_call_id,
            reasoning: stored.reasoning,
            reasoning_signature: stored.reasoning_signature,
            id: Some(stored.id),
            run_id: Some(stored.run_id),
            is_context: stored.is_context,
            created_at: Some(stored.created_at),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ContentPart;

    #[test]
    fn ordered_content_survives_checkpoint_conversion() {
        let message = Message::parts(
            Role::Assistant,
            [
                ContentPart::Reasoning {
                    text: String::new(),
                    signature: Some("sig-1".to_string()),
                },
                ContentPart::OpaqueReasoning {
                    data: "encrypted".to_string(),
                },
                ContentPart::ToolCall(ToolCall {
                    id: "tool-1".to_string(),
                    name: "lookup".to_string(),
                    arguments: "{}".to_string(),
                }),
            ],
        );
        let message = message.name("author");
        let expected = message.content.clone();
        let stored = CheckpointMessage::from_message(&message, "thread-1", "run-1");
        let restored: Message = stored.into();

        assert_eq!(restored.content, expected);
        assert_eq!(restored.name.as_deref(), Some("author"));
        assert_eq!(restored.tool_calls.len(), 1);
    }

    #[test]
    fn a_tool_failure_keeps_its_error_flag_when_stored() {
        let failure = Message::tool_error("tool-1", "Error: boom");
        let stored = CheckpointMessage::from_message(&failure, "thread-1", "run-1");

        // The flag rides inside the serialized content, so no extra column is needed.
        let json = serde_json::to_string(&stored.content).expect("serializable content");
        assert!(json.contains("\"is_error\":true"), "{json}");

        let restored: Content = serde_json::from_str(&json).expect("round-trips");
        assert!(
            Message::new(Role::Tool, restored)
                .tool_call_id("tool-1")
                .is_tool_error(),
            "{json}"
        );
        assert!(!Message::tool("tool-1", "ok").is_tool_error());
    }
}
