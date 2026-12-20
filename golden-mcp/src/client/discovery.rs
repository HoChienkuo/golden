//! Server discovery and reuse of the negotiation probe.
use super::Client;
use super::cache::expiry;
use super::request::{decode_complete, to_map};
use crate::Error;
use crate::protocol::types::{
    CacheHint, DiscoverResult, METHOD_DISCOVER, RequestParams, ResultMeta,
};
use serde_json::Map;

impl Client {
    /// Discovers the server's supported versions and capabilities.
    ///
    /// The answer is reused while the server's `ttlMs` keeps it fresh, so a
    /// repeated call costs no round trip. In legacy mode it is synthesized from
    /// the cached `initialize` result, since `server/discover` does not exist in
    /// that revision and carries no hint to honor.
    pub async fn discover(&self) -> Result<DiscoverResult, Error> {
        let (resolved, probe) = self.resolve_with_probe().await?;
        if let Some(result) = probe {
            return Ok(result);
        }
        if resolved.legacy {
            let init = resolved.init.as_ref().expect("legacy resolution handshook");
            let mut result = DiscoverResult::new(
                vec![init.protocol_version.clone()],
                init.capabilities.clone(),
                CacheHint::no_cache(),
            );
            result.fields.instructions = init.instructions.clone();
            result.meta = Some(ResultMeta {
                server_info: Some(init.server_info.clone()),
                extra: Map::new(),
            });
            return Ok(result);
        }
        if let Some(cached) = self.discover_cache.load() {
            return Ok(cached);
        }
        self.fetch_discovery().await
    }

    pub(super) async fn fetch_discovery(&self) -> Result<DiscoverResult, Error> {
        let mut params = RequestParams::new();
        params.meta = self.meta();
        let value = self.send_request(METHOD_DISCOVER, to_map(params)?).await?;
        let result: DiscoverResult = decode_complete(value)?;
        if let Some(expires_at) = expiry(result.fields.ttl_ms) {
            self.discover_cache.store(result.clone(), expires_at);
        }
        Ok(result)
    }
}
