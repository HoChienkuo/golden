use super::Message;
use crate::tool::ToolSpec;
use serde_json::Value;

/// How the model should use the provided tools.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolChoice {
    /// The model will not call any tool.
    None,
    /// The model chooses between a message and tool calls.
    Auto,
    /// The model must call one or more tools.
    Required,
    /// The model must call the named tool.
    Tool(String),
}

/// The format the model's output must conform to.
///
/// This is the provider-neutral form of OpenAI's `response_format`. Providers
/// with no equivalent (Anthropic) ignore the field.
#[derive(Debug, Clone, PartialEq)]
pub enum ResponseFormat {
    /// Plain text output (the default).
    Text,
    /// A single JSON object.
    JsonObject,
    /// A single JSON object matching the supplied JSON Schema.
    JsonSchema {
        /// The schema name shown to the model.
        name: String,
        /// The JSON Schema the output must satisfy.
        schema: Value,
        /// Whether the provider must enforce adherence strictly.
        strict: bool,
    },
}

/// How much reasoning (thinking) the model should produce before answering.
///
/// Reasoning-capable models think before they answer. Providers expose the
/// switch differently. DeepSeek takes a `thinking: {type}` object plus a
/// `reasoning_effort` level. Anthropic maps [`Reasoning::Enabled`] and
/// [`Reasoning::Effort`] to adaptive thinking, while [`Reasoning::Budget`] uses
/// legacy manual extended thinking on models that still support it. Providers
/// without a reasoning switch ignore the setting.
///
/// Leaving [`ChatRequest::reasoning`] unset sends nothing at all, so the
/// provider default applies (DeepSeek thinks by default).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Reasoning {
    /// Do not think before answering.
    #[default]
    Disabled,
    /// Think with the provider's default intensity.
    ///
    /// Anthropic maps this to adaptive thinking without overriding the model's
    /// default effort.
    Enabled,
    /// Think with a fixed effort level.
    Effort(ReasoningEffort),
    /// Think within a token budget of at most this many tokens.
    ///
    /// Anthropic uses legacy manual extended thinking for this variant, which
    /// is unavailable on Claude 4.7 and later models. Providers without a
    /// budget concept fall back to [`Reasoning::Effort`].
    Budget(u32),
}

/// Per-token reasoning effort levels, ordered from least to most effort.
///
/// DeepSeek documents the scale as `low` / `high` / `max` (with `minimal` folded
/// into `low`, and legacy `medium` / `xhigh` folded into `high`). This ladder is
/// the documented one; [`ReasoningEffort::Medium`] is sent to providers that
/// accept it and folded into `high` for DeepSeek.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ReasoningEffort {
    /// Lowest thinking effort (DeepSeek's `low`).
    Low,
    /// The level between low and high, for providers that name one.
    Medium,
    /// High thinking effort, the default when thinking is on.
    High,
    /// Maximum thinking effort.
    Max,
}

/// The requested inference speed.
///
/// Fast mode is independent of [`Reasoning`]: callers may enable both on the
/// same request. Providers that do not explicitly support a speed are expected
/// to ignore this setting rather than approximate it with reasoning controls.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum InferenceSpeed {
    /// Use the provider's fast inference mode.
    Fast,
    /// A provider-specific speed value returned by an API.
    ///
    /// This variant preserves response values that do not have a neutral
    /// representation. It is not sent in requests by built-in providers.
    Other(String),
}

impl InferenceSpeed {
    pub(crate) fn from_provider(value: String) -> Self {
        if value == "fast" {
            Self::Fast
        } else {
            Self::Other(value)
        }
    }
}

impl Reasoning {
    /// Returns the effort level this setting asks for, if it maps to one.
    ///
    /// Budgets are mapped onto a level so that providers with discrete effort
    /// settings can still honor a budget: up to 2K tokens is [`ReasoningEffort::Low`],
    /// up to 8K is [`ReasoningEffort::Medium`], and anything above that is
    /// [`ReasoningEffort::High`]. Providers with a native budget concept
    /// (Anthropic's `thinking.budget_tokens`) use the budget directly.
    pub fn effort(&self) -> Option<ReasoningEffort> {
        match self {
            Self::Disabled => None,
            Self::Enabled => Some(ReasoningEffort::High),
            Self::Effort(effort) => Some(*effort),
            Self::Budget(tokens) => Some(match tokens {
                0..=2048 => ReasoningEffort::Low,
                2049..=8192 => ReasoningEffort::Medium,
                _ => ReasoningEffort::High,
            }),
        }
    }

    /// Returns whether reasoning is switched on.
    pub fn is_enabled(&self) -> bool {
        *self != Self::Disabled
    }
}

