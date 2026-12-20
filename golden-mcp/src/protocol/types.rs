//! The MCP payloads carried inside the JSON-RPC envelope.
//!
//! Modeled on protocol version [`PROTOCOL_VERSION`], which is stateless: there
//! is no `initialize` handshake and no session. Every request declares its
//! version and capabilities in `_meta`, so a server can answer any single
//! request without remembering earlier ones.
//!
//! This module holds the common shapes plus the tool bridge: discovery, tool
//! listing and tool calls. Notifications live in [`super::notifications`],
//! subscription streams in [`super::subscriptions`], and the multi round-trip
//! `input_required` flow in [`super::mrtr`]. Resources, prompts and completion
//! are not modeled yet; unknown fields are preserved meanwhile.
//!
//! Roots, sampling and logging were deprecated in this version and are
//! deliberately absent.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::jsonrpc::Id;

/// The protocol version this crate implements.
pub const PROTOCOL_VERSION: &str = "2026-07-28";

// serde's `rename` needs a literal, so these constants mirror the attribute
// strings below rather than being referenced from them.

/// The `_meta` key carrying the request's protocol version. Required.
pub const META_PROTOCOL_VERSION: &str = "io.modelcontextprotocol/protocolVersion";
/// The `_meta` key carrying the client's capabilities for this request. Required.
pub const META_CLIENT_CAPABILITIES: &str = "io.modelcontextprotocol/clientCapabilities";
/// The `_meta` key identifying the client software. Recommended.
pub const META_CLIENT_INFO: &str = "io.modelcontextprotocol/clientInfo";
/// The `_meta` key identifying the server software. Recommended on results.
pub const META_SERVER_INFO: &str = "io.modelcontextprotocol/serverInfo";
/// The `_meta` key identifying the subscription stream a notification arrived on.
pub const META_SUBSCRIPTION_ID: &str = "io.modelcontextprotocol/subscriptionId";

/// The `resultType` marking a finished request.
pub const RESULT_TYPE_COMPLETE: &str = "complete";
/// The `resultType` marking a request that needs more input.
pub const RESULT_TYPE_INPUT_REQUIRED: &str = "input_required";

/// The method a server must implement to advertise versions and capabilities.
pub const METHOD_DISCOVER: &str = "server/discover";
/// The method listing the tools a server offers.
pub const METHOD_LIST_TOOLS: &str = "tools/list";
/// The method invoking a tool.
pub const METHOD_CALL_TOOL: &str = "tools/call";

/// A progress token, echoing the opaque value the caller put in `_meta`.
///
/// `Hash` lets a client track which tokens belong to requests still in flight.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ProgressToken {
    /// A numeric token.
    Number(i64),
    /// A string token.
    String(String),
}

/// Extra keys attached to a message under `_meta`.
///
/// Keys prefixed `io.modelcontextprotocol/` (or any prefix whose second label
/// is `mcp`) are reserved by the protocol; applications should use their own
/// reverse-DNS prefix.
pub type MetaObject = Map<String, Value>;

/// The `_meta` of a request: version and capabilities are declared per request.
///
/// Servers must not infer capabilities from earlier requests, which is what
/// makes the protocol stateless.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RequestMeta {
    /// The protocol version used for this request. Required.
    #[serde(rename = "io.modelcontextprotocol/protocolVersion")]
    pub protocol_version: String,
    /// The client's capabilities for this request. Required; an empty object
    /// means no optional capabilities are supported.
    #[serde(rename = "io.modelcontextprotocol/clientCapabilities")]
    pub client_capabilities: ClientCapabilities,
    /// Identifies the client software, for display and logging only.
    #[serde(
        default,
        rename = "io.modelcontextprotocol/clientInfo",
        skip_serializing_if = "Option::is_none"
    )]
    pub client_info: Option<Implementation>,
    /// Requests out-of-band progress notifications for this request. Unlike the
    /// keys above, this one carries no `io.modelcontextprotocol/` prefix.
    #[serde(
        default,
        rename = "progressToken",
        skip_serializing_if = "Option::is_none"
    )]
    pub progress_token: Option<ProgressToken>,
    /// Application-defined metadata, preserved verbatim.
    #[serde(flatten)]
    pub extra: MetaObject,
}

