use crate::error::Error;
use crate::llm::chat::{ChatModel, ChatRequest, ChatResponse, ChatStream};
use crate::llm::http::HttpConfig;
use crate::llm::models::{ModelCatalog, ModelInfo};
use crate::llm::openai::OpenAiLlm;
use async_trait::async_trait;

/// Commonly used Alibaba Cloud Model Studio (百炼) models.
///
/// Model Studio is a multi-model platform hosting Qwen plus third-party models
/// (DeepSeek, Kimi, GLM, MiniMax, …). This is a curated set of the current
/// models, cross-checked against the official model catalog as of 2026-12-25;
/// dated snapshots and unlisted models are reached through [`BailianModel::Custom`].
///
/// Variants carrying `#[deprecated]` have fallen out of the current lineup and
/// should be migrated away from.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum BailianModel {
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
    /// `qwen-plus-latest`
    QwenPlusLatest,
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
    /// `mimo-v2.6-pro-ultraspeed`
    MimoV26ProUltraspeed,
    /// `stepfun/step-5`
    StepFunStep5,
    /// `antdigital/Ling-3.1-flash`
    Ling31Flash,
    /// `Xing/Xing4.1-Preview`
    Xing41Preview,
    /// `unisound/unisound-u2`
    UnisoundU2,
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

impl BailianModel {
    /// All non-deprecated built-in models, excluding custom model ids.
    pub const BUILT_IN: &'static [Self] = &[
        Self::Qwen4Max,
        Self::Qwen38Max,
        Self::Qwen37Plus,
        Self::Qwen38Flash,
        Self::Qwen36Plus,
        Self::Qwen35Plus,
        Self::QwenPlus,
        Self::QwenPlusLatest,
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
    ];

    /// Iterates over all non-deprecated built-in models.
    pub fn built_in() -> impl ExactSizeIterator<Item = &'static Self> {
        Self::BUILT_IN.iter()
    }

    /// Returns the model id sent in the request.
    #[allow(deprecated)]
    pub fn as_str(&self) -> &str {
        match self {
            BailianModel::Qwen4Max => "qwen4-max",
            BailianModel::Qwen38Max => "qwen3.8-max",
            BailianModel::Qwen37Plus => "qwen3.7-plus",
            BailianModel::Qwen38Flash => "qwen3.8-flash",
            BailianModel::Qwen36Plus => "qwen3.6-plus",
            BailianModel::Qwen35Plus => "qwen3.5-plus",
            BailianModel::QwenPlus => "qwen-plus",
            BailianModel::QwenPlusLatest => "qwen-plus-latest",
            BailianModel::QwenFlash => "qwen-flash",
            BailianModel::QwenLong => "qwen-long",
            BailianModel::Qwen3VlPlus => "qwen3-vl-plus",
            BailianModel::Qwen3CoderFlash => "qwen3-coder-flash",
            BailianModel::Qwen38OmniFlash => "qwen3.8-omni-flash",
            BailianModel::DeepSeekV4Pro => "deepseek-v4-pro",
            BailianModel::DeepSeekV41Flash => "deepseek-v4.1-flash",
            BailianModel::DeepSeekV4Flash => "deepseek-v4-flash-0731",
            BailianModel::KimiK31Pro => "kimi-k3.1-pro",
            BailianModel::KimiK3 => "kimi-k3",
            BailianModel::KimiK27Code => "kimi-k2.7-code",
            BailianModel::KimiK26 => "kimi-k2.6",
            BailianModel::Glm54 => "glm-5.4",
            BailianModel::Glm53 => "glm-5.3",
            BailianModel::Glm52 => "glm-5.2",
            BailianModel::Glm5 => "glm-5",
            BailianModel::MiniMaxM4 => "MiniMax/MiniMax-M4",
            BailianModel::MiniMaxM31Flash => "MiniMax/MiniMax-M3.1-Flash",
            BailianModel::MiniMaxM25 => "MiniMax-M2.5",
            BailianModel::MimoV26ProUltraspeed => "mimo-v2.6-pro-ultraspeed",
            BailianModel::StepFunStep5 => "stepfun/step-5",
            BailianModel::Ling31Flash => "antdigital/Ling-3.1-flash",
            BailianModel::Xing41Preview => "Xing/Xing4.1-Preview",
            BailianModel::UnisoundU2 => "unisound/unisound-u2",
            BailianModel::QwenMax => "qwen-max",
            BailianModel::QwenTurbo => "qwen-turbo",
            BailianModel::Custom(model) => model,
        }
    }
}

