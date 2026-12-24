use serde::{Deserialize, Serialize};

/// The role of a message author.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// A system instruction.
    System,
    /// A user turn.
    User,
    /// An assistant turn.
    Assistant,
    /// The result of a tool call.
    Tool,
}

/// The content of a message.
///
/// Content is either a plain string ([`Content::Text`]) or an ordered list of
/// typed parts ([`Content::Parts`]). Parts represent multimodal input as well as
/// assistant reasoning and tool-use blocks that must retain their wire order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Content {
    /// Plain text content.
    Text(String),
    /// An ordered list of typed content parts.
    Parts(Vec<ContentPart>),
}

impl Content {
    /// Returns the concatenated text of this content, if any.
    pub fn as_text(&self) -> Option<std::borrow::Cow<'_, str>> {
        match self {
            Content::Text(text) => Some(text.as_str().into()),
            Content::Parts(parts) => parts
                .iter()
                .filter_map(|part| match part {
                    ContentPart::Text { text } => Some(text.as_str()),
                    ContentPart::ToolResult { content, .. } => Some(content.as_str()),
                    ContentPart::ImageUrl { .. }
                    | ContentPart::Reasoning { .. }
                    | ContentPart::OpaqueReasoning { .. }
                    | ContentPart::ToolCall(_) => None,
                })
                .map(std::borrow::Cow::Borrowed)
                .reduce(|mut text, next| {
                    text.to_mut().push_str(&next);
                    text
                }),
        }
    }

    /// Returns the concatenated text of this content, or an empty string.
    pub fn text(&self) -> std::borrow::Cow<'_, str> {
        self.as_text().unwrap_or_default()
    }

    /// Returns the ordered parts, if this content uses the block representation.
    pub fn parts(&self) -> Option<&[ContentPart]> {
        match self {
            Content::Text(_) => None,
            Content::Parts(parts) => Some(parts),
        }
    }
}

impl From<String> for Content {
    fn from(value: String) -> Self {
        Content::Text(value)
    }
}

impl From<&str> for Content {
    fn from(value: &str) -> Self {
        Content::Text(value.to_string())
    }
}

/// A single typed block in an ordered message body.
///
/// Providers translate the variants they support and preserve their order.
/// Opaque reasoning data must be returned unchanged and must not be inspected.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
#[serde(rename_all = "lowercase")]
pub enum ContentPart {
    /// A text part.
    Text {
        /// The text.
        text: String,
    },
    /// An image part, referenced by URL.
    ImageUrl {
        /// The image URL (or a base64 `data:` URI).
        url: String,
    },
    /// Model reasoning that may need to be replayed in a later request.
    Reasoning {
        /// Provider-visible reasoning text, which may be empty when omitted.
        text: String,
        /// An opaque integrity signature supplied by the provider.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        signature: Option<String>,
    },
    /// Encrypted or safety-redacted reasoning that must be replayed unchanged.
    #[serde(rename = "opaque_reasoning")]
    OpaqueReasoning {
        /// Opaque provider data.
        data: String,
    },
    /// A tool invocation requested by the assistant.
    #[serde(rename = "tool_call")]
    ToolCall(ToolCall),
    /// The result of a tool invocation.
    #[serde(rename = "tool_result")]
    ToolResult {
        /// The id of the tool invocation this result answers.
        tool_call_id: String,
        /// The result content.
        content: String,
        /// Whether the tool execution failed.
        #[serde(default, skip_serializing_if = "is_false")]
        is_error: bool,
    },
}

/// A tool invocation requested by the model.
///
/// `arguments` is the JSON-encoded argument object, matching what OpenAI sends
/// and what Anthropic's structured `input` serializes to.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    /// The id of the tool call, referenced by the matching tool message.
    pub id: String,
    /// The name of the tool to call.
    pub name: String,
    /// The arguments, as a JSON-encoded string.
    pub arguments: String,
}

