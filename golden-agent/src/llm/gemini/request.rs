use serde::Serialize;
use serde_json::Value;

use super::tool::ToolConfig;

/// A `generateContent` request body.
///
/// See <https://ai.google.dev/api/generate-content>.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GenerateContentRequest {
    /// The conversation turns. Gemini names assistant turns `model`.
    pub contents: Vec<Content>,
    /// The system instruction. Gemini has no `system` role; it is a top-level
    /// field.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system_instruction: Option<Content>,
    /// Generation parameters.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub generation_config: Option<GenerationConfig>,
    /// Declarations of tools the model may use.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<super::tool::Tool>>,
    /// How the model should use the provided tools.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_config: Option<ToolConfig>,
}

/// A single turn in the conversation.
#[derive(Debug, Clone, Serialize)]
pub struct Content {
    /// The author of the turn: `user` or `model`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<Role>,
    /// The ordered parts making up the turn.
    pub parts: Vec<Part>,
}

impl Content {
    /// Builds a turn for a role with the supplied parts.
    pub fn new(role: Role, parts: Vec<Part>) -> Self {
        Self {
            role: Some(role),
            parts,
        }
    }
}

/// The role of a conversation turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// A user turn.
    User,
    /// An assistant turn. Gemini calls this `model`.
    Model,
}

/// One part of a turn.
#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub enum Part {
    /// Plain text.
    Text {
        /// The text.
        text: String,
    },
    /// Model reasoning, marked with `thought: true`.
    Thought {
        /// The reasoning text.
        text: String,
        /// Marks the part as thinking rather than visible output.
        thought: bool,
        /// The opaque integrity signature, when the model supplied one.
        #[serde(rename = "thoughtSignature", skip_serializing_if = "Option::is_none")]
        thought_signature: Option<String>,
    },
    /// Inline binary data, such as a base64-encoded image.
    InlineData {
        /// The inline payload.
        #[serde(rename = "inlineData")]
        inline_data: Blob,
    },
    /// A tool invocation requested by the model, or echoed back on a model turn.
    FunctionCall {
        /// The function call.
        #[serde(rename = "functionCall")]
        function_call: FunctionCall,
    },
    /// The result of a tool invocation, sent on a user turn.
    FunctionResponse {
        /// The function response.
        #[serde(rename = "functionResponse")]
        function_response: FunctionResponse,
    },
}

/// A base64-encoded inline payload.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Blob {
    /// The IANA MIME type of the payload, e.g. `image/png`.
    pub mime_type: String,
    /// The base64-encoded bytes.
    pub data: String,
}

/// A function call produced by the model.
#[derive(Debug, Clone, Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FunctionCall {
    /// The id of the function call, when the model assigned one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// The name of the function.
    pub name: String,
    /// The function arguments, as a JSON object.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<Value>,
}

/// The result of a function call, sent back to the model.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FunctionResponse {
    /// The id of the `FunctionCall` this response answers, when the model
    /// supplied one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// The name of the function this response answers. Must match the
    /// `FunctionDeclaration.name` of the call.
    pub name: String,
    /// The function result, as a JSON object.
    pub response: Value,
}

/// Generation parameters.
#[derive(Debug, Clone, Serialize, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GenerationConfig {
    /// Sampling temperature.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    /// Nucleus sampling.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub top_p: Option<f32>,
    /// An upper bound on the number of output tokens.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u32>,
    /// Stop sequences.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop_sequences: Option<Vec<String>>,
    /// The MIME type the response should use, e.g. `application/json`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response_mime_type: Option<String>,
    /// The JSON Schema the response must satisfy when `response_mime_type` is
    /// `application/json`.
    ///
    /// Gemini's `responseSchema` expects an OpenAPI Schema; a full JSON Schema
    /// is accepted through `responseJsonSchema`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response_json_schema: Option<Value>,
    /// Thinking controls.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking_config: Option<ThinkingConfig>,
}

/// The `thinkingConfig` object controlling reasoning.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ThinkingConfig {
    /// Whether visible reasoning should be included in the response.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub include_thoughts: Option<bool>,
    /// The token budget the model may spend thinking. `0` disables thinking on
    /// models that accept it; `-1` lets the model decide.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking_budget: Option<i32>,
}
