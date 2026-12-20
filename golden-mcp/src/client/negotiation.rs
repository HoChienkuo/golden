//! Dialect selection and legacy initialization.
use super::Client;
use super::request::to_map;
use crate::Error;
use crate::protocol::jsonrpc::METHOD_NOT_FOUND;
use crate::protocol::legacy::{
    InitializeParams, InitializeResult, LEGACY_PROTOCOL_VERSION, METHOD_INITIALIZE,
    initialized_notification,
};
use crate::protocol::types::{DiscoverResult, PROTOCOL_VERSION};

/// Which protocol dialect the client should speak.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    /// Probe with `server/discover`; fall back to the legacy `initialize`
    /// handshake when the server does not know that method. The default.
    #[default]
    Auto,
    /// Speak only the stateless revision ([`PROTOCOL_VERSION`]).
    Stateless,
    /// Speak only the legacy revision ([`LEGACY_PROTOCOL_VERSION`]), opening
    /// with `initialize` and confirming with `notifications/initialized`.
    Legacy,
}

/// The outcome of dialect resolution, cached for the connection's lifetime.
pub(super) struct Resolved {
    /// Whether requests use the legacy dialect (bare params, no `_meta`).
    pub(super) legacy: bool,
    /// The server's `initialize` answer, when a handshake happened. Used to
    /// synthesize [`Client::discover`] in legacy mode.
    pub(super) init: Option<InitializeResult>,
}

impl Client {
    /// Resolves the dialect once, caching the outcome for later calls.
    pub(super) async fn resolved(&self) -> Result<&Resolved, Error> {
        Ok(self.resolve_with_probe().await?.0)
    }

    // Only the caller that performed the probe can use a zero-TTL result.
    pub(super) async fn resolve_with_probe(
        &self,
    ) -> Result<(&Resolved, Option<DiscoverResult>), Error> {
        let mut probe = None;
        let resolved = self
            .resolved
            .get_or_try_init(|| self.negotiate(&mut probe))
            .await?;
        Ok((resolved, probe))
    }

    /// Chooses the dialect according to [`Mode`].
    async fn negotiate(&self, probe: &mut Option<DiscoverResult>) -> Result<Resolved, Error> {
        match self.mode {
            Mode::Stateless => Ok(Resolved {
                legacy: false,
                init: None,
            }),
            Mode::Legacy => self.handshake().await,
            Mode::Auto => {
                match self.fetch_discovery().await {
                    Ok(result) => {
                        *probe = Some(result);
                        Ok(Resolved {
                            legacy: false,
                            init: None,
                        })
                    }
                    // Only an unknown method means "stateless not spoken"; other
                    // errors are real failures and must not trigger a fallback.
                    Err(Error::Protocol { code, .. }) if code == METHOD_NOT_FOUND => {
                        self.handshake().await
                    }
                    // Over HTTP a pre-2026-07-28 server rejects the modern probe
                    // with a bare 4xx and no recognizable JSON-RPC error body,
                    // which surfaces as `Error::Http`. A modern server's 400/404
                    // always carries a JSON-RPC error and is handled above, so it
                    // never reaches this arm.
                    Err(Error::Http {
                        status: 400 | 404 | 405,
                        ..
                    }) => self.handshake().await,
                    Err(error) => Err(error),
                }
            }
        }
    }

    /// Performs the legacy `initialize` handshake and confirms it.
    async fn handshake(&self) -> Result<Resolved, Error> {
        let params = InitializeParams::new(self.info.clone());
        let value = self
            .send_request(METHOD_INITIALIZE, to_map(params)?)
            .await?;
        let init: InitializeResult = serde_json::from_value(value)?;
        match init.protocol_version.as_str() {
            LEGACY_PROTOCOL_VERSION => {
                tokio::time::timeout(
                    self.timeout,
                    self.exchange.notify(initialized_notification()),
                )
                .await
                .map_err(|_| Error::Timeout)??;
                Ok(Resolved {
                    legacy: true,
                    init: Some(init),
                })
            }
            // A server answering initialize with the native version speaks
            // stateless; no confirmation notification exists in that revision.
            PROTOCOL_VERSION => Ok(Resolved {
                legacy: false,
                init: Some(init),
            }),
            other => Err(Error::UnsupportedVersion {
                requested: other.to_owned(),
                supported: vec![
                    PROTOCOL_VERSION.to_owned(),
                    LEGACY_PROTOCOL_VERSION.to_owned(),
                ],
            }),
        }
    }
}
