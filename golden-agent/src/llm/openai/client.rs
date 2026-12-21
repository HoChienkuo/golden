mod catalog;

use super::stream::Decoder;
use crate::Error;
use crate::llm::chat::{ChatModel, ChatRequest, ChatResponse, ChatStream};
use crate::llm::http::{self, HttpConfig, HttpTransport};
use crate::llm::sse;
use async_trait::async_trait;

use super::translate;

/// The OpenAI provider, and the base implementation of the OpenAI protocol.
///
/// Other OpenAI-compatible providers (DeepSeek, Ollama) reuse it to express
/// themselves.
#[derive(Clone)]
pub struct OpenAiLlm {
    http: HttpTransport,
    api_key: String,
    base_url: String,
    supports_fast_mode: bool,
}

impl OpenAiLlm {
    /// Constructs a client from a base URL and API key (no provider defaults).
    /// Constructs with an explicit API key.
    ///
    /// An empty `api_key` omits the `Authorization` header entirely, for
    /// local OpenAI-compatible servers (llama.cpp, Ollama, LM Studio) that
    /// do not require authentication.
    pub fn new(base_url: impl Into<String>, api_key: impl Into<String>) -> Self {
        Self {
            http: HttpTransport::default(),
            api_key: api_key.into(),
            base_url: base_url.into(),
            supports_fast_mode: false,
        }
    }

    /// Constructs a client pointed at the official OpenAI endpoint.
    pub fn openai_default(api_key: impl Into<String>) -> Self {
        let mut client = Self::new("https://api.openai.com/v1", api_key);
        client.supports_fast_mode = true;
        client
    }

    /// Uses the supplied client for chat, SSE streams and model listings.
    /// Cloning the client lets multiple providers share its connection pool.
    ///
    /// In either builder order, the client controls connection settings and may
    /// limit streams. [`HttpConfig::timeout`] applies only to non-streaming requests.
    ///
    /// ```
    /// use golden_agent::{OpenAiLlm, reqwest};
    /// use std::time::Duration;
    ///
    /// let client = reqwest::Client::builder()
    ///     .connect_timeout(Duration::from_secs(10))
    ///     .build()?;
    /// let llm = OpenAiLlm::openai_default("api-key").with_http_client(client);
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

    pub(crate) fn wire_request(&self, request: &ChatRequest, stream: bool) -> super::ChatRequest {
        let body = translate::to_wire_request(request, stream, self.supports_fast_mode);
        if stream {
            body.stream_options(super::request::StreamOptions::include_usage())
        } else {
            body
        }
    }

    fn endpoint(&self, path: &str) -> String {
        format!("{}{}", self.base_url.trim_end_matches('/'), path)
    }

    fn completion_request(&self, body: &impl serde::Serialize) -> reqwest::RequestBuilder {
        let mut req = self
            .http
            .client
            .post(self.endpoint("/chat/completions"))
            .json(body);
        if !self.api_key.is_empty() {
            req = req.bearer_auth(&self.api_key);
        }
        req
    }

    pub(crate) async fn chat_wire(
        &self,
        body: &(impl serde::Serialize + Sync),
    ) -> Result<ChatResponse, Error> {
        let req = self.completion_request(body);
        let response = http::send(self.http.config.bound(req)).await?;
        let response = response.json::<super::response::ChatResponse>().await?;
        Ok(translate::from_wire_response(response))
    }

    pub(crate) fn chat_stream_wire(&self, body: &impl serde::Serialize) -> ChatStream<'_> {
        sse::stream(Ok(self.completion_request(body)), Decoder::default())
    }
}

#[async_trait]
impl ChatModel for OpenAiLlm {
    async fn chat(&self, request: &ChatRequest) -> Result<ChatResponse, Error> {
        self.chat_wire(&self.wire_request(request, false)).await
    }

    fn chat_stream(&self, request: &ChatRequest) -> ChatStream<'_> {
        self.chat_stream_wire(&self.wire_request(request, true))
    }
}