impl RequestMeta {
    /// Builds the metadata for a request in [`PROTOCOL_VERSION`] that supports
    /// no optional capabilities.
    pub fn new() -> Self {
        Self {
            protocol_version: PROTOCOL_VERSION.to_owned(),
            client_capabilities: ClientCapabilities::default(),
            client_info: None,
            progress_token: None,
            extra: MetaObject::new(),
        }
    }

    /// Identifies the client software making the request.
    pub fn with_client_info(mut self, info: Implementation) -> Self {
        self.client_info = Some(info);
        self
    }
}

impl Default for RequestMeta {
    fn default() -> Self {
        Self::new()
    }
}

/// The `_meta` of a result.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ResultMeta {
    /// Identifies the server software, for display and logging only.
    #[serde(
        default,
        rename = "io.modelcontextprotocol/serverInfo",
        skip_serializing_if = "Option::is_none"
    )]
    pub server_info: Option<Implementation>,
    /// Application-defined metadata, preserved verbatim.
    #[serde(flatten)]
    pub extra: MetaObject,
}

/// The `_meta` of a notification.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct NotificationMeta {
    /// The id of the `subscriptions/listen` request whose stream delivered this
    /// notification. Absent outside a subscription stream.
    #[serde(
        default,
        rename = "io.modelcontextprotocol/subscriptionId",
        skip_serializing_if = "Option::is_none"
    )]
    pub subscription_id: Option<Id>,
    /// Application-defined metadata, preserved verbatim.
    #[serde(flatten)]
    pub extra: MetaObject,
}

/// The parameters every request carries.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RequestParams {
    /// The request's protocol metadata. Required.
    #[serde(rename = "_meta")]
    pub meta: RequestMeta,
}

impl RequestParams {
    /// Builds parameters declaring [`PROTOCOL_VERSION`] and no capabilities.
    pub fn new() -> Self {
        Self {
            meta: RequestMeta::new(),
        }
    }
}

impl Default for RequestParams {
    fn default() -> Self {
        Self::new()
    }
}

/// How a result should be read.
///
/// An open set: future versions may add types, and a client that does not know
/// one should treat the result as opaque rather than fail.
///
/// Every variant carries its wire name rather than relying on `untagged` unit
/// variants: results embed this through `#[serde(flatten)]`, which buffers
/// fields into serde's internal content representation, and a unit variant
/// loses its name there and comes back out as `null`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ResultType {
    /// The request completed and the result holds the final content.
    Complete(Complete),
    /// The request needs more input before it can complete.
    InputRequired(InputRequired),
    /// A result type this crate does not know.
    Other(String),
}

/// The payload of [`ResultType::Complete`], fixed to the string `complete`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Complete;

/// The payload of [`ResultType::InputRequired`], fixed to `input_required`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InputRequired;

impl Serialize for Complete {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(RESULT_TYPE_COMPLETE)
    }
}

impl<'de> Deserialize<'de> for Complete {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        expect_wire_name(deserializer, RESULT_TYPE_COMPLETE).map(|()| Self)
    }
}

impl Serialize for InputRequired {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(RESULT_TYPE_INPUT_REQUIRED)
    }
}

impl<'de> Deserialize<'de> for InputRequired {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        expect_wire_name(deserializer, RESULT_TYPE_INPUT_REQUIRED).map(|()| Self)
    }
}

/// Accepts only `expected`, so an untagged enum can try its next variant.
fn expect_wire_name<'de, D>(deserializer: D, expected: &str) -> Result<(), D::Error>
where
    D: serde::Deserializer<'de>,
{
    let name = String::deserialize(deserializer)?;
    if name == expected {
        Ok(())
    } else {
        Err(serde::de::Error::custom(format!(
            "expected result type `{expected}`, got `{name}`"
        )))
    }
}

