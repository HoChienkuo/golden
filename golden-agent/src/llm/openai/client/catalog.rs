//! Provider model discovery and conversion to the shared catalog.
use super::OpenAiLlm;
use crate::Error;
use crate::llm::http;
use crate::llm::models::{ModelCatalog, ModelInfo};
use async_trait::async_trait;

impl OpenAiLlm {
    /// Fetches the models exposed by this OpenAI-compatible server.
    ///
    /// DeepSeek and other compatible servers can return a display name in
    /// `name` and a context-window size in `context_window`. These fields
    /// remain optional because the OpenAI model-listing schema omits them.
    pub async fn list_models(&self) -> Result<Vec<ModelInfo>, Error> {
        let mut request = self.http.client.get(self.endpoint("/models"));
        if !self.api_key.is_empty() {
            request = request.bearer_auth(&self.api_key);
        }
        let response = http::send(self.http.config.bound(request)).await?;

        let response = response.json::<ModelsResponse>().await?;
        Ok(response.data.into_iter().map(ModelInfo::from).collect())
    }
}

#[async_trait]
impl ModelCatalog for OpenAiLlm {
    async fn list_models(&self) -> Result<Vec<ModelInfo>, Error> {
        OpenAiLlm::list_models(self).await
    }
}

#[derive(Debug, serde::Deserialize)]
struct ModelsResponse {
    #[serde(default)]
    data: Vec<ModelObject>,
}

#[derive(Debug, serde::Deserialize)]
struct ModelObject {
    id: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    owned_by: Option<String>,
    #[serde(default)]
    created: Option<u64>,
    #[serde(default)]
    context_window: Option<u64>,
}

impl From<ModelObject> for ModelInfo {
    fn from(model: ModelObject) -> Self {
        Self {
            id: model.id,
            display_name: model.name,
            owned_by: model.owned_by,
            created_at: model.created.map(|created| created.to_string()),
            context_window: model.context_window,
            max_input_tokens: None,
            max_output_tokens: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn model_list_preserves_optional_capability_metadata() {
        let response: ModelsResponse = serde_json::from_value(serde_json::json!({
            "object": "list",
            "data": [{
                "id": "gpt-test",
                "object": "model",
                "created": 1_700_000_000,
                "owned_by": "openai",
                "name": "Test Model",
                "context_window": 128_000
            }]
        }))
        .unwrap();

        let models: Vec<ModelInfo> = response.data.into_iter().map(ModelInfo::from).collect();
        assert_eq!(
            models,
            vec![ModelInfo {
                id: "gpt-test".to_string(),
                display_name: Some("Test Model".to_string()),
                owned_by: Some("openai".to_string()),
                created_at: Some("1700000000".to_string()),
                context_window: Some(128_000),
                max_input_tokens: None,
                max_output_tokens: None,
            }]
        );
    }

    #[test]
    fn official_model_list_may_omit_context_window() {
        let response: ModelsResponse = serde_json::from_value(serde_json::json!({
            "data": [{"id": "gpt-test", "owned_by": "openai"}]
        }))
        .unwrap();
        let model = ModelInfo::from(response.data.into_iter().next().unwrap());

        assert_eq!(model.display_name, None);
        assert_eq!(model.context_window, None);
    }
}