/// A single message in a chat conversation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    /// The role of the message author.
    pub role: Role,
    /// The message content.
    pub content: Content,
    /// An optional participant name.
    pub name: Option<String>,
    /// The tool calls requested by the model (assistant messages).
    pub tool_calls: Vec<ToolCall>,
    /// The id of the tool call this message responds to (tool messages).
    pub tool_call_id: Option<String>,

    /// The reasoning (thinking) content produced by the model.
    ///
    /// Assistant messages only, and only when the request enabled reasoning.
    /// Providers that require it (Anthropic) round-trip this back with the
    /// message; OpenAI-compatible providers require it to be echoed alongside
    /// tool calls.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<String>,

    /// The provider's opaque signature for [`Message::reasoning`], if any.
    ///
    /// Anthropic signs thinking blocks and rejects a turn that replays them
    /// without the matching signature; OpenAI-compatible providers leave this
    /// unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_signature: Option<String>,

    /// The persistence id of this message, once it has been stored.
    ///
    /// `None` for messages that have not been persisted yet. Set by
    /// `from_message` and used to target `set_context` / compaction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,

    /// The run that produced this message (`RunId`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,

    /// Whether this message is fed to the model as context.
    ///
    /// `true` (the default). Compaction sets it to `false` for messages
    /// replaced by a summary.
    #[serde(default = "default_true")]
    pub is_context: bool,

    /// The creation timestamp (unix seconds), assigned when persisted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<i64>,
}

impl Message {
    /// Constructs a message from a role and content.
    pub fn new(role: Role, content: impl Into<Content>) -> Self {
        let mut message = Self {
            role,
            content: content.into(),
            name: None,
            tool_calls: Vec::new(),
            tool_call_id: None,
            reasoning: None,
            reasoning_signature: None,
            id: None,
            run_id: None,
            is_context: true,
            created_at: None,
        };
        message.sync_legacy_fields();
        message
    }

    /// Constructs a message from an ordered list of content blocks.
    ///
    /// Legacy reasoning and tool fields are populated as compatibility views;
    /// providers that support ordered blocks use [`Self::content`] as the
    /// authoritative representation.
    pub fn parts(role: Role, parts: impl IntoIterator<Item = ContentPart>) -> Self {
        Self::new(role, Content::Parts(parts.into_iter().collect()))
    }

    /// Constructs a system message.
    pub fn system(content: impl Into<String>) -> Self {
        Self::new(Role::System, content.into())
    }

    /// Constructs a user message.
    pub fn user(content: impl Into<Content>) -> Self {
        Self::new(Role::User, content)
    }

    /// Constructs an assistant message.
    pub fn assistant(content: impl Into<String>) -> Self {
        Self::new(Role::Assistant, content.into())
    }

    /// Constructs a successful tool-result message.
    pub fn tool(tool_call_id: impl Into<String>, content: impl Into<String>) -> Self {
        let mut message = Self::new(Role::Tool, content.into());
        message.tool_call_id = Some(tool_call_id.into());
        message
    }

    /// Constructs a failed tool-result message.
    pub fn tool_error(tool_call_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self::parts(
            Role::Tool,
            [ContentPart::ToolResult {
                tool_call_id: tool_call_id.into(),
                content: content.into(),
                is_error: true,
            }],
        )
    }

    /// Whether this message reports a failed tool execution.
    ///
    /// Failures are recorded as an errored `tool_result` block by
    /// [`Self::tool_error`], so callers read the flag instead of scanning the
    /// text for an error prefix.
    pub fn is_tool_error(&self) -> bool {
        matches!(&self.content, Content::Parts(parts) if parts.iter().any(|part| matches!(
            part,
            ContentPart::ToolResult { is_error: true, .. }
        )))
    }