/// Fields common to every result.
///
/// A result is an open object, so [`extra`](Self::extra) keeps fields this crate
/// does not model instead of dropping them.
///
/// Embed this with `#[serde(flatten)]` and keep every other field of the
/// enclosing result *inside* this type. Two flattened levels do not work: the
/// inner catch-all also receives the outer struct's named fields, so a sibling
/// like `ttlMs` would be swallowed into `extra` and written back twice.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResultFields<F = NoFields> {
    /// The result's metadata.
    #[serde(default, rename = "_meta", skip_serializing_if = "Option::is_none")]
    pub meta: Option<ResultMeta>,
    /// How to read this result. Servers of this version always send it; a
    /// result from an older server omits it and must be read as `complete`.
    #[serde(default = "ResultType::complete")]
    pub result_type: ResultType,
    /// The result's own fields, flattened beside the common ones.
    #[serde(flatten)]
    pub fields: F,
    /// Fields this crate does not model, preserved verbatim.
    #[serde(flatten)]
    pub extra: MetaObject,
}

/// The payload of a result with no fields beyond the common ones.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoFields;

/// A result reporting success with no data of its own.
pub type EmptyResult = ResultFields<NoFields>;

/// A result carrying a cache hint, with no payload of its own.
pub type CacheableResult = ResultFields<CacheHint>;

impl ResultType {
    /// The `complete` result type.
    pub fn complete() -> Self {
        Self::Complete(Complete)
    }

    /// The `input_required` result type.
    pub fn input_required() -> Self {
        Self::InputRequired(InputRequired)
    }
}

impl Default for ResultFields {
    fn default() -> Self {
        Self {
            meta: None,
            result_type: ResultType::complete(),
            fields: NoFields,
            extra: MetaObject::new(),
        }
    }
}

/// Describes the client or server software at either end of a connection.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Implementation {
    /// The programmatic name.
    pub name: String,
    /// The implementation's version.
    pub version: String,
    /// A human-readable display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// What this implementation does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The implementation's website.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub website_url: Option<String>,
}

impl Implementation {
    /// Builds an implementation identity from a name and version.
    pub fn new(name: impl Into<String>, version: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            version: version.into(),
            title: None,
            description: None,
            website_url: None,
        }
    }
}

/// The optional capabilities a client declares, per request.
///
/// Roots, sampling and logging are deprecated as of [`PROTOCOL_VERSION`] and
/// deliberately not modeled; unknown keys are ignored on the way in.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ClientCapabilities {
    /// Present when the client can answer elicitation requests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elicitation: Option<ElicitationCapability>,
    /// Experimental, non-standard capabilities.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub experimental: Option<Map<String, Value>>,
    /// MCP extensions the client supports, keyed by extension identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extensions: Option<Map<String, Value>>,
}

/// Which elicitation modes a client can answer.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ElicitationCapability {
    /// Present when the client can render a form. Omitted means form-only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub form: Option<Map<String, Value>>,
    /// Present when the client can open a URL for the user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<Map<String, Value>>,
}

/// The optional capabilities a server advertises through discovery.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerCapabilities {
    /// Present when the server offers tools to call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<ToolsCapability>,
    /// Present when the server offers prompt templates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompts: Option<ListChangedCapability>,
    /// Present when the server offers resources to read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resources: Option<ResourcesCapability>,
    /// Present when the server offers argument autocompletion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completions: Option<Map<String, Value>>,
    /// Experimental, non-standard capabilities.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub experimental: Option<Map<String, Value>>,
    /// MCP extensions the server supports, keyed by extension identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extensions: Option<Map<String, Value>>,
}

