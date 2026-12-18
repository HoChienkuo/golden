use golden_kernel::tool::ToolError;
use serde::Deserialize;
use thiserror::Error;

/// The error type for golden-agent.
#[non_exhaustive]
#[derive(Debug, Error)]
pub enum Error {
    /// An HTTP transport error.
    #[error("request failed: {0}")]
    Request(#[from] reqwest::Error),

    /// The API returned an error status code.
    #[error("api error (status {status}): {message}")]
    Api {
        /// The HTTP status code.
        status: reqwest::StatusCode,
        /// The parsed error body, if any.
        body: Option<ApiErrorBody>,
        /// A human-readable error message.
        message: String,
    },

    /// The request cannot be represented by the selected provider API.
    #[error("invalid request: {message}")]
    InvalidRequest {
        /// A description of the unsupported or inconsistent request.
        message: String,
    },

    /// Generation stopped at a token or context limit.
    #[error("model output was truncated")]
    OutputTruncated,

    /// The provider filtered the response.
    #[error("model output was filtered")]
    ContentFiltered,

    /// The provider returned inconsistent completion metadata.
    #[error("invalid model response: {0}")]
    InvalidModelResponse(String),

    /// A streaming response parsing error.
    #[error("invalid sse data: {0}")]
    Stream(String),

    /// A tool call named a tool that is not available to the agent.
    #[error("unknown tool: {name}")]
    UnknownTool {
        /// The requested tool name.
        name: String,
    },

    /// Two registered tools share the same name.
    #[error("duplicate tool name: {name}")]
    DuplicateTool {
        /// The duplicated tool name.
        name: String,
    },

    /// A tool could not be executed.
    #[error("tool `{name}` failed: {message}")]
    Tool {
        /// The tool name.
        name: String,
        /// A description of the failure.
        message: String,
    },

    /// The agent reached its step limit without finishing.
    #[error("agent reached the maximum of {steps} steps")]
    MaxStepsExceeded {
        /// The configured step limit.
        steps: usize,
    },

    /// The agent was built without a required setting.
    #[error("agent is missing a required setting: `{name}`")]
    MissingSetting {
        /// The missing setting name.
        name: &'static str,
    },

    /// The response text did not deserialize into the requested type.
    #[error("failed to parse structured output: {source}")]
    InvalidStructuredOutput {
        /// The deserialization failure.
        #[source]
        source: serde_json::Error,
        /// The raw response text that failed to parse.
        raw: String,
    },

    /// A persistence backend failed (SQL, serialization, or schema violation).
    #[error("persistence error: {message}")]
    Persistence {
        /// The error message.
        message: String,
    },
}

/// Maps a contract-level [`ToolError`] onto the matching aggregate variant, so
/// existing handlers keep seeing [`Error::Tool`] and [`Error::DuplicateTool`].
impl From<ToolError> for Error {
    fn from(error: ToolError) -> Self {
        match error {
            ToolError::Duplicate { name } => Self::DuplicateTool {
                name: name.into_owned(),
            },
            ToolError::Execution { name, message }
            | ToolError::InvalidArguments { name, message } => Self::Tool {
                name: name.into_owned(),
                message,
            },
            ToolError::Other { name, source } => Self::Tool {
                name: name.into_owned(),
                message: source.to_string(),
            },
            _ => Self::Tool {
                name: String::from("tool"),
                message: error.to_string(),
            },
        }
    }
}

/// The OpenAI-style error response body.
#[derive(Debug, Clone, Deserialize)]
pub struct ApiErrorBody {
    pub error: ApiErrorDetail,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ApiErrorDetail {
    pub message: String,
    #[serde(default, rename = "type")]
    pub error_type: String,
    #[serde(default)]
    pub param: Option<String>,
    #[serde(default)]
    pub code: Option<String>,
}

impl Error {
    /// Constructs an API error from a status code and optional body.
    pub(crate) fn api(status: reqwest::StatusCode, body: Option<ApiErrorBody>) -> Self {
        let message = body
            .as_ref()
            .map(|b| b.error.message.clone())
            .unwrap_or_else(|| "unknown api error".to_string());
        Error::Api {
            status,
            body,
            message,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anthropic_error_body_preserves_provider_message() {
        let body: ApiErrorBody = serde_json::from_value(serde_json::json!({
            "type": "error",
            "error": {
                "type": "invalid_request_error",
                "message": "temperature is not supported"
            },
            "request_id": "req_123"
        }))
        .unwrap();

        assert_eq!(body.error.message, "temperature is not supported");
        assert_eq!(body.error.error_type, "invalid_request_error");
    }
}
