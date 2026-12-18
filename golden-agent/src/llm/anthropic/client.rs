use std::collections::{BTreeMap, VecDeque};

use async_trait::async_trait;
use bytes::Bytes;
use futures_core::Stream;
use futures_util::StreamExt;
use serde_json::{Map, Value};

use crate::error::{ApiErrorBody, Error};
use crate::llm::chat::{
    ChatEvent, ChatModel, ChatRequest, ChatResponse, ChatStream, ContentPart, PartialToolCall,
};
use crate::llm::http::{HttpConfig, HttpTransport};
use crate::llm::models::{ModelCatalog, ModelInfo};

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

    /// Fetches all models available to the configured Anthropic credentials.
    ///
    /// Anthropic's endpoint is paginated, so this method follows `after_id`
    /// cursors until every page has been collected. The official response
    /// reports input and output limits separately as `max_input_tokens` and
    /// `max_tokens`.
    pub async fn list_models(&self) -> Result<Vec<ModelInfo>, Error> {
        let mut models = Vec::new();
        let mut after_id: Option<String> = None;

        loop {
            let mut request = self
                .http
                .client
                .get(self.models_endpoint())
                .header("x-api-key", &self.api_key)
                .header("anthropic-version", MESSAGES_API_VERSION)
                .query(&[("limit", "1000")]);
            if let Some(cursor) = after_id.as_deref() {
                request = request.query(&[("after_id", cursor)]);
            }

            let response = self.http.config.bound(request).send().await?;
            let status = response.status();
            if !status.is_success() {
                let body = response.json::<ApiErrorBody>().await.ok();
                return Err(Error::api(status, body));
            }

            let page = response.json::<ModelsPage>().await?;
            let next_cursor = page.last_id.clone();
            models.extend(page.data.into_iter().map(ModelInfo::from));

            if !page.has_more {
                break;
            }
            let Some(next_cursor) = next_cursor else {
                break;
            };
            if after_id.as_ref() == Some(&next_cursor) {
                break;
            }
            after_id = Some(next_cursor);
        }

        Ok(models)
    }

    /// Returns the Messages API endpoint.
    fn endpoint(&self) -> String {
        format!("{}/v1/messages", self.base_url.trim_end_matches('/'))
    }

    fn models_endpoint(&self) -> String {
        format!("{}/v1/models", self.base_url.trim_end_matches('/'))
    }
}

#[async_trait]
impl ModelCatalog for AnthropicLlm {
    async fn list_models(&self) -> Result<Vec<ModelInfo>, Error> {
        AnthropicLlm::list_models(self).await
    }
}

#[async_trait]
impl ChatModel for AnthropicLlm {
    async fn chat(&self, request: &ChatRequest) -> Result<ChatResponse, Error> {
        let body = translate::build_request(request, false, DEFAULT_MAX_TOKENS)?;

        let response = self
            .http
            .config
            .bound(
                self.http
                    .client
                    .post(self.endpoint())
                    .header("x-api-key", &self.api_key)
                    .header("anthropic-version", MESSAGES_API_VERSION)
                    .json(&body),
            )
            .send()
            .await?;

        let status = response.status();
        if !status.is_success() {
            let body = response.json::<ApiErrorBody>().await.ok();
            return Err(Error::api(status, body));
        }

        let response = response.json::<MessagesResponse>().await?;
        Ok(translate::into_chat_response(response))
    }

    fn chat_stream(&self, request: &ChatRequest) -> ChatStream<'_> {
        let body = translate::build_request(request, true, DEFAULT_MAX_TOKENS);

        let http = self.http.client.clone();
        let api_key = self.api_key.clone();
        let url = self.endpoint();

        Box::pin(async_stream::stream! {
            let body = match body {
                Ok(body) => body,
                Err(error) => {
                    yield Err(error);
                    return;
                }
            };

            let response = match http
                .post(&url)
                .header("x-api-key", &api_key)
                .header("anthropic-version", MESSAGES_API_VERSION)
                .json(&body)
                .send()
                .await
            {
                Ok(response) => response,
                Err(error) => {
                    yield Err(Error::Request(error));
                    return;
                }
            };

            let status = response.status();
            if !status.is_success() {
                let body = response.json::<ApiErrorBody>().await.ok();
                yield Err(Error::api(status, body));
                return;
            }

            let mut events = AnthropicSseStream {
                inner: response.bytes_stream(),
                buffer: Vec::new(),
                done: false,
                pending: VecDeque::new(),
                blocks: BTreeMap::new(),
                usage: Map::new(),
            };

            while let Some(item) = events.next().await {
                yield item;
            }
        })
    }
}