/// The tools capability.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolsCapability {
    /// Whether the server notifies subscribers when its tool list changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub list_changed: Option<bool>,
}

/// A capability whose only option is list-change notification.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListChangedCapability {
    /// Whether the server notifies subscribers when the list changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub list_changed: Option<bool>,
}

/// The resources capability.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourcesCapability {
    /// Whether clients can subscribe to individual resource updates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subscribe: Option<bool>,
    /// Whether the server notifies subscribers when its resource list changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub list_changed: Option<bool>,
}

/// How long a result may be cached, and by whom.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CacheHint {
    /// How many milliseconds the result stays fresh. `0` means immediately
    /// stale, so the client may re-fetch every time.
    pub ttl_ms: u64,
    /// Who may cache the result.
    pub cache_scope: CacheScope,
}

impl CacheHint {
    /// A hint that the result must not be cached.
    pub fn no_cache() -> Self {
        Self {
            ttl_ms: 0,
            cache_scope: CacheScope::Private,
        }
    }
}

/// Who may reuse a cached result.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CacheScope {
    /// No user-specific data: any client or intermediary may cache it.
    Public,
    /// Only within one authorization context; caches must not be shared.
    Private,
}

/// The parameters of `server/discover`.
pub type DiscoverParams = RequestParams;

/// The payload of [`DiscoverResult`], including its cache hint.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoverFields {
    /// How many milliseconds this advertisement stays fresh. Absent in results
    /// from pre-2026-07-28 servers, which carry no cache hints.
    #[serde(default, deserialize_with = "deserialize_ttl")]
    pub ttl_ms: u64,
    /// Who may cache this advertisement.
    #[serde(default = "default_cache_scope")]
    pub cache_scope: CacheScope,
    /// The protocol versions the server supports; the client picks one.
    pub supported_versions: Vec<String>,
    /// The server's optional capabilities.
    pub capabilities: ServerCapabilities,
    /// Natural-language guidance for using the server effectively, suitable
    /// for a system prompt. Should not repeat tool descriptions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
}

/// The result of `server/discover`: what the server supports.
pub type DiscoverResult = ResultFields<DiscoverFields>;

impl DiscoverResult {
    /// Builds an advertisement of `versions` and `capabilities` under `hint`.
    pub fn new(versions: Vec<String>, capabilities: ServerCapabilities, hint: CacheHint) -> Self {
        Self {
            meta: None,
            result_type: ResultType::complete(),
            extra: MetaObject::new(),
            fields: DiscoverFields {
                ttl_ms: hint.ttl_ms,
                cache_scope: hint.cache_scope,
                supported_versions: versions,
                capabilities,
                instructions: None,
            },
        }
    }
}

/// The parameters of a paginated list request.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PaginatedParams {
    /// The request's protocol metadata. Required.
    #[serde(rename = "_meta")]
    pub meta: RequestMeta,
    /// An opaque position from a previous page's `nextCursor`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

impl PaginatedParams {
    /// Builds first-page parameters declaring [`PROTOCOL_VERSION`].
    pub fn new() -> Self {
        Self {
            meta: RequestMeta::new(),
            cursor: None,
        }
    }

    /// Requests the page after `cursor`.
    pub fn with_cursor(mut self, cursor: impl Into<String>) -> Self {
        self.cursor = Some(cursor.into());
        self
    }
}

impl Default for PaginatedParams {
    fn default() -> Self {
        Self::new()
    }
}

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

