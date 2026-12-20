//! The multi round-trip flow: a request that needs more input before finishing.
//!
//! Instead of holding a connection open while a server asks the client for
//! something, the server answers with `resultType: "input_required"` and a set
//! of [`InputRequests`]. The client fulfils them, then retries the original
//! request carrying [`InputResponses`] and the opaque `requestState`.
//!
//! This keeps every exchange a plain request/response pair, which is what makes
//! the protocol stateless. Only elicitation is modeled concretely: sampling and
//! roots were deprecated in [`PROTOCOL_VERSION`](super::PROTOCOL_VERSION), so
//! their payloads stay raw JSON under [`InputRequest::Other`].

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::types::{MetaObject, ResultType};

/// The method a server uses to ask the user for input.
pub const METHOD_ELICIT: &str = "elicitation/create";

/// A map of server-initiated requests, keyed by server-assigned identifiers.
///
/// A `BTreeMap` rather than `serde_json::Map`, which only holds `Value`. The
/// ordering also makes an encoded request deterministic.
pub type InputRequests = BTreeMap<String, InputRequest>;

/// A map of client answers, keyed by the same identifiers as [`InputRequests`].
pub type InputResponses = BTreeMap<String, InputResponse>;

/// One request the server needs answered before it can finish.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "method", rename_all = "snake_case")]
pub enum InputRequest {
    /// Ask the user for input through a form or a URL.
    #[serde(rename = "elicitation/create")]
    Elicit {
        /// The elicitation's parameters.
        params: ElicitParams,
    },
    /// A request this crate does not model, kept verbatim.
    #[serde(untagged)]
    Other(Value),
}

/// One client answer to an [`InputRequest`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum InputResponse {
    /// The user's answer to an elicitation.
    Elicit(ElicitResult),
    /// An answer this crate does not model, kept verbatim.
    Other(Value),
}

/// The parameters of `elicitation/create`, in either mode.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "lowercase")]
pub enum ElicitParams {
    /// Render a form built from `requested_schema`.
    Form {
        /// What to tell the user about the information being requested.
        message: String,
        /// A flat object schema of primitive fields; nesting is not allowed.
        #[serde(rename = "requestedSchema", alias = "requested_schema")]
        requested_schema: Value,
    },
    /// Send the user to a URL, for input too sensitive to pass through the client.
    Url {
        /// Why the interaction is needed.
        message: String,
        /// Where the user should go.
        url: String,
    },
}

impl ElicitParams {
    /// Builds a form asking `message` and collecting `schema`.
    pub fn form(message: impl Into<String>, schema: Value) -> Self {
        Self::Form {
            message: message.into(),
            requested_schema: schema,
        }
    }

    /// Builds a URL-mode request pointing at `url`.
    pub fn url(message: impl Into<String>, url: impl Into<String>) -> Self {
        Self::Url {
            message: message.into(),
            url: url.into(),
        }
    }
}

/// What the user did with an elicitation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ElicitAction {
    /// Submitted the form or confirmed the action.
    Accept,
    /// Explicitly declined.
    Decline,
    /// Dismissed without choosing.
    Cancel,
}

/// The client's answer to an elicitation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ElicitResult {
    /// What the user chose to do.
    pub action: ElicitAction,
    /// The submitted values, present only for an accepted form.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<Map<String, Value>>,
}

impl ElicitResult {
    /// An accepted form carrying `content`.
    pub fn accept(content: Map<String, Value>) -> Self {
        Self {
            action: ElicitAction::Accept,
            content: Some(content),
        }
    }

    /// A decline, with no content.
    pub fn decline() -> Self {
        Self {
            action: ElicitAction::Decline,
            content: None,
        }
    }

    /// A dismissal, with no content.
    pub fn cancel() -> Self {
        Self {
            action: ElicitAction::Cancel,
            content: None,
        }
    }
}