#[derive(Debug, serde::Deserialize)]
struct ModelsPage {
    #[serde(default)]
    data: Vec<ModelObject>,
    #[serde(default)]
    has_more: bool,
    #[serde(default)]
    last_id: Option<String>,
}

#[derive(Debug, serde::Deserialize)]
struct ModelObject {
    id: String,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    created_at: Option<String>,
    #[serde(default)]
    context_window: Option<u64>,
    #[serde(default)]
    max_input_tokens: Option<u64>,
    #[serde(default)]
    max_tokens: Option<u64>,
}

impl From<ModelObject> for ModelInfo {
    fn from(model: ModelObject) -> Self {
        Self {
            id: model.id,
            display_name: model.display_name,
            owned_by: Some("anthropic".to_string()),
            created_at: model.created_at,
            context_window: model.context_window,
            max_input_tokens: model.max_input_tokens,
            max_output_tokens: model.max_tokens,
        }
    }
}

/// A stream that turns Anthropic's SSE event stream into [`ChatEvent`]s.
///
/// Anthropic emits named server-sent events (`message_start`,
/// `content_block_start`, `content_block_delta`, `content_block_stop`,
/// `message_stop`, ...). Tool-use blocks are accumulated and surfaced as
/// complete [`ChatEvent::ToolCall`]s when the block closes.
struct AnthropicSseStream<S> {
    inner: S,
    buffer: Vec<u8>,
    done: bool,
    pending: VecDeque<ChatEvent>,
    blocks: BTreeMap<usize, PartialContentBlock>,
    usage: Map<String, Value>,
}

/// A content block being assembled from Anthropic SSE deltas.
enum PartialContentBlock {
    Text(String),
    Reasoning {
        text: String,
        signature: Option<String>,
    },
    OpaqueReasoning(String),
    ToolCall(PartialToolCall),
}

impl PartialContentBlock {
    fn into_content_part(self) -> ContentPart {
        match self {
            Self::Text(text) => ContentPart::Text { text },
            Self::Reasoning { text, signature } => ContentPart::Reasoning { text, signature },
            Self::OpaqueReasoning(data) => ContentPart::OpaqueReasoning { data },
            Self::ToolCall(call) => ContentPart::ToolCall(call.into_tool_call()),
        }
    }
}

impl<S> AnthropicSseStream<S> {
    /// Handles one SSE line, returning a fatal error if it carries one.
    fn handle_line(&mut self, line: &str) -> Option<Error> {
        let data = line.strip_prefix("data:")?.trim();
        if data.is_empty() {
            return None;
        }

        let value: Value = match serde_json::from_str(data) {
            Ok(value) => value,
            Err(error) => return Some(Error::Stream(error.to_string())),
        };

        match value.get("type").and_then(Value::as_str) {
            Some("content_block_start") => self.start_block(&value),
            Some("content_block_delta") => self.push_delta(&value),
            Some("content_block_stop") => self.stop_block(&value),
            Some("message_start") => self.update_usage(value.pointer("/message/usage")),
            Some("message_delta") => {
                self.update_usage(value.get("usage"));
                if let Some(reason) = value.pointer("/delta/stop_reason").and_then(Value::as_str) {
                    self.pending
                        .push_back(ChatEvent::Finish(translate::parse_finish_reason(reason)));
                }
            }
            Some("message_stop") => {
                self.done = true;
                if self.usage.contains_key("input_tokens") {
                    let usage = match serde_json::from_value(Value::Object(std::mem::take(
                        &mut self.usage,
                    ))) {
                        Ok(usage) => usage,
                        Err(error) => return Some(Error::Stream(error.to_string())),
                    };
                    self.pending
                        .push_back(ChatEvent::Usage(translate::from_wire_usage(usage)));
                }
            }
            Some("error") => {
                let message = value
                    .pointer("/error/message")
                    .and_then(Value::as_str)
                    .unwrap_or("anthropic stream error");
                return Some(Error::Stream(message.to_string()));
            }
            _ => {}
        }

        None
    }

    /// Updates the latest cumulative counters without discarding absent fields.
    fn update_usage(&mut self, usage: Option<&Value>) {
        if let Some(fields) = usage.and_then(Value::as_object) {
            self.usage.extend(
                fields
                    .iter()
                    .filter(|(_, value)| !value.is_null())
                    .map(|(key, value)| (key.clone(), value.clone())),
            );
        }
    }

