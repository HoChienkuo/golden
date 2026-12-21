use super::{ContentPart, FinishReason, ToolCall, Usage};
use crate::error::Error;
use futures_core::Stream;
use std::pin::Pin;

/// An incremental event from a streaming chat completion.
///
/// Providers stream tool calls in fragments; each provider accumulates them and
/// emits a complete [`ChatEvent::ToolCall`] once the call is finished.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum ChatEvent {
    /// A chunk of the model's reasoning (thinking) output.
    ///
    /// Only emitted when the request asked for reasoning and the provider
    /// streams it; it always arrives before the corresponding [`Self::Text`].
    Reasoning(String),
    /// An opaque signature for the streamed reasoning block.
    ///
    /// Providers such as Anthropic require this value to be returned unchanged
    /// when the reasoning block is included in a later request.
    ReasoningSignature(String),
    /// A chunk of assistant text.
    Text(String),
    /// A complete ordered content block assembled from provider deltas.
    ///
    /// Incremental text and reasoning events may precede this event. Agent
    /// implementations use complete blocks to preserve provider round trips.
    ContentPart(ContentPart),
    /// A tool call the model finished streaming.
    ToolCall(ToolCall),
    /// Final token usage for this model call, when reported by the provider.
    Usage(Usage),
    /// The provider's finish reason. Continue consuming the stream for calls, usage and errors.
    Finish(FinishReason),
}

/// A stream of incremental events produced by a streaming chat completion.
pub type ChatStream<'a> = Pin<Box<dyn Stream<Item = Result<ChatEvent, Error>> + Send + 'a>>;

/// Accumulates streamed tool-call fragments into a complete tool call.
///
/// Shared by the providers' SSE parsers.
#[derive(Debug, Default)]
pub(crate) struct PartialToolCall {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) arguments: String,
}

impl PartialToolCall {
    /// Converts the accumulated fragments into a complete [`ToolCall`].
    pub(crate) fn into_tool_call(self) -> ToolCall {
        ToolCall {
            id: self.id,
            name: self.name,
            arguments: self.arguments,
        }
    }
}