/// The result telling a client to gather input and retry.
///
/// At least one of `input_requests` or `request_state` must be present; use
/// [`new`](Self::new) or [`shedding`](Self::shedding) rather than building an
/// empty one.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InputRequiredResult {
    /// The result's metadata.
    #[serde(default, rename = "_meta", skip_serializing_if = "Option::is_none")]
    pub meta: Option<super::types::ResultMeta>,
    /// Always `input_required` for this result.
    #[serde(default = "ResultType::input_required")]
    pub result_type: ResultType,
    /// Requests the client must fulfil before retrying.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_requests: Option<InputRequests>,
    /// State to pass back on the retry. Opaque to the client: it must not
    /// interpret or modify it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_state: Option<String>,
    /// Fields this crate does not model, preserved verbatim.
    #[serde(flatten)]
    pub extra: MetaObject,
}

impl InputRequiredResult {
    /// Asks the client to fulfil `requests`, carrying `state` back on the retry.
    pub fn new(requests: InputRequests, state: Option<String>) -> Self {
        Self {
            meta: None,
            result_type: ResultType::input_required(),
            input_requests: Some(requests),
            request_state: state,
            extra: MetaObject::new(),
        }
    }

    /// Defers the request with only `state`, asking for no input.
    ///
    /// The load-shedding case: the client retries later with the same state.
    pub fn shedding(state: impl Into<String>) -> Self {
        Self {
            meta: None,
            result_type: ResultType::input_required(),
            input_requests: None,
            request_state: Some(state.into()),
            extra: MetaObject::new(),
        }
    }
}

/// The fields a retry carries back to the server.
///
/// Mixed into request parameters such as
/// [`CallToolParams`](super::types::CallToolParams). Both are absent on a first
/// attempt.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InputResponseFields {
    /// Answers keyed by the identifiers from the server's `inputRequests`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_responses: Option<InputResponses>,
    /// The opaque state the server handed out, returned unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_state: Option<String>,
}

