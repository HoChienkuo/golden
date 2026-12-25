mod catalog;

use crate::error::Error;
use crate::llm::chat::{ChatModel, ChatRequest, ChatResponse, ChatStream};
use crate::llm::http::{self, HttpConfig, HttpTransport};
use async_trait::async_trait;

use super::response::GenerateContentResponse;
use super::stream;
use super::translate;

/// The official Gemini API base URL.
pub const BASE_URL: &str = "https://generativelanguage.googleapis.com";

/// The Gemini API version path segment.
pub const API_VERSION: &str = "v1beta";

/// The Gemini provider, speaking the native `generateContent` API.
///
/// See <https://ai.google.dev/api/generate-content>. This is Google's own
/// protocol, not the OpenAI-compatible layer: it posts to
/// `/v1beta/models/{model}:generateContent`, accepts `contents`/`parts` with
/// `model` in place of `assistant`, and carries the system prompt as a
/// top-level `systemInstruction`.
#[derive(Clone)]
pub struct GeminiLlm {
    pub(super) http: HttpTransport,
    pub(super) api_key: String,
    pub(super) base_url: String,
}

impl GeminiLlm {
    /// Constructs a client with an explicit API key.
    pub fn new(api_key: impl Into<String>) -> Self {
        Self {
            http: HttpTransport::default(),
            api_key: api_key.into(),
            base_url: BASE_URL.to_string(),
        }
    }

    /// Constructs a client from the `GEMINI_API_KEY` environment variable.
    pub fn from_env() -> Self {
        let key = std::env::var("GEMINI_API_KEY").expect("GEMINI_API_KEY must be set");
        Self::new(key)
    }

    /// Uses the supplied client for chat, SSE streams and model listings.
    /// Cloning the client lets multiple providers share its connection pool.
    ///
    /// In either builder order, the client controls connection settings and may
    /// limit streams. [`HttpConfig::timeout`] applies only to non-streaming requests.
    ///
    /// ```
    /// use golden_agent::{GeminiLlm, reqwest};
    /// use std::time::Duration;
    ///
    /// let client = reqwest::Client::builder()
    ///     .connect_timeout(Duration::from_secs(10))
    ///     .build()?;
    /// let llm = GeminiLlm::new("api-key").with_http_client(client);
    /// # Ok::<(), reqwest::Error>(())
    /// ```
    pub fn with_http_client(mut self, client: reqwest::Client) -> Self {
        self.http.set_client(client);
        self
    }

    /// Updates HTTP settings while preserving any client supplied via
    /// [`with_http_client`](Self::with_http_client).
    /// [`HttpConfig::connect_timeout`] only configures the built-in client.
    pub fn with_http_config(mut self, config: HttpConfig) -> Self {
        self.http.set_config(config);
        self
    }

    /// Returns the current base URL.
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    fn endpoint(&self, model: &str, method: &str) -> String {
        format!(
            "{}/{API_VERSION}/models/{}:{}",
            self.base_url.trim_end_matches('/'),
            model,
            method
        )
    }

    fn request_builder(&self, path: &str, body: &impl serde::Serialize) -> reqwest::RequestBuilder {
        self.http
            .client
            .post(path)
            .header("x-goog-api-key", &self.api_key)
            .json(body)
    }
}

#[async_trait]
impl ChatModel for GeminiLlm {
    async fn chat(&self, request: &ChatRequest) -> Result<ChatResponse, Error> {
        let body = translate::build_request(request);
        let http_request =
            self.request_builder(&self.endpoint(&request.model, "generateContent"), &body);
        let response = http::send(self.http.config.bound(http_request)).await?;
        let response = response.json::<GenerateContentResponse>().await?;
        Ok(translate::into_chat_response(response))
    }

    fn chat_stream(&self, request: &ChatRequest) -> ChatStream<'_> {
        let body = translate::build_request(request);
        let mut path = self.endpoint(&request.model, "streamGenerateContent");
        path.push_str("?alt=sse");
        let builder = self.request_builder(&path, &body);
        stream::stream(Ok(builder))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::StreamExt;

    #[tokio::test]
    async fn injected_https_only_policy_applies_to_all_endpoints() {
        let client = reqwest::Client::builder()
            .https_only(true)
            .no_proxy()
            .build()
            .unwrap();
        let mut llm = GeminiLlm::new("test")
            .with_http_client(client)
            .with_http_config(HttpConfig::new());
        llm.base_url = "http://127.0.0.1:1".into();
        let request =
            ChatRequest::new("gemini-4-carbon").add_message(crate::Message::user("hello"));
        assert!(matches!(llm.list_models().await, Err(Error::Request(e)) if e.is_builder()));
        assert!(matches!(llm.chat(&request).await, Err(Error::Request(e)) if e.is_builder()));
        assert!(
            matches!(llm.chat_stream(&request).next().await, Some(Err(Error::Request(e))) if e.is_builder())
        );
    }

    #[test]
    fn endpoints_use_the_native_generate_content_methods() {
        let llm = GeminiLlm::new("key");
        assert_eq!(
            llm.endpoint("gemini-4-carbon", "generateContent"),
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-4-carbon:generateContent"
        );
        assert_eq!(
            llm.endpoint("gemini-4-carbon", "streamGenerateContent"),
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-4-carbon:streamGenerateContent"
        );
    }
}