/// One block of unstructured content in a tool result.
///
/// Blocks this crate does not consume are kept as raw JSON so a peer's richer
/// content survives a round trip instead of being dropped.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum ContentBlock {
    /// Text provided to or from a model.
    Text {
        /// The text.
        text: String,
        /// Hints about who should see this block and how important it is.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        annotations: Option<Annotations>,
        /// Application-defined metadata.
        #[serde(default, rename = "_meta", skip_serializing_if = "Option::is_none")]
        meta: Option<MetaObject>,
    },
    /// A base64-encoded image.
    Image {
        /// The base64-encoded image data.
        data: String,
        /// The image's MIME type.
        #[serde(alias = "mime_type")]
        mime_type: String,
        /// Hints about who should see this block and how important it is.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        annotations: Option<Annotations>,
        /// Application-defined metadata.
        #[serde(default, rename = "_meta", skip_serializing_if = "Option::is_none")]
        meta: Option<MetaObject>,
    },
    /// A base64-encoded audio clip.
    Audio {
        /// The base64-encoded audio data.
        data: String,
        /// The audio's MIME type.
        #[serde(alias = "mime_type")]
        mime_type: String,
        /// Hints about who should see this block and how important it is.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        annotations: Option<Annotations>,
        /// Application-defined metadata.
        #[serde(default, rename = "_meta", skip_serializing_if = "Option::is_none")]
        meta: Option<MetaObject>,
    },
    /// A link to a resource the server can read, tagged `resource_link`.
    ///
    /// The payload is flattened so it sits beside the `type` tag, where MCP
    /// puts it; a plain newtype variant would nest it under the variant name.
    ResourceLink {
        /// The resource description, kept as raw JSON.
        #[serde(flatten)]
        resource: Value,
    },
    /// A resource embedded in the result, tagged `resource`.
    #[serde(rename = "resource")]
    EmbeddedResource {
        /// The embedded resource, kept as raw JSON.
        #[serde(flatten)]
        resource: Value,
    },
    /// Any other block type, preserved verbatim.
    #[serde(untagged)]
    Other(Value),
}

impl ContentBlock {
    /// Builds a text block with no annotations.
    pub fn text(text: impl Into<String>) -> Self {
        Self::Text {
            text: text.into(),
            annotations: None,
            meta: None,
        }
    }

    /// Returns this block's text, or `None` for non-text content.
    pub fn as_text(&self) -> Option<&str> {
        match self {
            Self::Text { text, .. } => Some(text),
            _ => None,
        }
    }
}

/// Hints about how a piece of content should be used or displayed.
///
/// Unrelated to [`ToolAnnotations`]: these describe one content block, not a
/// tool's effect on the world.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Annotations {
    /// Who the content is for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audience: Option<Vec<Role>>,
    /// Importance from `0` (entirely optional) to `1` (effectively required).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<f64>,
    /// When the content last changed, as an ISO 8601 string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_modified: Option<String>,
}

/// The sender or recipient of a piece of content.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// The user.
    User,
    /// The assistant.
    Assistant,
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// The cache scope assumed when a result carries no hint.
///
/// Pre-2026-07-28 results omit `cacheScope`; pairing this with the defaulted
/// `ttlMs` of `0` reads as "do not cache", matching [`CacheHint::no_cache`].
fn default_cache_scope() -> CacheScope {
    CacheScope::Private
}