/// Alibaba Cloud Model Studio (百炼), speaking the OpenAI-compatible Chat
/// Completions protocol.
///
/// Model Studio is a multi-model platform: it hosts the Qwen family plus
/// third-party models (DeepSeek, Kimi, GLM, MiniMax, …). The model id is passed
/// straight through in [`ChatRequest::model`], and [`Self::list_models`] returns
/// the catalog available to the configured credentials.
///
/// The endpoint is workspace-scoped:
/// `https://{workspace}.{region}.maas.aliyuncs.com/compatible-mode/v1`. The
/// API key comes from `DASHSCOPE_API_KEY` and must belong to the same region as
/// the endpoint.
///
/// Thinking is controlled by the top-level `enable_thinking` boolean (a platform
/// extension). [`ChatRequest::reasoning`] maps onto it: `Reasoning::Disabled`
/// sends `false`, any enabled setting sends `true`, and leaving it unset sends
/// neither so the model default applies.
///
/// Model Studio only accepts `role: system` in `messages[0]`, so a
/// mid-conversation system message (as produced by the compaction middleware)
/// may be rejected.
#[derive(Clone)]
pub struct AliYunBailianLlm(OpenAiLlm);

/// A Model Studio region, selecting the endpoint used by [`AliYunBailianLlm`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BailianRegion {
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

impl BailianRegion {
    const ALL: [BailianRegion; 6] = [
        BailianRegion::Beijing,
        BailianRegion::Singapore,
        BailianRegion::Frankfurt,
        BailianRegion::Tokyo,
        BailianRegion::HongKong,
        BailianRegion::Virginia,
    ];

    /// Iterates over every supported region.
    pub fn all() -> impl ExactSizeIterator<Item = BailianRegion> {
        Self::ALL.into_iter()
    }

    /// Returns the region ID used in the access host, e.g. `cn-beijing`.
    pub fn slug(&self) -> &'static str {
        match self {
            BailianRegion::Beijing => "cn-beijing",
            BailianRegion::Singapore => "ap-southeast-1",
            BailianRegion::Frankfurt => "eu-central-1",
            BailianRegion::Tokyo => "ap-northeast-1",
            BailianRegion::HongKong => "cn-hongkong",
            BailianRegion::Virginia => "us-east-1",
        }
    }

    /// Builds the OpenAI-compatible base URL for a workspace in this region.
    ///
    /// The result has the form
    /// `https://{workspace}.{slug}.maas.aliyuncs.com/compatible-mode/v1`.
    pub fn base_url(&self, workspace: &str) -> String {
        format!(
            "https://{workspace}.{}.maas.aliyuncs.com/compatible-mode/v1",
            self.slug()
        )
    }
}

impl AliYunBailianLlm {
    /// Constructs from the `DASHSCOPE_API_KEY` environment variable and a base URL.
    pub fn from_env(base_url: impl Into<String>) -> Self {
        let key = std::env::var("DASHSCOPE_API_KEY").expect("DASHSCOPE_API_KEY must be set");
        Self::new(base_url, key)
    }

    /// Constructs with an explicit base URL and API key.
    pub fn new(base_url: impl Into<String>, api_key: impl Into<String>) -> Self {
        Self(OpenAiLlm::new(base_url, api_key))
    }

    /// Constructs for a region and workspace, using the `DASHSCOPE_API_KEY`
    /// environment variable for authentication.
    pub fn for_region(region: BailianRegion, workspace: impl AsRef<str>) -> Self {
        Self::from_env(region.base_url(workspace.as_ref()))
    }

    /// Constructs for a region and workspace with an explicit API key.
    pub fn with_key(
        region: BailianRegion,
        workspace: impl AsRef<str>,
        api_key: impl Into<String>,
    ) -> Self {
        Self::new(region.base_url(workspace.as_ref()), api_key)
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
impl ModelCatalog for AliYunBailianLlm {
    async fn list_models(&self) -> Result<Vec<ModelInfo>, Error> {
        AliYunBailianLlm::list_models(self).await
    }
}

#[async_trait]
impl ChatModel for AliYunBailianLlm {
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
    fn region_builds_workspace_endpoint() {
        assert_eq!(
            BailianRegion::Beijing.base_url("ws-123"),
            "https://ws-123.cn-beijing.maas.aliyuncs.com/compatible-mode/v1"
        );
        assert_eq!(BailianRegion::all().len(), 6);
    }

    #[test]
    fn model_ids_match_catalog() {
        assert_eq!(BailianModel::default().as_str(), "qwen4-max");
        assert_eq!(BailianModel::DeepSeekV4Pro.as_str(), "deepseek-v4-pro");
        assert_eq!(BailianModel::KimiK31Pro.as_str(), "kimi-k3.1-pro");
        assert_eq!(
            BailianModel::Custom("qwen3.7-max-2026-06-08".into()).as_str(),
            "qwen3.7-max-2026-06-08"
        );
    }

    #[test]
    fn reasoning_maps_to_enable_thinking() {
        let llm = AliYunBailianLlm::new("https://example.test/v1", "key");
        let mut request = ChatRequest::new("qwen4-max");
        request.messages.push(Message::user("Hello"));
        request.reasoning = Some(Reasoning::Enabled);

        let wire = serde_json::to_value(super::super::platform::wire_request(
            &llm.0, &request, false,
        ))
        .unwrap();
        assert_eq!(wire["enable_thinking"], Value::from(true));
        assert_eq!(wire.get("thinking"), None);
        assert_eq!(wire.get("reasoning_effort"), None);
    }
}
