//! Cache hints and opaque listing cursors.
use super::metadata::RequestMeta;
use serde::{Deserialize, Serialize};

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
    /// Builds first-page parameters declaring [`PROTOCOL_VERSION`](super::PROTOCOL_VERSION).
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

/// The cache scope assumed when a result carries no hint.
///
/// Pre-2026-07-28 results omit `cacheScope`; pairing this with the defaulted
/// `ttlMs` of `0` reads as "do not cache", matching [`CacheHint::no_cache`].
pub(super) fn default_cache_scope() -> CacheScope {
    CacheScope::Private
}

/// Reads `ttlMs`, treating a negative hint as immediately stale.
///
/// A server must not send one, but the specification asks a client to ignore it
/// rather than fail. Decoding straight into `u64` would reject the whole result,
/// turning one malformed hint into an unusable tool listing.
pub(super) fn deserialize_ttl<'de, D>(deserializer: D) -> Result<u64, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let hint = i64::deserialize(deserializer)?;
    Ok(u64::try_from(hint).unwrap_or(0))
}