impl InputResponseFields {
    /// Whether this is a first attempt rather than a retry.
    pub fn is_empty(&self) -> bool {
        self.input_responses.is_none() && self.request_state.is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::types::{CallToolParams, CallToolResult, PROTOCOL_VERSION};
    use serde_json::json;

    #[test]
    fn a_form_elicitation_is_tagged_by_its_method() {
        let request = InputRequest::Elicit {
            params: ElicitParams::form(
                "Which city?",
                json!({ "type": "object", "properties": { "city": { "type": "string" } } }),
            ),
        };
        let wire = serde_json::to_value(&request).unwrap();
        assert_eq!(wire["method"], METHOD_ELICIT);
        assert_eq!(wire["params"]["mode"], "form");
        assert_eq!(wire["params"]["requestedSchema"]["type"], "object");
        assert!(wire["params"].get("requested_schema").is_none());
        assert_eq!(wire["params"]["message"], "Which city?");
        assert_eq!(
            serde_json::from_value::<InputRequest>(wire).unwrap(),
            request
        );
    }

    #[test]
    fn url_mode_carries_the_url_and_no_schema() {
        let request = InputRequest::Elicit {
            params: ElicitParams::url("Sign in to continue", "https://example.com/login"),
        };
        let wire = serde_json::to_value(&request).unwrap();
        assert_eq!(wire["params"]["mode"], "url");
        assert_eq!(wire["params"]["url"], "https://example.com/login");
        assert!(wire["params"].get("requestedSchema").is_none());
        assert_eq!(
            serde_json::from_value::<InputRequest>(wire).unwrap(),
            request
        );
    }

    #[test]
    fn an_unknown_input_request_is_preserved() {
        // Sampling is deprecated but a peer may still send it.
        let wire = json!({
            "method": "sampling/createMessage",
            "params": { "maxTokens": 100 }
        });
        let request: InputRequest = serde_json::from_value(wire.clone()).unwrap();
        assert!(matches!(request, InputRequest::Other(_)));
        assert_eq!(serde_json::to_value(&request).unwrap(), wire);
    }

    #[test]
    fn an_accepted_form_carries_content_but_a_decline_does_not() {
        let mut content = Map::new();
        content.insert("city".to_owned(), json!("Paris"));
        let accepted = ElicitResult::accept(content);
        let wire = serde_json::to_value(&accepted).unwrap();
        assert_eq!(wire["action"], "accept");
        assert_eq!(wire["content"]["city"], "Paris");

        for rejected in [ElicitResult::decline(), ElicitResult::cancel()] {
            let wire = serde_json::to_value(&rejected).unwrap();
            assert!(wire.get("content").is_none());
            assert_eq!(
                serde_json::from_value::<ElicitResult>(wire).unwrap(),
                rejected
            );
        }
    }

    #[test]
    fn an_input_required_result_asks_for_input_and_keeps_state() {
        let mut requests = InputRequests::new();
        requests.insert(
            "ask-1".to_owned(),
            InputRequest::Elicit {
                params: ElicitParams::form("Which city?", json!({ "type": "object" })),
            },
        );
        let result = InputRequiredResult::new(requests, Some("blob".to_owned()));
        let wire = serde_json::to_value(&result).unwrap();
        assert_eq!(wire["resultType"], "input_required");
        assert_eq!(wire["inputRequests"]["ask-1"]["method"], METHOD_ELICIT);
        assert_eq!(wire["requestState"], "blob");
        assert_eq!(
            serde_json::from_value::<InputRequiredResult>(wire).unwrap(),
            result
        );
    }

    #[test]
    fn load_shedding_carries_state_without_requests() {
        let result = InputRequiredResult::shedding("later");
        let wire = serde_json::to_value(&result).unwrap();
        assert_eq!(wire["resultType"], "input_required");
        assert!(wire.get("inputRequests").is_none());
        assert_eq!(wire["requestState"], "later");
        assert_eq!(
            serde_json::from_value::<InputRequiredResult>(wire).unwrap(),
            result
        );
    }

    /// A `tools/call` response is either a call result or an input request, and
    /// `resultType` is what tells them apart.
    #[test]
    fn a_call_response_is_discriminated_by_result_type() {
        let shed = InputRequiredResult::shedding("retry-me");
        let wire = serde_json::to_value(&shed).unwrap();

        let result_type: ResultType = serde_json::from_value(wire["resultType"].clone()).unwrap();
        assert_eq!(result_type, ResultType::input_required());

        match result_type {
            ResultType::InputRequired(_) => {
                let parsed: InputRequiredResult = serde_json::from_value(wire).unwrap();
                assert_eq!(parsed, shed);
            }
            other => panic!("expected input_required, got {other:?}"),
        }

        // The same discriminator routes a finished call to its own type.
        let done = serde_json::to_value(CallToolResult::text("sunny")).unwrap();
        let result_type: ResultType = serde_json::from_value(done["resultType"].clone()).unwrap();
        assert_eq!(result_type, ResultType::complete());
    }

    #[test]
    fn a_retry_returns_the_answers_and_the_state() {
        let mut answers = InputResponses::new();
        answers.insert(
            "ask-1".to_owned(),
            InputResponse::Elicit(ElicitResult::decline()),
        );
        let mut params = CallToolParams::without_arguments("book_flight");
        params.retry = InputResponseFields {
            input_responses: Some(answers),
            request_state: Some("blob".to_owned()),
        };

        let wire = serde_json::to_value(&params).unwrap();
        assert_eq!(wire["requestState"], "blob");
        assert_eq!(wire["inputResponses"]["ask-1"]["action"], "decline");
        assert_eq!(
            wire["_meta"]["io.modelcontextprotocol/protocolVersion"],
            PROTOCOL_VERSION
        );
        assert_eq!(
            serde_json::from_value::<CallToolParams>(wire).unwrap(),
            params
        );
    }

    #[test]
    fn a_first_attempt_omits_both_retry_fields() {
        let params = CallToolParams::without_arguments("ping");
        assert!(params.retry.is_empty());
        let wire = serde_json::to_value(&params).unwrap();
        assert!(wire.get("inputResponses").is_none());
        assert!(wire.get("requestState").is_none());
    }

    #[test]
    fn an_unmodelled_answer_is_preserved() {
        let answer = InputResponse::Other(json!({ "model": "x", "role": "assistant" }));
        let wire = serde_json::to_value(&answer).unwrap();
        assert_eq!(wire["model"], "x");
        assert_eq!(
            serde_json::from_value::<InputResponse>(wire).unwrap(),
            answer
        );
    }
}
