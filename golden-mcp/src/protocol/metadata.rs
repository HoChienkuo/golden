//! Version, metadata and client/server identity.
use super::capabilities::ClientCapabilities;
use super::jsonrpc::Id;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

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
