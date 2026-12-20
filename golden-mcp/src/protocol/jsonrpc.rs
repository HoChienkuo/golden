//! The JSON-RPC 2.0 envelope MCP messages travel in.
//!
//! Only the envelope lives here: `method` and `params` stay untyped so a peer
//! can carry methods this crate does not implement yet. The MCP payloads are in
//! [`super::types`].

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};

use super::types::ClientCapabilities;

/// The only JSON-RPC version MCP uses, sent as the `jsonrpc` field.
pub const JSONRPC_VERSION: &str = "2.0";

/// Invalid JSON was received: JSON-RPC `-32700`.
pub const PARSE_ERROR: i64 = -32700;
/// The message is not a valid request object: JSON-RPC `-32600`.
pub const INVALID_REQUEST: i64 = -32600;
/// The method does not exist or was not advertised: JSON-RPC `-32601`.
pub const METHOD_NOT_FOUND: i64 = -32601;
/// The parameters are malformed, or name something unknown: JSON-RPC `-32602`.
pub const INVALID_PARAMS: i64 = -32602;
/// The receiver hit an unexpected condition: JSON-RPC `-32603`.
pub const INTERNAL_ERROR: i64 = -32603;

/// HTTP headers disagree with the request body: MCP `-32020`.
pub const HEADER_MISMATCH: i64 = -32020;
/// A required client capability was not declared: MCP `-32021`.
pub const MISSING_REQUIRED_CLIENT_CAPABILITY: i64 = -32021;
/// The requested protocol version is not supported: MCP `-32022`.
pub const UNSUPPORTED_PROTOCOL_VERSION: i64 = -32022;

/// The `jsonrpc` field, which must be exactly [`JSONRPC_VERSION`].
///
/// A unit struct rather than a `String` so a peer cannot send another version
/// and have it silently accepted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Version;

impl Serialize for Version {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(JSONRPC_VERSION)
    }
}

impl<'de> Deserialize<'de> for Version {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let version = String::deserialize(deserializer)?;
        if version == JSONRPC_VERSION {
            Ok(Self)
        } else {
            Err(serde::de::Error::custom(format!(
                "unsupported jsonrpc version `{version}`, expected `{JSONRPC_VERSION}`"
            )))
        }
    }
}

/// A request id: JSON-RPC allows a string or a number, never null.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Id {
    /// A numeric id.
    Number(i64),
    /// A string id.
    String(String),
}

/// Anything decodable off the wire, or encodable to be sent.
///
/// Untagged, so the variants are tried in order: a request carries an `id`, a
/// notification does not, and a response carries a `result` or an `error`
/// instead of a `method`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Message {
    /// A request that expects a response.
    Request(Request),
    /// A notification, which expects no response.
    Notification(Notification),
    /// A response to an earlier request.
    Response(Response),
}

/// A request that expects a response.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Request {
    /// Always [`JSONRPC_VERSION`].
    pub jsonrpc: Version,
    /// The id the response must echo back.
    pub id: Id,
    /// The method to invoke, such as `tools/call`.
    pub method: String,
    /// The method's parameters. Required by MCP even when empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Map<String, Value>>,
}

impl Request {
    /// Builds a request with the given id, method and parameters.
    pub fn new(id: Id, method: impl Into<String>, params: Map<String, Value>) -> Self {
        Self {
            jsonrpc: Version,
            id,
            method: method.into(),
            params: Some(params),
        }
    }
}

/// A notification, which expects no response.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Notification {
    /// Always [`JSONRPC_VERSION`].
    pub jsonrpc: Version,
    /// The notification method, such as `notifications/cancelled`.
    pub method: String,
    /// The notification's parameters, when it has any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Map<String, Value>>,
}

impl Notification {
    /// Builds a notification with the given method and parameters.
    pub fn new(method: impl Into<String>, params: Map<String, Value>) -> Self {
        Self {
            jsonrpc: Version,
            method: method.into(),
            params: Some(params),
        }
    }
}

