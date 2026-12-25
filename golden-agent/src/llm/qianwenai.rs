use crate::error::Error;
use crate::llm::chat::{ChatModel, ChatRequest, ChatResponse, ChatStream};
use crate::llm::http::HttpConfig;
use crate::llm::models::{ModelCatalog, ModelInfo};
use crate::llm::openai::OpenAiLlm;
use async_trait::async_trait;

/// Commonly used Qwen AI platform (千问AI平台) models.
///
/// The platform is multi-model, hosting Qwen plus third-party models (DeepSeek,
/// Kimi, GLM, MiniMax, …). This is a curated set of the current models,
/// cross-checked against the official model catalog as of 2026-12-25; dated
/// snapshots and unlisted models are reached through [`QianWenAiModel::Custom`].
///
/// Variants carrying `#[deprecated]` have fallen out of the current lineup and
/// should be migrated away from.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum QianWenAiModel {
    // Qwen family.
    /// `qwen4-max`
    #[default]
    Qwen4Max,
    /// `qwen3.8-max`
    Qwen38Max,
    /// `qwen3.7-plus`
    Qwen37Plus,
    /// `qwen3.8-flash`
    Qwen38Flash,
    /// `qwen3.6-plus`
    Qwen36Plus,
    /// `qwen3.5-plus`
    Qwen35Plus,
    /// `qwen-plus`
    QwenPlus,
    /// `qwen-flash`
    QwenFlash,
    /// `qwen-long`
    QwenLong,
    /// `qwen3-vl-plus`
    Qwen3VlPlus,
    /// `qwen3-coder-flash`
    Qwen3CoderFlash,
    /// `qwen3.8-omni-flash`
    Qwen38OmniFlash,
    // Third-party models hosted by the platform.
    /// `deepseek-v4-pro`
    DeepSeekV4Pro,
    /// `deepseek-v4.1-flash`
    DeepSeekV41Flash,
    /// `deepseek-v4-flash-0731`
    DeepSeekV4Flash,
    /// `kimi-k3.1-pro`
    KimiK31Pro,
    /// `kimi-k3`
    KimiK3,
    /// `kimi-k2.7-code`
    KimiK27Code,
    /// `kimi-k2.6`
    KimiK26,
    /// `glm-5.4`
    Glm54,
    /// `glm-5.3`
    Glm53,
    /// `glm-5.2`
    Glm52,
    /// `glm-5`
    Glm5,
    /// `MiniMax/MiniMax-M4`
    MiniMaxM4,
    /// `MiniMax/MiniMax-M3.1-Flash`
    MiniMaxM31Flash,
    /// `MiniMax-M2.5`
    MiniMaxM25,
    /// `xiaomi/mimo-v2.6-pro-ultraspeed`
    MimoV26ProUltraspeed,
    /// `stepfun/step-5`
    StepFunStep5,
    /// `antdigital/Ling-3.1-flash`
    Ling31Flash,
    /// `Xing/Xing4.1-Preview`
    Xing41Preview,
    /// `unisound/unisound-u2`
    UnisoundU2,
    /// `decision-model`
    DecisionModel,
    // Legacy, deprecated.
    /// `qwen-max`
    #[deprecated(note = "deprecated by Alibaba Cloud; use `Qwen4Max` instead")]
    QwenMax,
    /// `qwen-turbo`
    #[deprecated(note = "deprecated by Alibaba Cloud; use `Qwen37Plus` instead")]
    QwenTurbo,
    /// Any other model id, such as a dated snapshot or an unlisted model.
    Custom(String),
}