/// Reads `ttlMs`, treating a negative hint as immediately stale.
///
/// A server must not send one, but the specification asks a client to ignore it
/// rather than fail. Decoding straight into `u64` would reject the whole result,
/// turning one malformed hint into an unusable tool listing.
fn deserialize_ttl<'de, D>(deserializer: D) -> Result<u64, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let hint = i64::deserialize(deserializer)?;
    Ok(u64::try_from(hint).unwrap_or(0))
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn media_blocks_use_wire_mime_type() {
        for (kind, mime) in [("image", "image/png"), ("audio", "audio/wav")] {
            let wire = json!({"type":kind,"mimeType":mime,"data":"AA=="});
            let block: ContentBlock = serde_json::from_value(wire.clone()).unwrap();
            assert!(matches!(
                (&block, kind),
                (ContentBlock::Image { .. }, "image") | (ContentBlock::Audio { .. }, "audio")
            ));
            assert_eq!(serde_json::to_value(block).unwrap(), wire);
        }
    }

    /// A minimal `tools/call` request body, as a peer would send it.
    fn call_wire() -> Value {
        json!({
            "_meta": {
                "io.modelcontextprotocol/protocolVersion": PROTOCOL_VERSION,
                "io.modelcontextprotocol/clientCapabilities": {}
            },
            "name": "get_weather",
            "arguments": { "city": "Berlin" }
        })
    }

    #[test]
    fn request_meta_requires_version_and_capabilities() {
        let params: CallToolParams = serde_json::from_value(call_wire()).unwrap();
        assert_eq!(params.meta.protocol_version, PROTOCOL_VERSION);
        assert_eq!(
            params.meta.client_capabilities,
            ClientCapabilities::default()
        );

        for missing in [META_PROTOCOL_VERSION, META_CLIENT_CAPABILITIES] {
            let mut wire = call_wire();
            wire["_meta"]
                .as_object_mut()
                .expect("an object")
                .remove(missing);
            assert!(
                serde_json::from_value::<CallToolParams>(wire).is_err(),
                "`{missing}` is required on every request"
            );
        }
    }

    #[test]
    fn request_meta_keeps_unknown_keys_and_the_progress_token() {
        let mut wire = call_wire();
        let meta = wire["_meta"].as_object_mut().expect("an object");
        meta.insert("progressToken".to_owned(), json!("p-1"));
        meta.insert("com.example/trace".to_owned(), json!({ "id": 9 }));

        let params: CallToolParams = serde_json::from_value(wire).unwrap();
        assert_eq!(
            params.meta.progress_token,
            Some(ProgressToken::String("p-1".to_owned()))
        );
        assert_eq!(params.meta.extra["com.example/trace"]["id"], 9);

        let round_tripped = serde_json::to_value(&params).unwrap();
        assert_eq!(round_tripped["_meta"]["com.example/trace"]["id"], 9);
        assert_eq!(round_tripped["_meta"]["progressToken"], "p-1");
    }

    #[test]
    fn absent_result_type_is_read_as_complete() {
        // A server implementing an earlier version omits `resultType`.
        let result: CallToolResult = serde_json::from_value(json!({
            "content": [{ "type": "text", "text": "sunny" }]
        }))
        .unwrap();
        assert_eq!(result.result_type, ResultType::complete());
        assert!(!result.fields.is_error);
    }

    /// Results flatten through serde's internal content type, where an untagged
    /// unit variant would lose its name and degrade to `null`.
    #[test]
    fn result_type_survives_the_flattened_buffer() {
        for result_type in [ResultType::complete(), ResultType::input_required()] {
            let mut result = CallToolResult::text("ok");
            result.result_type = result_type;

            let wire = serde_json::to_value(&result).unwrap();
            assert!(wire["resultType"].is_string(), "got {wire}");
            assert_eq!(
                serde_json::from_value::<CallToolResult>(wire).unwrap(),
                result
            );
        }
    }

    #[test]
    fn unknown_result_type_is_preserved_not_rejected() {
        let result: CallToolResult = serde_json::from_value(json!({
            "resultType": "something_new",
            "content": []
        }))
        .unwrap();
        assert_eq!(
            result.result_type,
            ResultType::Other("something_new".to_owned())
        );
        let wire = serde_json::to_value(&result).unwrap();
        assert_eq!(wire["resultType"], "something_new");
    }

    #[test]
    fn successful_call_result_omits_is_error() {
        let wire = serde_json::to_value(CallToolResult::text("sunny")).unwrap();
        assert!(wire.get("isError").is_none());
        assert_eq!(wire["resultType"], "complete");
        assert_eq!(wire["content"][0]["type"], "text");

        let failed = serde_json::to_value(CallToolResult::error("city not found")).unwrap();
        assert_eq!(failed["isError"], true);
    }

    #[test]
    fn structured_content_accepts_any_json_value() {
        for value in [json!({ "temp": 21 }), json!([1, 2]), json!(7), json!(null)] {
            let result = CallToolResult::text("ok").with_structured_content(value.clone());
            let wire = serde_json::to_value(&result).unwrap();
            assert_eq!(wire["structuredContent"], value);
            assert_eq!(
                serde_json::from_value::<CallToolResult>(wire).unwrap(),
                result
            );
        }
    }

    /// A result is an open object; unmodelled fields must not be dropped.
    #[test]
    fn unknown_result_fields_survive_a_round_trip() {
        let wire = json!({
            "resultType": "complete",
            "content": [],
            "requestState": "opaque-blob",
            "com.example/extra": 7
        });
        let result: CallToolResult = serde_json::from_value(wire).unwrap();
        assert_eq!(result.extra["requestState"], "opaque-blob");
        assert_eq!(result.extra["com.example/extra"], 7);

        let back = serde_json::to_value(&result).unwrap();
        assert_eq!(back["requestState"], "opaque-blob");
        assert_eq!(back["com.example/extra"], 7);
    }

    #[test]
    fn embedded_resource_is_tagged_resource_not_embedded_resource() {
        let wire = json!({
            "type": "resource",
            "resource": { "uri": "file:///a.txt", "text": "hi" }
        });
        let block: ContentBlock = serde_json::from_value(wire.clone()).unwrap();
        assert!(matches!(block, ContentBlock::EmbeddedResource { .. }));
        assert_eq!(serde_json::to_value(&block).unwrap(), wire);
    }

    #[test]
    fn resource_link_and_unknown_blocks_survive_a_round_trip() {
        for wire in [
            json!({ "type": "resource_link", "uri": "file:///a.txt", "name": "a" }),
            json!({ "type": "future_block", "payload": [1, 2, 3] }),
        ] {
            let block: ContentBlock = serde_json::from_value(wire.clone()).unwrap();
            assert_eq!(serde_json::to_value(&block).unwrap(), wire);
            assert_eq!(block.as_text(), None);
        }
    }

    #[test]
    fn text_block_round_trips_with_annotations() {
        let block = ContentBlock::Text {
            text: "sunny".to_owned(),
            annotations: Some(Annotations {
                audience: Some(vec![Role::Assistant]),
                priority: Some(0.5),
                last_modified: None,
            }),
            meta: None,
        };
        let wire = serde_json::to_value(&block).unwrap();
        assert_eq!(wire["annotations"]["audience"], json!(["assistant"]));
        assert_eq!(wire["annotations"]["priority"], 0.5);
        assert!(wire["annotations"].get("lastModified").is_none());
        assert_eq!(block.as_text(), Some("sunny"));
        assert_eq!(serde_json::from_value::<ContentBlock>(wire).unwrap(), block);
    }

    #[test]
    fn discover_result_carries_versions_capabilities_and_cache_hint() {
        let mut result = DiscoverResult::new(
            vec![PROTOCOL_VERSION.to_owned()],
            ServerCapabilities {
                tools: Some(ToolsCapability::default()),
                ..ServerCapabilities::default()
            },
            CacheHint {
                ttl_ms: 60_000,
                cache_scope: CacheScope::Public,
            },
        );
        result.fields.instructions = Some("Weather tools.".to_owned());
        let wire = serde_json::to_value(&result).unwrap();
        assert_eq!(wire["supportedVersions"], json!([PROTOCOL_VERSION]));
        assert_eq!(wire["ttlMs"], 60_000);
        assert_eq!(wire["cacheScope"], "public");
        assert_eq!(wire["capabilities"]["tools"], json!({}));
        assert_eq!(
            serde_json::from_value::<DiscoverResult>(wire).unwrap(),
            result
        );
    }

    #[test]
    fn list_tools_result_round_trips_with_a_cursor() {
        let mut result = ListToolsResult::new(
            vec![Tool {
                name: "get_weather".to_owned(),
                title: None,
                description: Some("Look up the weather.".to_owned()),
                input_schema: json!({ "type": "object" }),
                output_schema: None,
                annotations: None,
                meta: None,
            }],
            CacheHint::no_cache(),
        );
        result.fields.next_cursor = Some("page-2".to_owned());
        let wire = serde_json::to_value(&result).unwrap();
        assert_eq!(wire["nextCursor"], "page-2");
        assert_eq!(wire["ttlMs"], 0);
        assert_eq!(wire["cacheScope"], "private");
        assert!(wire["tools"][0].get("outputSchema").is_none());
        assert_eq!(
            serde_json::from_value::<ListToolsResult>(wire).unwrap(),
            result
        );
    }

    #[test]
    fn legacy_results_without_cache_hints_or_result_type_still_parse() {
        // Pre-2026-07-28 servers send neither cache hints nor resultType.
        let list = json!({ "tools": [], "nextCursor": "7" });
        let parsed: ListToolsResult = serde_json::from_value(list).unwrap();
        assert_eq!(parsed.fields.ttl_ms, 0);
        assert_eq!(parsed.fields.cache_scope, CacheScope::Private);
        assert_eq!(parsed.fields.next_cursor.as_deref(), Some("7"));
        assert_eq!(parsed.result_type, ResultType::complete());

        let call = json!({ "content": [{ "type": "text", "text": "ok" }] });
        let parsed: CallToolResult = serde_json::from_value(call).unwrap();
        assert!(!parsed.fields.is_error);
        assert_eq!(parsed.fields.content[0].as_text(), Some("ok"));
    }

    #[test]
    fn a_negative_ttl_is_read_as_stale_rather_than_rejected() {
        // A server must not send one, but ignoring it keeps the listing usable.
        let list = json!({ "tools": [], "ttlMs": -1 });
        let parsed: ListToolsResult = serde_json::from_value(list).unwrap();
        assert_eq!(parsed.fields.ttl_ms, 0);

        let discover = json!({
            "supportedVersions": [PROTOCOL_VERSION],
            "capabilities": {},
            "ttlMs": -500,
        });
        let parsed: DiscoverResult = serde_json::from_value(discover).unwrap();
        assert_eq!(parsed.fields.ttl_ms, 0);
    }

    #[test]
    fn paginated_params_omit_the_cursor_on_the_first_page() {
        let wire = serde_json::to_value(PaginatedParams::new()).unwrap();
        assert!(wire.get("cursor").is_none());
        let next = serde_json::to_value(PaginatedParams::new().with_cursor("page-2")).unwrap();
        assert_eq!(next["cursor"], "page-2");
    }

    #[test]
    fn tool_without_arguments_omits_the_arguments_field() {
        let params = CallToolParams::without_arguments("ping");
        let wire = serde_json::to_value(&params).unwrap();
        assert!(wire.get("arguments").is_none());
        assert_eq!(
            serde_json::from_value::<CallToolParams>(wire).unwrap(),
            params
        );
    }

    #[test]
    fn the_meta_key_constants_match_the_serialized_names() {
        let meta = RequestMeta::new().with_client_info(Implementation::new("probe", "1"));
        let wire = serde_json::to_value(&meta).unwrap();
        assert!(wire.get(META_PROTOCOL_VERSION).is_some());
        assert!(wire.get(META_CLIENT_CAPABILITIES).is_some());
        assert!(wire.get(META_CLIENT_INFO).is_some());

        let result = ResultMeta {
            server_info: Some(Implementation::new("server", "1")),
            extra: MetaObject::new(),
        };
        let wire = serde_json::to_value(&result).unwrap();
        assert!(wire.get(META_SERVER_INFO).is_some());

        let notification = NotificationMeta {
            subscription_id: Some(Id::Number(3)),
            extra: MetaObject::new(),
        };
        let wire = serde_json::to_value(&notification).unwrap();
        assert_eq!(wire[META_SUBSCRIPTION_ID], 3);
    }
}
