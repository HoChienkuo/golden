//! Provider-neutral chat interfaces and data types.
mod message;
mod request;
mod response;
mod stream;

use crate::error::Error;
use async_trait::async_trait;

pub use message::{Content, ContentPart, Message, Role, ToolCall};
pub use request::{
    ChatRequest, InferenceSpeed, Reasoning, ReasoningEffort, ResponseFormat, ToolChoice,
};
pub use response::{ChatResponse, FinishReason, Usage};
pub(crate) use stream::PartialToolCall;
pub use stream::{ChatEvent, ChatStream};

/// A unified abstraction over chat-capable language models.
///
/// The request and response types are provider-neutral; each provider translates
/// them into (and out of) its own wire format internally.
#[async_trait]
pub trait ChatModel: Send + Sync {
    /// Performs a single, non-streaming chat completion.
    async fn chat(&self, request: &ChatRequest) -> Result<ChatResponse, Error>;

    /// Performs a streaming chat completion, yielding incremental events.
    fn chat_stream(&self, request: &ChatRequest) -> ChatStream<'_>;
}
