//! Tool advertisements, calls and results.
use super::content::ContentBlock;
use super::metadata::{MetaObject, RequestMeta};
use super::pagination::{CacheHint, CacheScope, default_cache_scope, deserialize_ttl};
use super::result::{ResultFields, ResultType};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// The method listing the tools a server offers.
pub const METHOD_LIST_TOOLS: &str = "tools/list";
/// The method invoking a tool.
pub const METHOD_CALL_TOOL: &str = "tools/call";

/// The payload of [`ListToolsResult`], including its cache hint.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListToolsFields {
    /// How many milliseconds this listing stays fresh. Absent in results from
    /// pre-2026-07-28 servers, which carry no cache hints.
    #[serde(default, deserialize_with = "deserialize_ttl")]
    pub ttl_ms: u64,
    /// Who may cache this listing.
    #[serde(default = "default_cache_scope")]
    pub cache_scope: CacheScope,
    /// The tools on this page.
    pub tools: Vec<Tool>,
    /// Present when more pages follow.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// The result of `tools/list`.
pub type ListToolsResult = ResultFields<ListToolsFields>;

impl ListToolsResult {
    /// Builds a page of `tools` under `hint`, with no further pages.
    pub fn new(tools: Vec<Tool>, hint: CacheHint) -> Self {
        Self {
            meta: None,
            result_type: ResultType::complete(),
            extra: MetaObject::new(),
            fields: ListToolsFields {
                ttl_ms: hint.ttl_ms,
                cache_scope: hint.cache_scope,
                tools,
                next_cursor: None,
            },
        }
    }
}

/// A tool a client may call, as advertised by `tools/list`.
///
/// The wire counterpart of [`ToolSpec`](crate::tool::ToolSpec). Neither
/// `return_direct` nor any other agent-loop setting appears here: those are
/// local policy, not protocol.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Tool {
    /// The name the model uses to request the tool.
    pub name: String,
    /// A human-readable display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// A description that helps the model choose the tool.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The JSON Schema of the tool's arguments. Always an object schema.
    pub input_schema: Value,
    /// The JSON Schema of `structuredContent`, when the tool produces one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<Value>,
    /// Hints about what the tool does to the world.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotations: Option<ToolAnnotations>,
    /// Application-defined metadata.
    #[serde(default, rename = "_meta", skip_serializing_if = "Option::is_none")]
    pub meta: Option<MetaObject>,
}

/// Hints describing a tool's effect on the world.
///
/// Every field is a hint, not a guarantee: a client must not base tool-use
/// decisions on annotations received from an untrusted server. The defaults
/// match [`ToolAnnotations::CONSERVATIVE`](crate::tool::ToolAnnotations::CONSERVATIVE),
/// so an unannotated tool is assumed able to change and destroy state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolAnnotations {
    /// A human-readable title for the tool.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The tool does not modify its environment. Defaults to `false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_only_hint: Option<bool>,
    /// The tool may perform destructive updates. Defaults to `true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destructive_hint: Option<bool>,
    /// Repeating a call with the same arguments has no further effect.
    /// Defaults to `false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotent_hint: Option<bool>,
    /// The tool interacts with an open world of external entities.
    /// Defaults to `true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_world_hint: Option<bool>,
}

/// The parameters of `tools/call`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CallToolParams {
    /// The request's protocol metadata. Required.
    #[serde(rename = "_meta")]
    pub meta: RequestMeta,
    /// The name of the tool to invoke.
    pub name: String,
    /// The tool's arguments. Optional: a tool may take none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arguments: Option<Map<String, Value>>,
    /// Answers and state carried back when retrying after `input_required`.
    /// Absent on a first attempt.
    #[serde(flatten)]
    pub retry: super::mrtr::InputResponseFields,
}

impl CallToolParams {
    /// Builds a call to `name` with the given arguments.
    pub fn new(name: impl Into<String>, arguments: Map<String, Value>) -> Self {
        Self {
            meta: RequestMeta::new(),
            name: name.into(),
            arguments: Some(arguments),
            retry: super::mrtr::InputResponseFields::default(),
        }
    }

    /// Builds a call to a tool that takes no arguments.
    pub fn without_arguments(name: impl Into<String>) -> Self {
        Self {
            meta: RequestMeta::new(),
            name: name.into(),
            arguments: None,
            retry: super::mrtr::InputResponseFields::default(),
        }
    }
}

/// The payload of [`CallToolResult`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CallToolFields {
    /// The unstructured result, as content blocks.
    pub content: Vec<ContentBlock>,
    /// The structured result, conforming to the tool's `outputSchema` when it
    /// declares one. May be any JSON value, including `null`.
    #[serde(
        default,
        skip_serializing_if = "is_absent",
        deserialize_with = "deserialize_present_null"
    )]
    pub structured_content: Option<Value>,
    /// Whether the tool itself failed. Errors originating in the tool belong
    /// here rather than in a JSON-RPC error, so the model can see and correct
    /// them. Absent means success.
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_error: bool,
}

/// The result of `tools/call`.
pub type CallToolResult = ResultFields<CallToolFields>;

impl CallToolResult {
    /// Builds a successful result carrying a single text block.
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            meta: None,
            result_type: ResultType::complete(),
            extra: MetaObject::new(),
            fields: CallToolFields {
                content: vec![ContentBlock::text(text)],
                structured_content: None,
                is_error: false,
            },
        }
    }

    /// Builds a failed result carrying the failure as text, for the model to read.
    pub fn error(message: impl Into<String>) -> Self {
        let mut result = Self::text(message);
        result.fields.is_error = true;
        result
    }

    /// Attaches a structured result alongside the content blocks.
    pub fn with_structured_content(mut self, value: Value) -> Self {
        self.fields.structured_content = Some(value);
        self
    }
}
fn is_false(value: &bool) -> bool {
    !*value
}

/// Whether a field holding an optional JSON value should be left off the wire.
///
/// Only `None` is omitted. `Some(Value::Null)` is a meaningful structured result
/// and must still be sent as `null`, so `Option::is_none` is not enough here.
fn is_absent(value: &Option<Value>) -> bool {
    value.is_none()
}

/// Reads an optional JSON value where an explicit `null` means present.
///
/// serde's generated `Option` handling turns `null` into `None`, which would
/// silently drop a tool's `null` structured result on the way in.
fn deserialize_present_null<'de, D>(deserializer: D) -> Result<Option<Value>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Value::deserialize(deserializer).map(Some)
}