impl QianWenAiModel {
    /// All non-deprecated built-in models, excluding custom model ids.
    pub const BUILT_IN: &'static [Self] = &[
        Self::Qwen4Max,
        Self::Qwen38Max,
        Self::Qwen37Plus,
        Self::Qwen38Flash,
        Self::Qwen36Plus,
        Self::Qwen35Plus,
        Self::QwenPlus,
        Self::QwenFlash,
        Self::QwenLong,
        Self::Qwen3VlPlus,
        Self::Qwen3CoderFlash,
        Self::Qwen38OmniFlash,
        Self::DeepSeekV4Pro,
        Self::DeepSeekV41Flash,
        Self::DeepSeekV4Flash,
        Self::KimiK31Pro,
        Self::KimiK3,
        Self::KimiK27Code,
        Self::KimiK26,
        Self::Glm54,
        Self::Glm53,
        Self::Glm52,
        Self::Glm5,
        Self::MiniMaxM4,
        Self::MiniMaxM31Flash,
        Self::MiniMaxM25,
        Self::MimoV26ProUltraspeed,
        Self::StepFunStep5,
        Self::Ling31Flash,
        Self::Xing41Preview,
        Self::UnisoundU2,
        Self::DecisionModel,
    ];

    /// Iterates over all non-deprecated built-in models.
    pub fn built_in() -> impl ExactSizeIterator<Item = &'static Self> {
        Self::BUILT_IN.iter()
    }

    /// Returns the model id sent in the request.
    #[allow(deprecated)]
    pub fn as_str(&self) -> &str {
        match self {
            QianWenAiModel::Qwen4Max => "qwen4-max",
            QianWenAiModel::Qwen38Max => "qwen3.8-max",
            QianWenAiModel::Qwen37Plus => "qwen3.7-plus",
            QianWenAiModel::Qwen38Flash => "qwen3.8-flash",
            QianWenAiModel::Qwen36Plus => "qwen3.6-plus",
            QianWenAiModel::Qwen35Plus => "qwen3.5-plus",
            QianWenAiModel::QwenPlus => "qwen-plus",
            QianWenAiModel::QwenFlash => "qwen-flash",
            QianWenAiModel::QwenLong => "qwen-long",
            QianWenAiModel::Qwen3VlPlus => "qwen3-vl-plus",
            QianWenAiModel::Qwen3CoderFlash => "qwen3-coder-flash",
            QianWenAiModel::Qwen38OmniFlash => "qwen3.8-omni-flash",
            QianWenAiModel::DeepSeekV4Pro => "deepseek-v4-pro",
            QianWenAiModel::DeepSeekV41Flash => "deepseek-v4.1-flash",
            QianWenAiModel::DeepSeekV4Flash => "deepseek-v4-flash-0731",
            QianWenAiModel::KimiK31Pro => "kimi-k3.1-pro",
            QianWenAiModel::KimiK3 => "kimi-k3",
            QianWenAiModel::KimiK27Code => "kimi-k2.7-code",
            QianWenAiModel::KimiK26 => "kimi-k2.6",
            QianWenAiModel::Glm54 => "glm-5.4",
            QianWenAiModel::Glm53 => "glm-5.3",
            QianWenAiModel::Glm52 => "glm-5.2",
            QianWenAiModel::Glm5 => "glm-5",
            QianWenAiModel::MiniMaxM4 => "MiniMax/MiniMax-M4",
            QianWenAiModel::MiniMaxM31Flash => "MiniMax/MiniMax-M3.1-Flash",
            QianWenAiModel::MiniMaxM25 => "MiniMax-M2.5",
            QianWenAiModel::MimoV26ProUltraspeed => "xiaomi/mimo-v2.6-pro-ultraspeed",
            QianWenAiModel::StepFunStep5 => "stepfun/step-5",
            QianWenAiModel::Ling31Flash => "antdigital/Ling-3.1-flash",
            QianWenAiModel::Xing41Preview => "Xing/Xing4.1-Preview",
            QianWenAiModel::UnisoundU2 => "unisound/unisound-u2",
            QianWenAiModel::DecisionModel => "decision-model",
            QianWenAiModel::QwenMax => "qwen-max",
            QianWenAiModel::QwenTurbo => "qwen-turbo",
            QianWenAiModel::Custom(model) => model,
        }
    }
}