/// A chat completion request.
#[derive(Debug, Clone, PartialEq)]
pub struct ChatRequest {
    /// The model name.
    pub model: String,
    /// The message history.
    pub messages: Vec<Message>,
    /// The tools the model may call.
    pub tools: Vec<ToolSpec>,
    /// Controls which tool the model may call.
    pub tool_choice: Option<ToolChoice>,
    /// Whether the model may call multiple tools in a single turn.
    ///
    /// `None` leaves the provider default untouched. Providers without an
    /// equivalent switch omit the setting.
    pub parallel_tool_calls: Option<bool>,
    /// Sampling temperature.
    pub temperature: Option<f32>,
    /// Nucleus sampling.
    pub top_p: Option<f32>,
    /// An upper bound on the number of tokens to generate.
    pub max_tokens: Option<u32>,
    /// Stop sequences.
    pub stop: Option<Vec<String>>,
    /// The required format of the model's output.
    pub response_format: Option<ResponseFormat>,
    /// How much the model should reason before answering.
    ///
    /// `None` leaves the provider default untouched.
    pub reasoning: Option<Reasoning>,
    /// The requested inference speed.
    ///
    /// `None` sends no speed field. Unsupported providers also omit the field.
    pub inference_speed: Option<InferenceSpeed>,
}

impl ChatRequest {
    /// Creates a new request for the given model.
    pub fn new(model: impl Into<String>) -> Self {
        Self {
            model: model.into(),
            messages: Vec::new(),
            tools: Vec::new(),
            tool_choice: None,
            parallel_tool_calls: None,
            temperature: None,
            top_p: None,
            max_tokens: None,
            stop: None,
            response_format: None,
            reasoning: None,
            inference_speed: None,
        }
    }

    /// Appends a message.
    pub fn add_message(mut self, message: Message) -> Self {
        self.messages.push(message);
        self
    }

    /// Appends multiple messages.
    pub fn messages(mut self, messages: impl IntoIterator<Item = Message>) -> Self {
        self.messages.extend(messages);
        self
    }

    /// Sets the tools the model may call.
    pub fn tools(mut self, tools: impl IntoIterator<Item = ToolSpec>) -> Self {
        self.tools = tools.into_iter().collect();
        self
    }

    /// Sets the tool choice.
    pub fn tool_choice(mut self, choice: ToolChoice) -> Self {
        self.tool_choice = Some(choice);
        self
    }

    /// Sets whether the model may call multiple tools in a single turn.
    pub fn parallel_tool_calls(mut self, value: bool) -> Self {
        self.parallel_tool_calls = Some(value);
        self
    }

    /// Sets the sampling temperature.
    pub fn temperature(mut self, value: f32) -> Self {
        self.temperature = Some(value);
        self
    }

    /// Sets the nucleus sampling probability.
    pub fn top_p(mut self, value: f32) -> Self {
        self.top_p = Some(value);
        self
    }

    /// Sets the maximum number of tokens to generate.
    pub fn max_tokens(mut self, value: u32) -> Self {
        self.max_tokens = Some(value);
        self
    }

    /// Sets the stop sequences.
    pub fn stop(mut self, sequences: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.stop = Some(sequences.into_iter().map(Into::into).collect());
        self
    }

    /// Sets the required format of the model's output.
    pub fn response_format(mut self, format: ResponseFormat) -> Self {
        self.response_format = Some(format);
        self
    }

    /// Sets how much the model should reason before answering.
    ///
    /// ```
    /// use golden_agent::{ChatRequest, Reasoning};
    ///
    /// // DeepSeek-style on/off switch, and an OpenAI-style effort level.
    /// let on = ChatRequest::new("model").reasoning(Reasoning::Enabled);
    /// let deep = ChatRequest::new("model").reasoning(Reasoning::Budget(16_000));
    ///
    /// assert!(on.reasoning.is_some_and(|r| r.is_enabled()));
    /// assert_eq!(deep.reasoning, Some(Reasoning::Budget(16_000)));
    /// ```
    pub fn reasoning(mut self, reasoning: Reasoning) -> Self {
        self.reasoning = Some(reasoning);
        self
    }

    /// Sets the inference speed independently of reasoning/thinking.
    ///
    /// Built-in providers map [`InferenceSpeed::Fast`] to OpenAI's
    /// `service_tier: "fast"` or Anthropic's `speed: "fast"`. Providers with
    /// no explicit Fast Mode support omit the setting.
    ///
    /// ```
    /// use golden_agent::{ChatRequest, InferenceSpeed, Reasoning};
    ///
    /// let request = ChatRequest::new("model")
    ///     .inference_speed(InferenceSpeed::Fast)
    ///     .reasoning(Reasoning::Enabled);
    ///
    /// assert_eq!(request.inference_speed, Some(InferenceSpeed::Fast));
    /// assert_eq!(request.reasoning, Some(Reasoning::Enabled));
    /// ```
    pub fn inference_speed(mut self, speed: InferenceSpeed) -> Self {
        self.inference_speed = Some(speed);
        self
    }
}
