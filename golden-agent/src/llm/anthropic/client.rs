mod catalog;

use super::stream::Decoder;
use crate::Error;
use crate::llm::chat::{ChatModel, ChatRequest, ChatResponse, ChatStream};
use crate::llm::http::{self, HttpConfig, HttpTransport};
use crate::llm::sse;
use async_trait::async_trait;

use super::response::MessagesResponse;
use super::translate;

/// The official Anthropic API base URL.
pub const BASE_URL: &str = "https://api.anthropic.com";

/// The `anthropic-version` header value sent to the Messages API.
pub const MESSAGES_API_VERSION: &str = "2026-10-21";

/// The `max_tokens` used when a request does not set one. Anthropic requires it.
const DEFAULT_MAX_TOKENS: u32 = 4096;

/// The Anthropic provider, speaking the Messages API.
///
/// See <https://platform.claude.com/docs/en/api/messages>.
#[derive(Clone)]
pub struct AnthropicLlm {
    http: HttpTransport,
    api_key: String,
    base_url: String,
}

impl AnthropicLlm {
    /// Constructs a client with an explicit API key.
    pub fn new(api_key: impl Into<String>) -> Self {
        Self {
            http: HttpTransport::default(),
            api_key: api_key.into(),
            base_url: BASE_URL.to_string(),
        }
    }

    /// Constructs a client from the `ANTHROPIC_API_KEY` environment variable.
    pub fn from_env() -> Self {
        let key = std::env::var("ANTHROPIC_API_KEY").expect("ANTHROPIC_API_KEY must be set");
        Self::new(key)
    }

    /// Uses the supplied client for chat, SSE streams and model listings.
    /// Cloning the client lets multiple providers share its connection pool.
    ///
    /// In either builder order, the client controls connection settings and may
    /// limit streams. [`HttpConfig::timeout`] applies only to non-streaming requests.
    ///
    /// ```
    /// use golden_agent::{AnthropicLlm, reqwest};
    /// use std::time::Duration;
    ///
    /// let client = reqwest::Client::builder()
    ///     .connect_timeout(Duration::from_secs(10))
    ///     .build()?;
    /// let llm = AnthropicLlm::new("api-key").with_http_client(client);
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

    fn messages_request(&self, body: &impl serde::Serialize) -> reqwest::RequestBuilder {
        self.http
            .client
            .post(self.endpoint())
            .header("x-api-key", &self.api_key)
            .header("anthropic-version", MESSAGES_API_VERSION)
            .json(body)
    }

    /// Returns the Messages API endpoint.
    fn endpoint(&self) -> String {
        format!("{}/v1/messages", self.base_url.trim_end_matches('/'))
    }
}

#[async_trait]
impl ChatModel for AnthropicLlm {
    async fn chat(&self, request: &ChatRequest) -> Result<ChatResponse, Error> {
        let body = translate::build_request(request, false, DEFAULT_MAX_TOKENS)?;

        let request = self.http.config.bound(self.messages_request(&body));
        let response = http::send(request).await?;
        let response = response.json::<MessagesResponse>().await?;
        Ok(translate::into_chat_response(response))
    }

    fn chat_stream(&self, request: &ChatRequest) -> ChatStream<'_> {
        let request = translate::build_request(request, true, DEFAULT_MAX_TOKENS)
            .map(|body| self.messages_request(&body));
        sse::stream(request, Decoder::default())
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
        let mut llm = AnthropicLlm::new("test")
            .with_http_client(client)
            .with_http_config(HttpConfig::new());
        llm.base_url = "http://127.0.0.1:1".into();
        let request = ChatRequest::new("test").add_message(crate::Message::user("hello"));
        assert!(matches!(llm.list_models().await, Err(Error::Request(e)) if e.is_builder()));
        assert!(matches!(llm.chat(&request).await, Err(Error::Request(e)) if e.is_builder()));
        assert!(
            matches!(llm.chat_stream(&request).next().await, Some(Err(Error::Request(e))) if e.is_builder())
        );
    }
}
