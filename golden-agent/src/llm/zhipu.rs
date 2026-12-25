use crate::error::Error;
use crate::llm::chat::{ChatModel, ChatRequest, ChatResponse, ChatStream, Reasoning};
use crate::llm::http::HttpConfig;
use crate::llm::openai::{ChatRequest as OpenAiRequest, OpenAiLlm};
use async_trait::async_trait;

/// Commonly used Zhipu GLM models.
///
/// Curated from the model enum of the official chat completions API,
/// cross-checked against the official documentation as of 2026-12-25. Use
/// [`ZhipuModel::Custom`] for unlisted models.
///
/// Thinking cannot be switched off for `glm-5.4`, `glm-5.3` and the
/// `glm-5.3-flash` series (`flash` / `flashx` / `flashx-legal`): these always
/// think, and the API rejects a request that sends
/// `thinking: {"type": "disabled"}`. The variants below carry the same note.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ZhipuModel {
    /// `glm-5.4`, the flagship model. Cannot disable thinking.
    #[default]
    Glm54,
    /// `glm-5.3`. Cannot disable thinking.
    Glm53,
    /// `glm-5.3-flash`. Cannot disable thinking.
    Glm53Flash,
    /// `glm-5.3-flashx`. Cannot disable thinking.
    Glm53FlashX,
    /// `glm-5.3-flashx-legal`. Cannot disable thinking.
    Glm53FlashXLegal,
    /// `glm-5.2`
    Glm52,
    /// `glm-5.1`
    Glm51,
    /// `glm-5-turbo`
    Glm5Turbo,
    /// `glm-5`
    Glm5,
    /// `glm-5v-turbo`
    Glm5VTurbo,
    /// `glm-4.7`
    Glm47,
    /// `glm-4.7-flash`
    Glm47Flash,
    /// `glm-4.7-flashx`
    Glm47FlashX,
    /// `glm-4.6`
    Glm46,
    /// `glm-4.6v`
    Glm46V,
    /// `glm-4.6v-flash`
    Glm46VFlash,
    /// `glm-4.6v-flashx`
    Glm46VFlashX,
    /// `glm-4.5-air`
    Glm45Air,
    /// `glm-4.5-airx`
    Glm45AirX,
    /// `glm-4.5-flash`
    Glm45Flash,
    /// `glm-4.1v-thinking-flash`
    Glm41VThinkingFlash,
    /// `glm-4.1v-thinking-flashx`
    Glm41VThinkingFlashX,
    /// `glm-4v-flash`
    Glm4VFlash,
    /// `glm-4-flash-250414`
    Glm4Flash250414,
    /// `glm-4-flashx-250414`
    Glm4FlashX250414,
    /// `autoglm-phone`
    AutoGlmPhone,
    /// Any other model id, such as an unlisted model.
    Custom(String),
}

impl ZhipuModel {
    /// All built-in models, excluding custom model ids.
    pub const BUILT_IN: &'static [Self] = &[
        Self::Glm54,
        Self::Glm53,
        Self::Glm53Flash,
        Self::Glm53FlashX,
        Self::Glm53FlashXLegal,
        Self::Glm52,
        Self::Glm51,
        Self::Glm5Turbo,
        Self::Glm5,
        Self::Glm5VTurbo,
        Self::Glm47,
        Self::Glm47Flash,
        Self::Glm47FlashX,
        Self::Glm46,
        Self::Glm46V,
        Self::Glm46VFlash,
        Self::Glm46VFlashX,
        Self::Glm45Air,
        Self::Glm45AirX,
        Self::Glm45Flash,
        Self::Glm41VThinkingFlash,
        Self::Glm41VThinkingFlashX,
        Self::Glm4VFlash,
        Self::Glm4Flash250414,
        Self::Glm4FlashX250414,
        Self::AutoGlmPhone,
    ];

    /// Iterates over all built-in models.
    pub fn built_in() -> impl ExactSizeIterator<Item = &'static Self> {
        Self::BUILT_IN.iter()
    }

    /// Returns the model id sent in the request.
    pub fn as_str(&self) -> &str {
        match self {
            ZhipuModel::Glm54 => "glm-5.4",
            ZhipuModel::Glm53 => "glm-5.3",
            ZhipuModel::Glm53Flash => "glm-5.3-flash",
            ZhipuModel::Glm53FlashX => "glm-5.3-flashx",
            ZhipuModel::Glm53FlashXLegal => "glm-5.3-flashx-legal",
            ZhipuModel::Glm52 => "glm-5.2",
            ZhipuModel::Glm51 => "glm-5.1",
            ZhipuModel::Glm5Turbo => "glm-5-turbo",
            ZhipuModel::Glm5 => "glm-5",
            ZhipuModel::Glm5VTurbo => "glm-5v-turbo",
            ZhipuModel::Glm47 => "glm-4.7",
            ZhipuModel::Glm47Flash => "glm-4.7-flash",
            ZhipuModel::Glm47FlashX => "glm-4.7-flashx",
            ZhipuModel::Glm46 => "glm-4.6",
            ZhipuModel::Glm46V => "glm-4.6v",
            ZhipuModel::Glm46VFlash => "glm-4.6v-flash",
            ZhipuModel::Glm46VFlashX => "glm-4.6v-flashx",
            ZhipuModel::Glm45Air => "glm-4.5-air",
            ZhipuModel::Glm45AirX => "glm-4.5-airx",
            ZhipuModel::Glm45Flash => "glm-4.5-flash",
            ZhipuModel::Glm41VThinkingFlash => "glm-4.1v-thinking-flash",
            ZhipuModel::Glm41VThinkingFlashX => "glm-4.1v-thinking-flashx",
            ZhipuModel::Glm4VFlash => "glm-4v-flash",
            ZhipuModel::Glm4Flash250414 => "glm-4-flash-250414",
            ZhipuModel::Glm4FlashX250414 => "glm-4-flashx-250414",
            ZhipuModel::AutoGlmPhone => "autoglm-phone",
            ZhipuModel::Custom(s) => s,
        }
    }
}

