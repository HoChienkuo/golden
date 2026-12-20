use std::io;

use crate::protocol::RpcError;
use crate::tool::ToolError;

/// The error type for golden-mcp.
///
/// This is the crate's own failure vocabulary, used by the transport and the
/// client/server loops. It is *not* what a [`Tool`](crate::tool::Tool)
/// implementation returns: the kernel's tool contract fixes that at
/// [`ToolError`], so `golden-agent` can keep matching on `Error::Tool` without
/// knowing MCP exists. A remote call therefore folds its failures into
/// `ToolError` at the tool boundary — see
/// [`classify_tool_error`](crate::protocol::mapping::classify_tool_error) for the
/// server direction and `ToolError::other` for the client direction, which keeps
/// this type reachable as a typed `source()` for middleware to inspect.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// A message could not be encoded or decoded as JSON.
    #[error("invalid JSON: {0}")]
    Json(#[from] serde_json::Error),

    /// The underlying transport failed.
    #[error("transport error: {0}")]
    Io(#[from] io::Error),

    /// The peer returned a JSON-RPC error.
    #[error("protocol error ({code}): {message}")]
    Protocol {
        /// The JSON-RPC error code.
        code: i64,
        /// The peer's description of the failure.
        message: String,
        /// Additional information the peer attached, if any.
        data: Option<serde_json::Value>,
    },

    /// The peer does not support a protocol version this crate can speak.
    #[error("unsupported protocol version `{requested}`; peer supports {supported:?}")]
    UnsupportedVersion {
        /// The version that was requested.
        requested: String,
        /// The versions the peer advertised.
        supported: Vec<String>,
    },

    /// A tool listing repeated a cursor or exceeded the local limits.
    #[error("invalid tool pagination: {0}")]
    Pagination(&'static str),

    /// A response did not identify the request it belongs to.
    #[error("unexpected JSON-RPC response id")]
    ResponseIdMismatch,

    /// A request did not complete within its deadline.
    #[error("request timed out")]
    Timeout,

    /// The transport closed before the response arrived.
    #[error("transport closed")]
    TransportClosed,

    /// An HTTP peer answered with a failure status and no JSON-RPC error body.
    ///
    /// A failure status that *does* carry a JSON-RPC error is reported as
    /// [`Error::Protocol`] instead, so callers can act on the code.
    #[error("HTTP {status}: {message}")]
    Http {
        /// The HTTP status code returned.
        status: u16,
        /// The response body, or a description when it could not be read.
        message: String,
    },

    /// The HTTP client could not reach the peer or complete the exchange.
    #[error("network error: {0}")]
    Network(String),

    /// A message was sent in a direction the MCP stdio profile forbids:
    /// clients must not send responses, servers must not send requests.
    #[error("a {role} cannot send a {kind}")]
    Direction {
        /// The local endpoint's role, `"client"` or `"server"`.
        role: &'static str,
        /// The kind of message that was rejected.
        kind: &'static str,
    },

    /// A multi round-trip flow kept asking for input past the local limit.
    ///
    /// The peer may re-ask indefinitely, so the client caps how many attempts
    /// one call makes. This is a local decision, not a JSON-RPC error: the
    /// specification assigns no code to it.
    #[error("gave up after {limit} round trips still requesting input")]
    TooManyRoundTrips {
        /// How many attempts were made before giving up.
        limit: usize,
    },

    /// A tool could not be resolved or executed.
    #[error("{0}")]
    Tool(#[from] ToolError),
}

impl From<RpcError> for Error {
    fn from(error: RpcError) -> Self {
        Self::Protocol {
            code: error.code,
            message: error.message,
            data: error.data,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::jsonrpc;
    use std::error::Error as _;

    #[test]
    fn rpc_error_keeps_its_code_and_data() {
        let error = Error::from(RpcError::unsupported_version(
            "2025-11-25",
            vec!["2026-07-28".to_owned()],
        ));
        match error {
            Error::Protocol { code, data, .. } => {
                assert_eq!(code, jsonrpc::UNSUPPORTED_PROTOCOL_VERSION);
                let data = data.expect("the version lists are kept");
                assert_eq!(data["requested"], "2025-11-25");
            }
            other => panic!("expected a protocol error, got {other:?}"),
        }
    }

    #[test]
    fn tool_source_chain_survives_conversion() {
        let error = Error::from(ToolError::other("read", io::Error::other("failed")));
        let tool = error.source().unwrap().downcast_ref::<ToolError>().unwrap();
        assert_eq!(tool.name(), "read");
        assert!(tool.source().unwrap().is::<io::Error>());
    }

    /// A remote failure reaches `golden-agent` as `Error::Tool` while this type
    /// stays inspectable through the source chain.
    #[test]
    fn mcp_failures_stay_inspectable_through_the_tool_boundary() {
        let mcp = Error::TransportClosed;
        let tool = ToolError::other("remote_read", mcp);

        // What the client hands to `Tool::call`, and what the agent lifts via `?`.
        let lifted = ToolError::from_result("remote_read", tool);
        assert_eq!(lifted.name(), "remote_read");
        assert!(matches!(lifted, ToolError::Other { .. }));

        let inner = lifted.source().unwrap().downcast_ref::<Error>().unwrap();
        assert!(matches!(inner, Error::TransportClosed));
    }
}
