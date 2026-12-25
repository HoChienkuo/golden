//! Shared request translation for the platform providers.
//!
//! [`AliYunBailianLlm`](super::AliYunBailianLlm) and
//! [`QianWenAiLlm`](super::QianWenAiLlm) are independent multi-model platforms
//! that both speak the same OpenAI-compatible dialect where thinking is a
//! top-level `enable_thinking` boolean. The platforms each manage their own
//! model catalog (via `list_models`), so no shared model enum lives here.

use crate::llm::chat::ChatRequest;
use crate::llm::openai::{ChatRequest as OpenAiRequest, OpenAiLlm};
use serde::Serialize;

/// Wraps a neutral request with the platform's `enable_thinking` field.
///
/// The platforms use a top-level boolean (`enable_thinking`) rather than
/// DeepSeek's `thinking` object or OpenAI's `reasoning_effort`, so those are
/// cleared before mapping [`ChatRequest::reasoning`] onto the boolean.
pub(super) fn wire_request(
    inner: &OpenAiLlm,
    request: &ChatRequest,
    stream: bool,
) -> PlatformRequest {
    let mut base = inner.wire_request(request, stream);
    base.thinking = None;
    base.reasoning_effort = None;

    let enable_thinking = request.reasoning.map(|reasoning| reasoning.is_enabled());
    PlatformRequest {
        base,
        enable_thinking,
    }
}

/// The request body: the OpenAI wire body plus the `enable_thinking` switch.
#[derive(Serialize)]
pub(super) struct PlatformRequest {
    #[serde(flatten)]
    pub(super) base: OpenAiRequest,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) enable_thinking: Option<bool>,
}
