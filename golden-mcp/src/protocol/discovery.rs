//! Discovery request and result fields.
use super::capabilities::ServerCapabilities;
use super::metadata::{MetaObject, RequestParams};
use super::pagination::{CacheHint, CacheScope, default_cache_scope, deserialize_ttl};
use super::result::{ResultFields, ResultType};
use serde::{Deserialize, Serialize};

/// The method a server must implement to advertise versions and capabilities.
pub const METHOD_DISCOVER: &str = "server/discover";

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