/// The Zhipu (智谱 / Z.ai) provider, speaking the OpenAI-compatible Chat
/// Completions protocol at `https://open.bigmodel.cn/api/paas/v4`.
///
/// Thinking is controlled by the request's `thinking` object
/// (`{"type": "enabled" | "disabled"}`), the same dialect as DeepSeek, with
/// `reasoning_effort` selecting how hard the model thinks. Thinking is on by
/// default. `GLM-5.4`, `GLM-5.3` and the `GLM-5.3-Flash` series force thinking:
/// sending `disabled` for them is rejected by the API. These models accept
/// only `low` / `high` / `max` effort (default `max`); `reasoning_effort`
/// requires `GLM-5.2` or newer. See
/// <https://docs.bigmodel.cn/cn/guide/capabilities/thinking>.
///
/// The chain of thought comes back as `reasoning_content`, which surfaces as
/// [`ChatResponse::reasoning`](crate::ChatResponse::reasoning) for non-streaming
/// calls and [`ChatEvent::Reasoning`](crate::ChatEvent::Reasoning) chunks when
/// streaming. This crate echoes it with the assistant message, as required by
/// interleaved thinking across tool-calling turns.
///
/// Platform limits differ from OpenAI: `response_format` supports only `text`
/// and `json_object` (no JSON schema), `tool_choice` supports only `auto`, and
/// there is no model listing endpoint, so [`ModelCatalog`](crate::ModelCatalog)
/// is not implemented; use [`ZhipuModel`] for the known catalog.
#[derive(Clone)]
pub struct ZhipuLlm(OpenAiLlm);

impl ZhipuLlm {
    /// The OpenAI-compatible base URL of the Zhipu open platform.
    pub const BASE_URL: &str = "https://open.bigmodel.cn/api/paas/v4";

    /// Constructs from the `ZAI_API_KEY` environment variable, the name
    /// recommended by the official documentation.
    pub fn from_env() -> Self {
        let key = std::env::var("ZAI_API_KEY").expect("ZAI_API_KEY must be set");
        Self::new(key)
    }

    /// Constructs with an explicit API key.
    pub fn new(api_key: impl Into<String>) -> Self {
        Self(OpenAiLlm::new(Self::BASE_URL, api_key))
    }

    /// Uses the supplied client for chat and SSE streams.
    /// Cloning the client lets multiple providers share its connection pool.
    ///
    /// In either builder order, the client controls connection settings and may
    /// limit streams. [`HttpConfig::timeout`] applies only to non-streaming requests.
    ///
    /// ```
    /// use golden_agent::{ZhipuLlm, reqwest};
    /// use std::time::Duration;
    ///
    /// let client = reqwest::Client::builder()
    ///     .connect_timeout(Duration::from_secs(10))
    ///     .build()?;
    /// let llm = ZhipuLlm::new("api-key").with_http_client(client);
    /// # Ok::<(), reqwest::Error>(())
    /// ```
    pub fn with_http_client(self, client: reqwest::Client) -> Self {
        Self(self.0.with_http_client(client))
    }

    /// Updates HTTP settings while preserving any client supplied via
    /// [`with_http_client`](Self::with_http_client).
    /// [`HttpConfig::connect_timeout`] only configures the built-in client.
    pub fn with_http_config(self, config: HttpConfig) -> Self {
        Self(self.0.with_http_config(config))
    }

    /// Exposes the underlying OpenAI protocol implementation. Call this
    /// wrapper's chat methods to apply the Zhipu request adjustments.
    pub fn inner(&self) -> &OpenAiLlm {
        &self.0
    }

