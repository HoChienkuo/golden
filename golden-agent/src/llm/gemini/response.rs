use serde::Deserialize;
use serde_json::Value;

/// A `generateContent` response body.
///
/// See <https://ai.google.dev/api/generate-content>.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GenerateContentResponse {
    /// Candidate responses generated for the prompt.
    #[serde(default)]
    pub candidates: Vec<Candidate>,
    /// Billing and token-usage metadata.
    #[serde(default)]
    pub usage_metadata: Option<UsageMetadata>,
    /// The model that produced the response, when reported.
    #[serde(default)]
    pub model_version: Option<String>,
    /// A request identifier, when reported.
    #[serde(default)]
    pub response_id: Option<String>,
}

/// One candidate response.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Candidate {
    /// The candidate's content, when present.
    #[serde(default)]
    pub content: Option<Content>,
    /// Why generation stopped.
    #[serde(default)]
    pub finish_reason: Option<String>,
}

/// The content of a candidate.
#[derive(Debug, Clone, Deserialize)]
pub struct Content {
    /// The ordered parts making up the candidate.
    #[serde(default)]
    pub parts: Vec<Part>,
}

/// One part of a candidate's content.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Part {
    /// Plain text, present on text and thought parts.
    #[serde(default)]
    pub text: Option<String>,
    /// Whether this part is model reasoning rather than visible output.
    #[serde(default)]
    pub thought: Option<bool>,
    /// The opaque integrity signature attached to a thought or function call.
    #[serde(default)]
    pub thought_signature: Option<String>,
    /// A tool invocation requested by the model.
    #[serde(default)]
    pub function_call: Option<FunctionCall>,
}

/// A function call produced by the model.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FunctionCall {
    /// The name of the function.
    pub name: String,
    /// The function arguments.
    #[serde(default)]
    pub args: Value,
    /// An identifier for the call, when reported.
    #[serde(default)]
    pub id: Option<String>,
}

/// Token-usage metadata.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageMetadata {
    /// The number of tokens in the prompt.
    #[serde(default)]
    pub prompt_token_count: Option<u32>,
    /// The number of tokens in the candidate responses.
    #[serde(default)]
    pub candidates_token_count: Option<u32>,
    /// The total number of tokens.
    #[serde(default)]
    pub total_token_count: Option<u32>,
    /// Tokens spent on model reasoning.
    #[serde(default)]
    pub thoughts_token_count: Option<u32>,
}