    /// Starts accumulating an ordered response content block.
    fn start_block(&mut self, value: &Value) {
        let Some(block) = value.get("content_block") else {
            return;
        };
        let index = value.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
        let partial = match block.get("type").and_then(Value::as_str) {
            Some("text") => PartialContentBlock::Text(
                block
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
            ),
            Some("thinking") => PartialContentBlock::Reasoning {
                text: block
                    .get("thinking")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                signature: block
                    .get("signature")
                    .and_then(Value::as_str)
                    .filter(|signature| !signature.is_empty())
                    .map(str::to_string),
            },
            Some("redacted_thinking") => PartialContentBlock::OpaqueReasoning(
                block
                    .get("data")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
            ),
            Some("tool_use") => PartialContentBlock::ToolCall(PartialToolCall {
                id: block
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                name: block
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                arguments: String::new(),
            }),
            _ => return,
        };
        self.blocks.insert(index, partial);
    }

    /// Pushes a text/thinking delta or appends to the open tool-use block's
    /// arguments.
    fn push_delta(&mut self, value: &Value) {
        let index = value.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
        let delta = value.get("delta");

        match delta
            .and_then(|delta| delta.get("type"))
            .and_then(Value::as_str)
        {
            Some("text_delta") => {
                let text = delta
                    .and_then(|delta| delta.get("text"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if let Some(PartialContentBlock::Text(block)) = self.blocks.get_mut(&index) {
                    block.push_str(text);
                }
                if !text.is_empty() {
                    self.pending.push_back(ChatEvent::Text(text.to_string()));
                }
            }
            Some("thinking_delta") => {
                let thinking = delta
                    .and_then(|delta| delta.get("thinking"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if let Some(PartialContentBlock::Reasoning { text, .. }) =
                    self.blocks.get_mut(&index)
                {
                    text.push_str(thinking);
                }
                if !thinking.is_empty() {
                    self.pending
                        .push_back(ChatEvent::Reasoning(thinking.to_string()));
                }
            }
            Some("signature_delta") => {
                let signature = delta
                    .and_then(|delta| delta.get("signature"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if !signature.is_empty() {
                    if let Some(PartialContentBlock::Reasoning {
                        signature: block_signature,
                        ..
                    }) = self.blocks.get_mut(&index)
                    {
                        *block_signature = Some(signature.to_string());
                    }
                    self.pending
                        .push_back(ChatEvent::ReasoningSignature(signature.to_string()));
                }
            }
            Some("input_json_delta") => {
                let partial = delta
                    .and_then(|delta| delta.get("partial_json"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if let Some(PartialContentBlock::ToolCall(block)) = self.blocks.get_mut(&index) {
                    block.arguments.push_str(partial);
                }
            }
            _ => {}
        }
    }

    /// Completes a response block while preserving its original position.
    fn stop_block(&mut self, value: &Value) {
        let index = value.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
        if let Some(block) = self.blocks.remove(&index) {
            let part = block.into_content_part();
            self.pending.push_back(ChatEvent::ContentPart(part.clone()));
            if let ContentPart::ToolCall(call) = part {
                self.pending.push_back(ChatEvent::ToolCall(call));
            }
        }
    }
}

impl<S> Stream for AnthropicSseStream<S>
where
    S: Stream<Item = Result<Bytes, reqwest::Error>> + Unpin,
{
    type Item = Result<ChatEvent, Error>;

    fn poll_next(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        use std::task::Poll;

        let this = self.get_mut();

        loop {
            if let Some(event) = this.pending.pop_front() {
                return Poll::Ready(Some(Ok(event)));
            }

            if this.done {
                return Poll::Ready(None);
            }

            if let Some(position) = this.buffer.iter().position(|byte| *byte == b'\n') {
                let line: Vec<u8> = this.buffer.drain(..=position).collect();
                let line = match std::str::from_utf8(&line) {
                    Ok(line) => line,
                    Err(error) => {
                        this.done = true;
                        return Poll::Ready(Some(Err(Error::Stream(error.to_string()))));
                    }
                };
                if let Some(error) = this.handle_line(line.trim()) {
                    this.done = true;
                    return Poll::Ready(Some(Err(error)));
                }
                continue;
            }

            match futures_util::ready!(this.inner.poll_next_unpin(cx)) {
                Some(Ok(bytes)) => this.buffer.extend_from_slice(&bytes),
                Some(Err(error)) => {
                    this.done = true;
                    return Poll::Ready(Some(Err(Error::Request(error))));
                }
                None => {
                    this.done = true;
                    return Poll::Ready(Some(Err(Error::Stream(
                        "anthropic stream ended before message_stop".to_string(),
                    ))));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn model_page_preserves_pagination_and_metadata() {
        let page: ModelsPage = serde_json::from_value(serde_json::json!({
            "data": [{
                "type": "model",
                "id": "claude-test",
                "display_name": "Claude Test",
                "created_at": "2026-01-01T00:00:00Z",
                "max_input_tokens": 200000,
                "max_tokens": 64000
            }],
            "has_more": true,
            "first_id": "claude-test",
            "last_id": "claude-test"
        }))
        .unwrap();

        assert!(page.has_more);
        assert_eq!(page.last_id.as_deref(), Some("claude-test"));
        assert_eq!(
            ModelInfo::from(page.data.into_iter().next().unwrap()),
            ModelInfo {
                id: "claude-test".to_string(),
                display_name: Some("Claude Test".to_string()),
                owned_by: Some("anthropic".to_string()),
                created_at: Some("2026-01-01T00:00:00Z".to_string()),
                context_window: None,
                max_input_tokens: Some(200_000),
                max_output_tokens: Some(64_000),
            }
        );
    }

    #[tokio::test]
    async fn multibyte_character_split_across_chunks_is_not_mangled() {
        let inner = futures_util::stream::iter([
            Ok::<_, reqwest::Error>(Bytes::from_static(
                b"data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\
data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"\xe4\xbd",
            )),
            Ok(Bytes::from_static(
                b"\xa0\"}}\ndata: {\"type\":\"content_block_stop\",\"index\":0}\ndata: {\"type\":\"message_stop\"}\n",
            )),
        ]);
        let mut stream = AnthropicSseStream {
            inner,
            buffer: Vec::new(),
            done: false,
            pending: VecDeque::new(),
            blocks: BTreeMap::new(),
            usage: Map::new(),
        };

        let mut text = String::new();
        while let Some(event) = stream.next().await {
            if let ChatEvent::Text(delta) = event.unwrap() {
                text.push_str(&delta);
            }
        }

        assert_eq!(text, "你");
        assert!(!text.contains('\u{FFFD}'));
    }

    #[tokio::test]
    async fn final_usage_merges_cumulative_counters_and_counts_cached_input() {
        let inner = futures_util::stream::iter([Ok(Bytes::from_static(
            b"data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":3000,\"cache_read_input_tokens\":20000,\"cache_creation_input_tokens\":10000,\"output_tokens\":1}}}\n\
              data: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":60}}\n\
              data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"max_tokens\"},\"usage\":{\"output_tokens\":100}}\n\
              data: {\"type\":\"message_stop\"}\n",
        ))]);
        let mut stream = AnthropicSseStream {
            inner,
            buffer: Vec::new(),
            done: false,
            pending: VecDeque::new(),
            blocks: BTreeMap::new(),
            usage: Map::new(),
        };

        assert_eq!(
            stream.next().await.unwrap().unwrap(),
            ChatEvent::Finish(crate::FinishReason::Length)
        );
        let ChatEvent::Usage(usage) = stream.next().await.unwrap().unwrap() else {
            panic!("expected usage");
        };
        assert_eq!(usage.prompt_tokens, 33_000);
        assert_eq!(usage.completion_tokens, 100);
        assert_eq!(usage.total_tokens, 33_100);
        assert!(stream.next().await.is_none());
    }

    #[tokio::test]
    async fn premature_eof_is_reported_as_an_error() {
        let inner = futures_util::stream::empty::<Result<Bytes, reqwest::Error>>();
        let mut stream = AnthropicSseStream {
            inner,
            buffer: Vec::new(),
            done: false,
            pending: VecDeque::new(),
            blocks: BTreeMap::new(),
            usage: Map::new(),
        };

        assert!(matches!(stream.next().await, Some(Err(Error::Stream(_)))));
    }

    #[test]
    fn omitted_thinking_stream_preserves_its_complete_block() {
        let inner = futures_util::stream::empty::<Result<Bytes, reqwest::Error>>();
        let mut stream = AnthropicSseStream {
            inner,
            buffer: Vec::new(),
            done: false,
            pending: VecDeque::new(),
            blocks: BTreeMap::new(),
            usage: Map::new(),
        };

        assert!(
            stream
                .handle_line(
                    r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"","signature":""}}"#,
                )
                .is_none()
        );
        assert!(
            stream
                .handle_line(
                    r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":""}}"#,
                )
                .is_none()
        );
        assert!(
            stream
                .handle_line(
                    r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"sig_123"}}"#,
                )
                .is_none()
        );
        assert!(
            stream
                .handle_line(r#"data: {"type":"content_block_stop","index":0}"#)
                .is_none()
        );

        assert_eq!(
            stream.pending.pop_front(),
            Some(ChatEvent::ReasoningSignature("sig_123".to_string()))
        );
        assert_eq!(
            stream.pending.pop_front(),
            Some(ChatEvent::ContentPart(ContentPart::Reasoning {
                text: String::new(),
                signature: Some("sig_123".to_string()),
            }))
        );
    }
}
