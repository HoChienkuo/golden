use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::tool::{FromToolSpec, ToolSpec};

/// Gemini's wire format for a tool, sent in the `tools` field of a
/// `generateContent` request.
///
/// Gemini groups every function under `functionDeclarations`, whereas OpenAI
/// sends one entry per tool and Anthropic sends a flat array. Each declaration
/// carries the JSON Schema of its arguments in `parametersJsonSchema` (Gemini's
/// `parameters` field wants an OpenAPI 3.03 Schema, so the full JSON Schema
/// produced by [`FromToolSpec`] goes through `parametersJsonSchema`).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Tool {
    /// The function declarations available to the model.
    pub function_declarations: Vec<FunctionDeclaration>,
}

/// One function the model may call.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FunctionDeclaration {
    /// The name the model uses to request the function.
    pub name: String,
    /// A human-readable description that helps the model choose the function.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The JSON Schema describing the function's parameters.
    ///
    /// Gemini's `parameters` field expects an OpenAPI 3.03 Schema; a full JSON
    /// Schema (as tool specs produce) is accepted through
    /// `parametersJsonSchema` instead.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parameters_json_schema: Option<Value>,
}

impl FromToolSpec for Tool {
    fn from_tool_spec(spec: &ToolSpec) -> Self {
        Self {
            function_declarations: vec![FunctionDeclaration {
                name: spec.name.to_string(),
                description: Some(spec.description.to_string()),
                parameters_json_schema: Some(spec.input_schema.clone()),
            }],
        }
    }
}

impl Tool {
    /// Wraps a single function declaration in a [`Tool`].
    pub fn declaration(declaration: FunctionDeclaration) -> Self {
        Self {
            function_declarations: vec![declaration],
        }
    }
}

/// The `toolConfig` object of a `generateContent` request.
///
/// Gemini controls tool selection through `functionCallingConfig`, whose `mode`
/// is `AUTO`, `ANY` or `NONE`. A forced single tool is expressed as
/// [`FunctionCallingMode::Any`] with `allowedFunctionNames` naming it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolConfig {
    /// How the model should choose among the provided tools.
    #[serde(rename = "functionCallingConfig", alias = "function_calling_config")]
    pub function_calling_config: FunctionCallingConfig,
}

/// The `functionCallingConfig` object that selects a tool-calling mode.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FunctionCallingConfig {
    /// The mode controlling whether and how the model calls tools.
    pub mode: FunctionCallingMode,
    /// When `mode` is [`FunctionCallingMode::Any`], the tool names the model
    /// may call. Absent means any declared tool.
    #[serde(
        rename = "allowedFunctionNames",
        alias = "allowed_function_names",
        skip_serializing_if = "Option::is_none"
    )]
    pub allowed_function_names: Option<Vec<String>>,
}

/// The `mode` values `functionCallingConfig` accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum FunctionCallingMode {
    /// The model decides whether to call a tool.
    Auto,
    /// The model must call one or more tools.
    Any,
    /// The model must not call any tool.
    None,
}

/// Translates the neutral tool choice into Gemini's `toolConfig`.
pub(super) fn to_tool_config(choice: &crate::llm::chat::ToolChoice) -> ToolConfig {
    use crate::llm::chat::ToolChoice;
    let (mode, allowed) = match choice {
        ToolChoice::None => (FunctionCallingMode::None, None),
        ToolChoice::Auto => (FunctionCallingMode::Auto, None),
        ToolChoice::Required => (FunctionCallingMode::Any, None),
        ToolChoice::Tool(name) => (FunctionCallingMode::Any, Some(vec![name.clone()])),
    };
    ToolConfig {
        function_calling_config: FunctionCallingConfig {
            mode,
            allowed_function_names: allowed,
        },
    }
}
