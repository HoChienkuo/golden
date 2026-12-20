//! Request metadata, deadlines and common response decoding.
use super::Client;
use crate::Error;
use crate::protocol::jsonrpc::INVALID_REQUEST;
use crate::protocol::types::{ElicitationCapability, RequestMeta, ResultType};
use serde::Serialize;
use serde_json::{Map, Value};

impl Client {
    /// Sends a request through the transport under the configured deadline.
    ///
    /// Parameters arrive already shaped for the resolved dialect; id allocation
    /// and correlation belong to the `Exchange`.
    pub(super) async fn send_request(
        &self,
        method: &str,
        params: Map<String, Value>,
    ) -> Result<Value, Error> {
        self.exchange.request(method, params, self.timeout).await
    }

    /// The request `_meta` declaring this client's version and identity.
    ///
    /// Capabilities are declared per request in this revision, so elicitation
    /// appears only once a handler can actually answer it.
    pub(super) fn meta(&self) -> RequestMeta {
        let mut meta = RequestMeta::new().with_client_info(self.info.clone());
        if self.elicitation.is_some() {
            meta.client_capabilities.elicitation = Some(ElicitationCapability {
                form: Some(Map::new()),
                url: Some(Map::new()),
            });
        }
        meta
    }
}

/// Serializes parameters into the object `Request::params` expects.
pub(super) fn to_map<T: Serialize>(params: T) -> Result<Map<String, Value>, Error> {
    let value = serde_json::to_value(params)?;
    Ok(value.as_object().cloned().unwrap_or_default())
}

/// Reads a result's discriminator; an absent `resultType` means `complete`.
pub(super) fn classify_result(value: &Value) -> Result<ResultType, Error> {
    match value.get("resultType") {
        Some(found) => Ok(serde_json::from_value::<ResultType>(found.clone())?),
        None => Ok(ResultType::complete()),
    }
}

/// The failure for a server asking for input nobody can gather.
pub(super) fn no_elicitation_handler() -> Error {
    Error::Protocol {
        code: INVALID_REQUEST,
        message: "server requested input; this client has no elicitation handler".to_owned(),
        data: None,
    }
}

/// The failure for a result type this crate does not know, which must be invalid.
pub(super) fn unrecognized_result_type(name: String) -> Error {
    Error::Protocol {
        code: INVALID_REQUEST,
        message: format!("unrecognized resultType: {name}"),
        data: None,
    }
}

/// Decode methods which do not support multi-round-trip input.
pub(super) fn decode_complete<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, Error> {
    match classify_result(&value)? {
        ResultType::Complete(_) => Ok(serde_json::from_value(value)?),
        ResultType::InputRequired(_) => Err(no_elicitation_handler()),
        ResultType::Other(name) => Err(unrecognized_result_type(name)),
    }
}
