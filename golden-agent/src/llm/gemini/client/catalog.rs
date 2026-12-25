//! Provider model discovery and conversion to the shared catalog.
use super::{API_VERSION, GeminiLlm};
use crate::Error;
use crate::llm::http;
use crate::llm::models::{ModelCatalog, ModelInfo};
use async_trait::async_trait;

impl GeminiLlm {
    /// Fetches all models available to the configured Gemini credentials.
    ///
    /// Gemini's models endpoint is paginated (`nextPageToken`), so this method
    /// follows the cursor until every page has been collected. Each entry's id
    /// is the bare model name (e.g. `gemini-4-carbon`).
    pub async fn list_models(&self) -> Result<Vec<ModelInfo>, Error> {
        let mut models = Vec::new();
        let mut page_token: Option<String> = None;

        loop {
            let mut url = format!(
                "{}/{API_VERSION}/models?pageSize=1000",
                self.base_url.trim_end_matches('/')
            );
            if let Some(token) = page_token.as_deref() {
                url.push_str(&format!("&pageToken={token}"));
            }

            let request = self
                .http
                .client
                .get(url)
                .header("x-goog-api-key", &self.api_key);
            let response = http::send(self.http.config.bound(request)).await?;
            let page = response.json::<ModelsPage>().await?;

            models.extend(
                page.models
                    .into_iter()
                    .filter_map(ModelObject::into_model_info),
            );

            match page.next_page_token {
                Some(token) if !token.is_empty() => page_token = Some(token),
                _ => break,
            }
        }

        Ok(models)
    }
}

#[async_trait]
impl ModelCatalog for GeminiLlm {
    async fn list_models(&self) -> Result<Vec<ModelInfo>, Error> {
        GeminiLlm::list_models(self).await
    }
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct ModelsPage {
    #[serde(default)]
    models: Vec<ModelObject>,
    #[serde(default)]
    next_page_token: Option<String>,
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct ModelObject {
    name: String,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    input_token_limit: Option<u64>,
    #[serde(default)]
    output_token_limit: Option<u64>,
    #[serde(default)]
    supported_generation_methods: Vec<String>,
}

impl ModelObject {
    /// Converts a Gemini model object, keeping only models that support
    /// `generateContent` and stripping the `models/` prefix from the id.
    fn into_model_info(self) -> Option<ModelInfo> {
        if !self
            .supported_generation_methods
            .iter()
            .any(|method| method == "generateContent")
        {
            return None;
        }
        let id = self
            .name
            .strip_prefix("models/")
            .unwrap_or(&self.name)
            .to_string();
        Some(ModelInfo {
            id,
            display_name: self.display_name,
            owned_by: Some("google".to_string()),
            created_at: None,
            context_window: self.input_token_limit,
            max_input_tokens: self.input_token_limit,
            max_output_tokens: self.output_token_limit,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_page_keeps_generate_content_models_and_strips_prefix() {
        let page: ModelsPage = serde_json::from_value(serde_json::json!({
            "models": [{
                "name": "models/gemini-4-carbon",
                "displayName": "Gemini 4 Carbon",
                "inputTokenLimit": 1_000_000,
                "outputTokenLimit": 65_536,
                "supportedGenerationMethods": ["generateContent", "countTokens"]
            }, {
                "name": "models/embedding-only",
                "supportedGenerationMethods": ["embedContent"]
            }],
            "nextPageToken": "next"
        }))
        .unwrap();

        assert_eq!(page.models.len(), 2);
        assert_eq!(
            page.models.into_iter().next().unwrap().into_model_info(),
            Some(ModelInfo {
                id: "gemini-4-carbon".to_string(),
                display_name: Some("Gemini 4 Carbon".to_string()),
                owned_by: Some("google".to_string()),
                created_at: None,
                context_window: Some(1_000_000),
                max_input_tokens: Some(1_000_000),
                max_output_tokens: Some(65_536),
            })
        );
        assert_eq!(page.next_page_token.as_deref(), Some("next"));
    }
}
