//! The legacy lifecycle: `initialize` negotiation for protocol version
//! [`LEGACY_PROTOCOL_VERSION`] (`2025-06-18`).
//!
//! The stateless revision ([`PROTOCOL_VERSION`](super::PROTOCOL_VERSION)) moved
//! version and capabilities into every request's `_meta` and dropped the
//! handshake. Peers speaking the older revision still require it: the client
//! sends `initialize`, the server answers with the version it will use, and the
//! client confirms with `notifications/initialized` before any other request.
//!
//! These types are shared by both halves. The capability and identity shapes
//! are reused from [`super::types`]: their optional fields cover both revisions,
//! and unknown keys in a peer's payload are ignored rather than rejected.

use serde::{Deserialize, Serialize};
use serde_json::Map;

use super::jsonrpc::{Notification, Version};
use super::types::{ClientCapabilities, Implementation, ServerCapabilities};

/// The legacy protocol version this crate can negotiate down to.
pub const LEGACY_PROTOCOL_VERSION: &str = "2025-06-18";

/// The request opening a legacy session.
pub const METHOD_INITIALIZE: &str = "initialize";
/// The notification confirming a legacy session is ready.
pub const METHOD_INITIALIZED: &str = "notifications/initialized";
/// The liveness probe legacy peers may send at any time, even before initializing.
pub const METHOD_PING: &str = "ping";

/// The parameters of `initialize`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InitializeParams {
    /// The latest protocol version the client supports.
    pub protocol_version: String,
    /// The capabilities the client offers for this session.
    pub capabilities: ClientCapabilities,
    /// Identifies the client software.
    pub client_info: Implementation,
}

impl InitializeParams {
    /// Builds an offer of [`LEGACY_PROTOCOL_VERSION`] with no optional capabilities.
    pub fn new(client_info: Implementation) -> Self {
        Self {
            protocol_version: LEGACY_PROTOCOL_VERSION.to_owned(),
            capabilities: ClientCapabilities::default(),
            client_info,
        }
    }
}

/// The result of `initialize`: the version and capabilities the server chose.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InitializeResult {
    /// The protocol version the server will use for this session. If it differs
    /// from the client's offer and the client cannot speak it, the client should
    /// disconnect.
    pub protocol_version: String,
    /// The capabilities the server offers for this session.
    pub capabilities: ServerCapabilities,
    /// Identifies the server software.
    pub server_info: Implementation,
    /// Natural-language guidance for using the server effectively.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
}

impl InitializeResult {
    /// Builds a result advertising `version`, `capabilities`, and `server_info`.
    pub fn new(
        version: impl Into<String>,
        capabilities: ServerCapabilities,
        server_info: Implementation,
    ) -> Self {
        Self {
            protocol_version: version.into(),
            capabilities,
            server_info,
            instructions: None,
        }
    }
}

/// The `notifications/initialized` confirmation, which carries no parameters.
pub fn initialized_notification() -> Notification {
    Notification {
        jsonrpc: Version,
        method: METHOD_INITIALIZED.to_owned(),
        params: None,
    }
}

/// An empty result object, the answer to `ping`.
pub fn empty_result() -> Map<String, serde_json::Value> {
    Map::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::jsonrpc::JSONRPC_VERSION;
    use crate::protocol::types::{Implementation, ToolsCapability};
    use serde_json::json;

    #[test]
    fn initialize_params_use_the_legacy_wire_names() {
        let params = InitializeParams::new(Implementation::new("probe", "1"));
        let wire = serde_json::to_value(&params).unwrap();
        assert_eq!(wire["protocolVersion"], LEGACY_PROTOCOL_VERSION);
        assert_eq!(wire["clientInfo"]["name"], "probe");
        assert_eq!(wire["capabilities"], json!({}));
        assert_eq!(
            serde_json::from_value::<InitializeParams>(wire).unwrap(),
            params
        );
    }

    #[test]
    fn initialize_result_round_trips_with_instructions() {
        let mut result = InitializeResult::new(
            LEGACY_PROTOCOL_VERSION,
            ServerCapabilities {
                tools: Some(ToolsCapability { list_changed: None }),
                ..ServerCapabilities::default()
            },
            Implementation::new("server", "2"),
        );
        result.instructions = Some("be concise".to_owned());
        let wire = serde_json::to_value(&result).unwrap();
        assert_eq!(wire["protocolVersion"], LEGACY_PROTOCOL_VERSION);
        assert_eq!(wire["serverInfo"]["version"], "2");
        assert_eq!(wire["instructions"], "be concise");
        assert!(wire.get("resultType").is_none(), "legacy has no resultType");
        assert_eq!(
            serde_json::from_value::<InitializeResult>(wire).unwrap(),
            result
        );
    }

    #[test]
    fn a_legacy_peers_extra_capability_keys_are_tolerated() {
        // 2025-06-18 clients may offer roots/sampling, which this crate does not
        // model; they must not break decoding.
        let wire = json!({
            "protocolVersion": LEGACY_PROTOCOL_VERSION,
            "capabilities": { "roots": { "listChanged": true }, "sampling": {} },
            "clientInfo": { "name": "old-host", "version": "0" }
        });
        let params: InitializeParams = serde_json::from_value(wire).unwrap();
        assert_eq!(params.client_info.name, "old-host");
    }

    #[test]
    fn initialized_is_a_parameterless_notification() {
        let notification = initialized_notification();
        assert_eq!(notification.method, METHOD_INITIALIZED);
        assert!(notification.params.is_none());
        let wire = serde_json::to_value(&notification).unwrap();
        assert_eq!(wire["jsonrpc"], JSONRPC_VERSION);
        assert!(wire.get("id").is_none());
    }

    #[test]
    fn ping_answers_with_an_empty_object() {
        assert!(empty_result().is_empty());
    }
}