/// A response to an earlier request, carrying either a result or an error.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Response {
    /// Always [`JSONRPC_VERSION`].
    pub jsonrpc: Version,
    /// The id of the request being answered. Absent when the request itself
    /// could not be read, for example on a parse error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<Id>,
    /// The result or the error, never both.
    #[serde(flatten)]
    pub outcome: Outcome,
}

impl Response {
    /// Builds a successful response to `id`.
    pub fn result(id: Id, result: Value) -> Self {
        Self {
            jsonrpc: Version,
            id: Some(id),
            outcome: Outcome::Result(result),
        }
    }

    /// Builds an error response to `id`.
    pub fn error(id: Id, error: RpcError) -> Self {
        Self {
            jsonrpc: Version,
            id: Some(id),
            outcome: Outcome::Error(error),
        }
    }

    /// Builds an error response with no id, for a request that could not be read.
    pub fn error_without_id(error: RpcError) -> Self {
        Self {
            jsonrpc: Version,
            id: None,
            outcome: Outcome::Error(error),
        }
    }
}

/// The payload of a [`Response`]: exactly one of a result or an error.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    /// The request succeeded. Typed per method by [`super::types`].
    Result(Value),
    /// The request failed at the protocol level.
    Error(RpcError),
}

/// A JSON-RPC error object.
///
/// Tool failures do not belong here: they are reported inside a
/// [`CallToolResult`](super::types::CallToolResult) with `isError` set, so the
/// model can see them and self-correct.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RpcError {
    /// The error code, one of the constants in this module or an
    /// implementation-defined code in `-32000..=-32019`.
    pub code: i64,
    /// A short description, limited to a concise single sentence.
    pub message: String,
    /// Additional information defined by the sender.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl RpcError {
    /// Builds an error with the given code and message.
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    /// Attaches additional information about the failure.
    pub fn with_data(mut self, data: Value) -> Self {
        self.data = Some(data);
        self
    }

    /// Reports invalid JSON ([`PARSE_ERROR`]).
    pub fn parse(message: impl Into<String>) -> Self {
        Self::new(PARSE_ERROR, message)
    }

    /// Reports a message that is not a valid request ([`INVALID_REQUEST`]).
    pub fn invalid_request(message: impl Into<String>) -> Self {
        Self::new(INVALID_REQUEST, message)
    }

    /// Reports an unimplemented or unadvertised method ([`METHOD_NOT_FOUND`]).
    pub fn method_not_found(method: impl std::fmt::Display) -> Self {
        Self::new(METHOD_NOT_FOUND, format!("unknown method: {method}"))
    }

    /// Reports malformed parameters or an unknown name ([`INVALID_PARAMS`]).
    pub fn invalid_params(message: impl Into<String>) -> Self {
        Self::new(INVALID_PARAMS, message)
    }

    /// Reports an unexpected internal condition ([`INTERNAL_ERROR`]).
    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(INTERNAL_ERROR, message)
    }

    /// Reports an unsupported protocol version ([`UNSUPPORTED_PROTOCOL_VERSION`]),
    /// listing what the server does support so the client can retry.
    pub fn unsupported_version(requested: impl Into<String>, supported: Vec<String>) -> Self {
        Self::new(
            UNSUPPORTED_PROTOCOL_VERSION,
            "unsupported protocol version".to_owned(),
        )
        .with_data(serde_json::json!({
            "requested": requested.into(),
            "supported": supported,
        }))
    }

    /// Reports a client capability the request requires but did not declare
    /// ([`MISSING_REQUIRED_CLIENT_CAPABILITY`]).
    pub fn missing_client_capability(required: ClientCapabilities) -> Self {
        Self::new(
            MISSING_REQUIRED_CLIENT_CAPABILITY,
            "missing required client capability".to_owned(),
        )
        .with_data(serde_json::json!({ "requiredCapabilities": required }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn params() -> Map<String, Value> {
        json!({ "_meta": {} })
            .as_object()
            .expect("an object literal")
            .clone()
    }

    #[test]
    fn request_round_trips_with_a_numeric_id() {
        let message = Message::Request(Request::new(Id::Number(7), "tools/list", params()));
        let wire = serde_json::to_value(&message).unwrap();
        assert_eq!(wire["jsonrpc"], "2.0");
        assert_eq!(wire["id"], 7);
        assert_eq!(wire["method"], "tools/list");
        assert_eq!(serde_json::from_value::<Message>(wire).unwrap(), message);
    }

    #[test]
    fn notification_has_no_id_and_still_decodes_as_a_notification() {
        let message = Message::Notification(Notification::new(
            "notifications/cancelled",
            json!({ "requestId": 7 })
                .as_object()
                .expect("an object literal")
                .clone(),
        ));
        let wire = serde_json::to_value(&message).unwrap();
        assert!(wire.get("id").is_none());
        assert_eq!(serde_json::from_value::<Message>(wire).unwrap(), message);
    }

    #[test]
    fn response_result_and_error_are_mutually_exclusive_on_the_wire() {
        let ok = Response::result(Id::String("a".to_owned()), json!({ "tools": [] }));
        let wire = serde_json::to_value(&ok).unwrap();
        assert!(wire.get("error").is_none());
        assert_eq!(wire["id"], "a");
        assert_eq!(
            serde_json::from_value::<Message>(wire).unwrap(),
            Message::Response(ok)
        );

        let failed = Response::error(Id::Number(1), RpcError::method_not_found("prompts/list"));
        let wire = serde_json::to_value(&failed).unwrap();
        assert!(wire.get("result").is_none());
        assert_eq!(wire["error"]["code"], METHOD_NOT_FOUND);
        assert_eq!(
            serde_json::from_value::<Message>(wire).unwrap(),
            Message::Response(failed)
        );
    }

    #[test]
    fn error_response_may_omit_the_id() {
        let response = Response::error_without_id(RpcError::parse("expected value"));
        let wire = serde_json::to_value(&response).unwrap();
        assert!(wire.get("id").is_none());
        assert_eq!(serde_json::from_value::<Response>(wire).unwrap(), response);
    }

    #[test]
    fn another_jsonrpc_version_is_rejected() {
        let wire = json!({
            "jsonrpc": "1.0",
            "id": 1,
            "method": "tools/list",
            "params": {}
        });
        assert!(serde_json::from_value::<Message>(wire.clone()).is_err());

        // `Message` is untagged, so it reports only that no variant matched.
        // The reason survives on the concrete type.
        let error = serde_json::from_value::<Request>(wire).expect_err("only 2.0 is accepted");
        assert!(error.to_string().contains("unsupported jsonrpc version"));
    }

    #[test]
    fn null_id_is_not_a_request_id() {
        assert!(serde_json::from_value::<Id>(Value::Null).is_err());
    }

    #[test]
    fn a_response_is_not_mistaken_for_a_request() {
        // A response has no `method`, so the request and notification variants
        // must both fail before the response variant is tried.
        let wire = json!({ "jsonrpc": "2.0", "id": 1, "result": {} });
        assert!(matches!(
            serde_json::from_value::<Message>(wire).unwrap(),
            Message::Response(_)
        ));
    }

    #[test]
    fn unsupported_version_error_carries_both_version_lists() {
        let error = RpcError::unsupported_version("2025-11-25", vec!["2026-07-28".to_owned()]);
        assert_eq!(error.code, UNSUPPORTED_PROTOCOL_VERSION);
        let data = error.data.expect("the version lists are attached");
        assert_eq!(data["requested"], "2025-11-25");
        assert_eq!(data["supported"], json!(["2026-07-28"]));
    }
}
