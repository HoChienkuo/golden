use super::{InferenceSpeed, Message};
use crate::error::Error;
use serde::de::DeserializeOwned;

/// A chat completion response.
#[derive(Debug, Clone, PartialEq)]
pub struct ChatResponse {
    /// The unique response id.
    pub id: String,
    /// The model that produced the response.
    pub model: String,
    /// The assistant message.
    pub message: Message,
    /// Why generation stopped.
    pub finish_reason: Option<FinishReason>,
    /// Token usage statistics.
    pub usage: Option<Usage>,
    /// The actual provider-reported inference speed or service tier.
    ///
    /// This is populated for non-streaming responses when the provider returns
    /// the information. Unknown values are preserved in [`InferenceSpeed::Other`].
    pub inference_speed: Option<InferenceSpeed>,
}

impl ChatResponse {
    /// Returns the assistant's text, or an empty string.
    pub fn text(&self) -> std::borrow::Cow<'_, str> {
        self.message.text()
    }

    /// Returns the model's reasoning content, or an empty string.
    ///
    /// Empty when reasoning was not enabled or the provider did not return it.
    pub fn reasoning(&self) -> &str {
        self.message.reasoning_text().unwrap_or("")
    }

    /// Deserializes the assistant text into `T`.
    ///
    /// An optional ```` ```json ```` fence is stripped before parsing. On
    /// failure the returned [`Error::InvalidStructuredOutput`] carries the raw
    /// response text, so the caller can log it or feed it back for a retry.
    ///
    /// ```
    /// use golden_agent::{ChatResponse, Message, Role};
    ///
    /// let response = ChatResponse {
    ///     id: "id".into(),
    ///     model: "model".into(),
    ///     message: Message::assistant(r#"{"temperature_c": 28.5}"#),
    ///     finish_reason: None,
    ///     usage: None,
    ///     inference_speed: None,
    /// };
    ///
    /// #[derive(serde::Deserialize)]
    /// struct Weather {
    ///     temperature_c: f64,
    /// }
    ///
    /// let weather: Weather = response.structured()?;
    /// assert_eq!(weather.temperature_c, 28.5);
    /// # Ok::<(), golden_agent::Error>(())
    /// ```
    pub fn structured<T: DeserializeOwned>(&self) -> Result<T, Error> {
        let text = self.text();
        serde_json::from_str(strip_json_fence(&text)).map_err(|source| {
            Error::InvalidStructuredOutput {
                source,
                raw: text.to_string(),
            }
        })
    }
}

/// Strips an optional ```` ```json ```` fence and surrounding whitespace.
fn strip_json_fence(text: &str) -> &str {
    let text = text.trim();
    let text = text
        .strip_prefix("```json")
        .or_else(|| text.strip_prefix("```"))
        .unwrap_or(text);
    text.strip_suffix("```").unwrap_or(text).trim()
}

/// Why the model stopped generating.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FinishReason {
    /// The model reached a natural stopping point.
    Stop,
    /// The token limit was reached.
    Length,
    /// The model called one or more tools.
    ToolCalls,
    /// The output was filtered.
    ContentFilter,
    /// Any other reason, as reported by the provider.
    Other(String),
}

/// Token usage statistics.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Usage {
    /// The number of tokens in the prompt.
    pub prompt_tokens: u32,
    /// The number of tokens in the generated completion.
    pub completion_tokens: u32,
    /// The total number of tokens used.
    pub total_tokens: u32,
    /// The number of completion tokens spent on reasoning.
    pub reasoning_tokens: Option<u32>,
}