    /// Sets the participant name.
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// Sets the tool calls produced by the model.
    pub fn tool_calls(mut self, tool_calls: impl IntoIterator<Item = ToolCall>) -> Self {
        let tool_calls: Vec<_> = tool_calls.into_iter().collect();
        if let Content::Parts(parts) = &mut self.content {
            let mut replacements = tool_calls.iter().cloned();
            let mut last_position = None;
            let mut index = 0;
            while index < parts.len() {
                if matches!(parts[index], ContentPart::ToolCall(_)) {
                    if let Some(call) = replacements.next() {
                        parts[index] = ContentPart::ToolCall(call);
                        last_position = Some(index);
                        index += 1;
                    } else {
                        parts.remove(index);
                    }
                } else {
                    index += 1;
                }
            }
            let insert_at = last_position.map_or(parts.len(), |position| position + 1);
            parts.splice(
                insert_at..insert_at,
                replacements.map(ContentPart::ToolCall),
            );
        }
        self.tool_calls = tool_calls;
        self
    }

    /// Sets the id of the tool call this message responds to.
    /// For ordered content, updates only the first tool result, if present.
    pub fn tool_call_id(mut self, tool_call_id: impl Into<String>) -> Self {
        let tool_call_id = tool_call_id.into();
        if let Content::Parts(parts) = &mut self.content
            && let Some(ContentPart::ToolResult {
                tool_call_id: block_id,
                ..
            }) = parts
                .iter_mut()
                .find(|part| matches!(part, ContentPart::ToolResult { .. }))
        {
            *block_id = tool_call_id.clone();
        }
        self.tool_call_id = Some(tool_call_id);
        self
    }

    /// Sets the reasoning (thinking) content of an assistant message.
    pub fn reasoning(mut self, reasoning: impl Into<String>) -> Self {
        let reasoning = reasoning.into();
        if let Content::Parts(parts) = &mut self.content {
            if let Some(ContentPart::Reasoning { text, signature }) = parts
                .iter_mut()
                .find(|part| matches!(part, ContentPart::Reasoning { .. }))
            {
                *text = reasoning;
                *signature = None;
            } else {
                parts.insert(
                    0,
                    ContentPart::Reasoning {
                        text: reasoning,
                        signature: None,
                    },
                );
            }
            self.sync_reasoning_fields();
        } else {
            self.reasoning = Some(reasoning);
        }
        self
    }

    /// Returns the first reasoning block, or the legacy reasoning field.
    pub fn reasoning_text(&self) -> Option<&str> {
        self.content
            .parts()
            .and_then(|parts| {
                parts.iter().find_map(|part| match part {
                    ContentPart::Reasoning { text, .. } => Some(text.as_str()),
                    _ => None,
                })
            })
            .or(self.reasoning.as_deref())
    }

    /// Sets the provider's opaque signature for the last reasoning block.
    pub fn reasoning_signature(mut self, signature: impl Into<String>) -> Self {
        let signature = signature.into();
        if let Content::Parts(parts) = &mut self.content {
            if let Some(ContentPart::Reasoning {
                signature: block_signature,
                ..
            }) = parts
                .iter_mut()
                .rev()
                .find(|part| matches!(part, ContentPart::Reasoning { .. }))
            {
                *block_signature = Some(signature);
                self.sync_reasoning_fields();
            } else {
                self.reasoning_signature = Some(signature);
            }
        } else {
            self.reasoning_signature = Some(signature);
        }
        self
    }

    /// Sets the persistence id (used when re-hydrating from storage).
    pub fn with_id(mut self, id: impl Into<String>) -> Self {
        self.id = Some(id.into());
        self
    }

    /// Sets the run id (used when attributing messages to a run).
    pub fn with_run_id(mut self, run_id: impl Into<String>) -> Self {
        self.run_id = Some(run_id.into());
        self
    }