/// The Qwen AI platform (千问AI平台), speaking the OpenAI-compatible Chat
/// Completions protocol.
///
/// The platform is multi-model: it hosts the Qwen family plus third-party models
/// (DeepSeek, Kimi, GLM, MiniMax, …). The model id is passed straight through in
/// [`ChatRequest::model`], and [`Self::list_models`] returns the catalog available
/// to the configured credentials.
///
/// The pay-as-you-go endpoint is region-scoped:
/// `https://{region}.maas.qianwenaiapi.com/compatible-mode/v1`. The API key
/// comes from `DASHSCOPE_API_KEY` and must belong to the same region as the
/// endpoint.
///
/// A subscription Token Plan uses a separate endpoint and plan key:
/// `https://token-plan.maas.qianwenaiapi.com/compatible-mode/v1` with an
/// `sk-sp-` key. Use [`QianWenAiLlm::token_plan`] for that; the key and base URL
/// sets are not interchangeable with pay-as-you-go.
///
/// Thinking is controlled by the top-level `enable_thinking` boolean (a platform
/// extension). [`ChatRequest::reasoning`] maps onto it: `Reasoning::Disabled`
/// sends `false`, any enabled setting sends `true`, and leaving it unset sends
/// neither so the model default applies.
///
/// The platform only accepts `role: system` in `messages[0]`, so a
/// mid-conversation system message (as produced by the compaction middleware)
/// may be rejected.
#[derive(Clone)]
pub struct QianWenAiLlm(OpenAiLlm);

/// A Qwen AI platform region, selecting the endpoint used by [`QianWenAiLlm`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QianWenAiRegion {
    /// 华北2（北京）, `cn-beijing`.
    Beijing,
    /// 新加坡, `ap-southeast-1`.
    Singapore,
    /// 德国（法兰克福）, `eu-central-1`.
    Frankfurt,
    /// 日本（东京）, `ap-northeast-1`.
    Tokyo,
    /// 中国香港, `cn-hongkong`.
    HongKong,
    /// 美国（弗吉尼亚）, `us-east-1`.
    Virginia,
}

impl QianWenAiRegion {
    const ALL: [QianWenAiRegion; 6] = [
        QianWenAiRegion::Beijing,
        QianWenAiRegion::Singapore,
        QianWenAiRegion::Frankfurt,
        QianWenAiRegion::Tokyo,
        QianWenAiRegion::HongKong,
        QianWenAiRegion::Virginia,
    ];

    /// Iterates over every supported region.
    pub fn all() -> impl ExactSizeIterator<Item = QianWenAiRegion> {
        Self::ALL.into_iter()
    }

    /// Returns the region ID used in the access host, e.g. `cn-beijing`.
    pub fn slug(&self) -> &'static str {
        match self {
            QianWenAiRegion::Beijing => "cn-beijing",
            QianWenAiRegion::Singapore => "ap-southeast-1",
            QianWenAiRegion::Frankfurt => "eu-central-1",
            QianWenAiRegion::Tokyo => "ap-northeast-1",
            QianWenAiRegion::HongKong => "cn-hongkong",
            QianWenAiRegion::Virginia => "us-east-1",
        }
    }

    /// Builds the pay-as-you-go OpenAI-compatible base URL for this region.
    ///
    /// The result has the form
    /// `https://{slug}.maas.qianwenaiapi.com/compatible-mode/v1`.
    pub fn base_url(&self) -> String {
        format!(
            "https://{}.maas.qianwenaiapi.com/compatible-mode/v1",
            self.slug()
        )
    }
}

impl QianWenAiLlm {
    /// Pay-as-you-go base URL suffix (append the region).
    pub const TOKEN_PLAN_BASE_URL: &str =
        "https://token-plan.maas.qianwenaiapi.com/compatible-mode/v1";

    /// Constructs from the `DASHSCOPE_API_KEY` environment variable and a base URL.
    pub fn from_env(base_url: impl Into<String>) -> Self {
        let key = std::env::var("DASHSCOPE_API_KEY").expect("DASHSCOPE_API_KEY must be set");
        Self::new(base_url, key)
    }

    /// Constructs with an explicit base URL and API key.
    pub fn new(base_url: impl Into<String>, api_key: impl Into<String>) -> Self {
        Self(OpenAiLlm::new(base_url, api_key))
    }

    /// Constructs for a region, using the `DASHSCOPE_API_KEY` environment
    /// variable for authentication.
    pub fn for_region(region: QianWenAiRegion) -> Self {
        Self::from_env(region.base_url())
    }

    /// Constructs for a region with an explicit API key.
    pub fn with_key(region: QianWenAiRegion, api_key: impl Into<String>) -> Self {
        Self::new(region.base_url(), api_key)
    }