    /// Switches thinking mode on or off for a base request.
    ///
    /// `true` sends `thinking: {"type": "enabled"}`, `false` sends
    /// `thinking: {"type": "disabled"}`. Leaving the request untouched lets the
    /// API decide, which means thinking is on. Combine with
    /// [`Reasoning::Effort`] to control how hard the model thinks. Note that
    /// `GLM-5.4`, `GLM-5.3` and the `GLM-5.3-Flash` series reject `disabled`.
    ///
    /// ```
    /// use golden_agent::{ChatRequest, ZhipuLlm, ZhipuModel, Reasoning};
    ///
    /// let on = ZhipuLlm::thinking(ChatRequest::new(ZhipuModel::Glm54.as_str()), true);
    /// let hard = on.reasoning(Reasoning::Effort(golden_agent::ReasoningEffort::Max));
    ///
    /// assert_eq!(hard.reasoning, Some(Reasoning::Effort(golden_agent::ReasoningEffort::Max)));
    /// ```
    pub fn thinking(request: ChatRequest, enabled: bool) -> ChatRequest {
        request.reasoning(if enabled {
            Reasoning::Enabled
        } else {
            Reasoning::Disabled
        })
    }

    /// Builds the wire body, adjusting the fields where Zhipu's documented
    /// schema differs from OpenAI's.
    #[allow(deprecated)]
    fn wire(&self, request: &ChatRequest, stream: bool) -> OpenAiRequest {
        let mut wire = self.0.wire_request(request, stream);
        // Zhipu documents `max_tokens`; `max_completion_tokens` is not in its
        // schema.
        if wire.max_tokens.is_none() {
            wire.max_tokens = wire.max_completion_tokens.take();
        }
        // Zhipu's `stream_options` only accepts `chunk_include_usage`. Usage is
        // returned in the final chunk by default, so OpenAI's `include_usage`
        // switch is dropped instead of forwarded.
        wire.stream_options = None;
        wire
    }
}

#[async_trait]
impl ChatModel for ZhipuLlm {
    async fn chat(&self, request: &ChatRequest) -> Result<ChatResponse, Error> {
        self.0.chat_wire(&self.wire(request, false)).await
    }

    fn chat_stream(&self, request: &ChatRequest) -> ChatStream<'_> {
        self.0.chat_stream_wire(&self.wire(request, true))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::chat::{Message, ReasoningEffort};
    use serde_json::Value;

    fn request() -> ChatRequest {
        ChatRequest::new(ZhipuModel::Glm54.as_str()).add_message(Message::user("Hello"))
    }

    fn body(llm: &ZhipuLlm, request: &ChatRequest, stream: bool) -> Value {
        serde_json::to_value(llm.wire(request, stream)).unwrap()
    }

    #[test]
    fn model_ids_match_catalog() {
        assert_eq!(ZhipuModel::default().as_str(), "glm-5.4");
        assert_eq!(ZhipuModel::Glm53Flash.as_str(), "glm-5.3-flash");
        assert_eq!(ZhipuModel::Glm4Flash250414.as_str(), "glm-4-flash-250414");
        assert_eq!(ZhipuModel::Custom("glm-4.5".into()).as_str(), "glm-4.5");
        assert_eq!(ZhipuModel::BUILT_IN.len(), 26);
        assert_eq!(ZhipuModel::built_in().len(), 26);
    }

    #[test]
    fn reasoning_maps_to_thinking_object() {
        let llm = ZhipuLlm::new("key");

        let enabled = body(&llm, &request().reasoning(Reasoning::Enabled), false);
        assert_eq!(enabled["thinking"], serde_json::json!({"type": "enabled"}));
        assert_eq!(enabled["reasoning_effort"], "high");

        let disabled = body(&llm, &request().reasoning(Reasoning::Disabled), false);
        assert_eq!(
            disabled["thinking"],
            serde_json::json!({"type": "disabled"})
        );
        assert_eq!(disabled.get("reasoning_effort"), None);

        let unset = body(&llm, &request(), false);
        assert_eq!(unset.get("thinking"), None);
        assert_eq!(unset.get("reasoning_effort"), None);
    }

    #[test]
    fn effort_levels_fold_onto_zhipu_documented_scale() {
        // GLM-5.4 / GLM-5.3 accept only low / high / max; the shared fold
        // (medium -> high) already lands on that scale.
        let llm = ZhipuLlm::new("key");
        let cases = [
            (ReasoningEffort::Low, "low"),
            (ReasoningEffort::Medium, "high"),
            (ReasoningEffort::High, "high"),
            (ReasoningEffort::Max, "max"),
        ];
        for (effort, expected) in cases {
            let wire = body(&llm, &request().reasoning(Reasoning::Effort(effort)), false);
            assert_eq!(wire["reasoning_effort"], expected, "effort {effort:?}");
        }
    }

    #[test]
    fn max_tokens_uses_the_zhipu_field() {
        let llm = ZhipuLlm::new("key");
        let wire = body(&llm, &request().max_tokens(1024), false);
        assert_eq!(wire["max_tokens"], Value::from(1024));
        assert_eq!(wire.get("max_completion_tokens"), None);
    }

    #[test]
    fn stream_options_are_dropped() {
        let llm = ZhipuLlm::new("key");
        let wire = body(&llm, &request(), true);
        assert_eq!(wire["stream"], Value::from(true));
        assert_eq!(wire.get("stream_options"), None);
    }
}