    /// Returns the concatenated text of this message, or an empty string.
    pub fn text(&self) -> std::borrow::Cow<'_, str> {
        self.content.text()
    }

    /// Rebuilds the legacy flattened fields from ordered content blocks.
    fn sync_legacy_fields(&mut self) {
        let Content::Parts(parts) = &self.content else {
            return;
        };

        self.tool_calls = parts
            .iter()
            .filter_map(|part| match part {
                ContentPart::ToolCall(call) => Some(call.clone()),
                _ => None,
            })
            .collect();
        self.tool_call_id = parts.iter().find_map(|part| match part {
            ContentPart::ToolResult { tool_call_id, .. } => Some(tool_call_id.clone()),
            _ => None,
        });
        self.sync_reasoning_fields();
    }

    /// Only a single reasoning block can be represented by the legacy fields.
    fn sync_reasoning_fields(&mut self) {
        let Content::Parts(parts) = &self.content else {
            return;
        };
        let mut blocks = parts.iter().filter_map(|part| match part {
            ContentPart::Reasoning { text, signature } => Some((text, signature)),
            _ => None,
        });
        if let (Some((text, signature)), None) = (blocks.next(), blocks.next()) {
            self.reasoning = Some(text.clone());
            self.reasoning_signature = signature.clone();
        } else {
            self.reasoning = None;
            self.reasoning_signature = None;
        }
    }
}

fn default_true() -> bool {
    true
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unrelated_builders_preserve_explicit_tool_result_id() {
        let message = Message::parts(Role::Tool, [ContentPart::Text { text: "ok".into() }])
            .tool_call_id("explicit")
            .tool_calls([]);
        assert_eq!(message.tool_call_id.as_deref(), Some("explicit"));
        let message = message.reasoning("thought").reasoning_signature("sig");
        assert_eq!(message.tool_call_id.as_deref(), Some("explicit"));
        assert_eq!(message.reasoning.as_deref(), Some("thought"));
        assert_eq!(message.reasoning_signature.as_deref(), Some("sig"));
    }

    #[test]
    fn first_tool_result_supplies_the_legacy_id() {
        let result = |id: &str| ContentPart::ToolResult {
            tool_call_id: id.into(),
            content: "ok".into(),
            is_error: false,
        };
        for mut parts in [vec![result("a")], vec![result("a"), result("b")]] {
            let message = Message::parts(Role::Tool, parts.clone());
            assert_eq!(message.tool_call_id.as_deref(), Some("a"));
            let message = message.tool_call_id("new").tool_calls([]);
            parts[0] = result("new");
            assert_eq!(message.content, Content::Parts(parts));
            assert_eq!(message.tool_call_id.as_deref(), Some("new"));
        }
    }

    #[test]
    fn replacing_and_clearing_calls_preserves_standalone_signature() {
        let call = ToolCall {
            id: "a".into(),
            name: "tool".into(),
            arguments: "{}".into(),
        };
        let message = Message::parts(Role::Assistant, [])
            .reasoning_signature("sig")
            .tool_calls([call.clone()]);
        assert_eq!(message.tool_calls, std::slice::from_ref(&call));
        assert_eq!(
            message.content,
            Content::Parts(vec![ContentPart::ToolCall(call)])
        );
        let message = message.tool_calls([]);
        assert!(message.tool_calls.is_empty());
        assert_eq!(message.content, Content::Parts(vec![]));
        assert_eq!(message.reasoning_signature.as_deref(), Some("sig"));
    }

    #[test]
    fn constructors_preserve_calls_and_join_visible_text() {
        let parts = vec![
            ContentPart::Text { text: "one".into() },
            ContentPart::ToolCall(ToolCall {
                id: "id".into(),
                name: "tool".into(),
                arguments: "{}".into(),
            }),
            ContentPart::Text {
                text: " two".into(),
            },
        ];
        let message = Message::new(Role::Assistant, Content::Parts(parts.clone()));
        assert_eq!(message, Message::parts(Role::Assistant, parts));
        assert_eq!(message.tool_calls.len(), 1);
        assert_eq!(message.text(), "one two");
    }
}