    /// Constructs the Token Plan subscription endpoint from the
    /// `TOKEN_PLAN_API_KEY` environment variable.
    pub fn token_plan_from_env() -> Self {
        let key = std::env::var("TOKEN_PLAN_API_KEY").expect("TOKEN_PLAN_API_KEY must be set");
        Self::token_plan(key)
    }

    /// Constructs the Token Plan subscription endpoint with an explicit plan key
    /// (`sk-sp-…`).
    pub fn token_plan(api_key: impl Into<String>) -> Self {
        Self(OpenAiLlm::new(Self::TOKEN_PLAN_BASE_URL, api_key))
    }

    /// Uses the supplied client for chat, SSE streams and model listings.
    /// Cloning the client lets multiple providers share its connection pool.
    ///
    /// In either builder order, the client controls connection settings and may
    /// limit streams. [`HttpConfig::timeout`] applies only to non-streaming requests.
    pub fn with_http_client(self, client: reqwest::Client) -> Self {
        Self(self.0.with_http_client(client))
    }

    /// Updates HTTP settings while preserving any client supplied via
    /// [`with_http_client`](Self::with_http_client).
    pub fn with_http_config(self, config: HttpConfig) -> Self {
        Self(self.0.with_http_config(config))
    }

    /// Exposes the underlying OpenAI protocol implementation. Call this
    /// wrapper's chat methods to apply the `enable_thinking` mapping.
    pub fn inner(&self) -> &OpenAiLlm {
        &self.0
    }

    /// Fetches the models available to the configured credentials.
    pub async fn list_models(&self) -> Result<Vec<ModelInfo>, Error> {
        self.0.list_models().await
    }
}

#[async_trait]
impl ModelCatalog for QianWenAiLlm {
    async fn list_models(&self) -> Result<Vec<ModelInfo>, Error> {
        QianWenAiLlm::list_models(self).await
    }
}

#[async_trait]
impl ChatModel for QianWenAiLlm {
    async fn chat(&self, request: &ChatRequest) -> Result<ChatResponse, Error> {
        let wire = super::platform::wire_request(&self.0, request, false);
        self.0.chat_wire(&wire).await
    }

    fn chat_stream(&self, request: &ChatRequest) -> ChatStream<'_> {
        let wire = super::platform::wire_request(&self.0, request, true);
        self.0.chat_stream_wire(&wire)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::chat::{Message, Reasoning};
    use serde_json::Value;

    #[test]
    fn region_builds_endpoint() {
        assert_eq!(
            QianWenAiRegion::Beijing.base_url(),
            "https://cn-beijing.maas.qianwenaiapi.com/compatible-mode/v1"
        );
        assert_eq!(QianWenAiRegion::all().len(), 6);
    }

    #[test]
    fn token_plan_base_url() {
        assert_eq!(
            QianWenAiLlm::TOKEN_PLAN_BASE_URL,
            "https://token-plan.maas.qianwenaiapi.com/compatible-mode/v1"
        );
    }

    #[test]
    fn model_ids_match_catalog() {
        assert_eq!(QianWenAiModel::default().as_str(), "qwen4-max");
        assert_eq!(QianWenAiModel::DeepSeekV4Pro.as_str(), "deepseek-v4-pro");
        assert_eq!(QianWenAiModel::DecisionModel.as_str(), "decision-model");
        assert_eq!(
            QianWenAiModel::Custom("qwen3.7-max-2026-06-08".into()).as_str(),
            "qwen3.7-max-2026-06-08"
        );
    }

    #[test]
    fn reasoning_maps_to_enable_thinking() {
        let llm = QianWenAiLlm::new("https://example.test/v1", "key");
        let mut request = ChatRequest::new("qwen4-max");
        request.messages.push(Message::user("Hello"));
        request.reasoning = Some(Reasoning::Enabled);

        let wire = serde_json::to_value(super::super::platform::wire_request(
            &llm.0, &request, false,
        ))
        .unwrap();
        assert_eq!(wire["enable_thinking"], Value::from(true));
        assert_eq!(wire.get("thinking"), None);
    }
}
