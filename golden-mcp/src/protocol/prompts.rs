//! Prompt templates.
//!
//! A prompt is a server-provided template that a client can instantiate with
//! arguments to obtain a list of messages. [`Prompt`] describes one and its
//! [`PromptArgument`]s; `prompts/get` returns the rendered [`PromptMessage`]s.
//!
//! Like resources, the listing is paginated and cacheable, and prompt list
//! changes travel on a `subscriptions/listen` stream.

use serde::{Deserialize, Serialize};

use super::content::{ContentBlock, Role};
use super::metadata::{MetaObject, RequestMeta};
use super::pagination::{CacheHint, CacheScope, default_cache_scope, deserialize_ttl};
use super::result::{ResultFields, ResultType};
use serde_json::{Map, Value};

/// The method listing the prompt templates a server offers.
pub const METHOD_LIST_PROMPTS: &str = "prompts/list";
/// The method instantiating one prompt with arguments.
pub const METHOD_GET_PROMPT: &str = "prompts/get";

/// A prompt template a client may instantiate.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Prompt {
    /// The programmatic name of the prompt.
    pub name: String,
    /// A human-readable display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// What this prompt is for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The arguments this prompt accepts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arguments: Option<Vec<PromptArgument>>,
    /// Application-defined metadata.
    #[serde(default, rename = "_meta", skip_serializing_if = "Option::is_none")]
    pub meta: Option<MetaObject>,
}

impl Prompt {
    /// Builds a prompt named `name` with no description or arguments.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            title: None,
            description: None,
            arguments: None,
            meta: None,
        }
    }
}

/// One argument a [`Prompt`] accepts.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptArgument {
    /// The name the caller passes.
    pub name: String,
    /// A human-readable display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// What this argument means.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Whether the argument must be supplied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required: Option<bool>,
}

impl PromptArgument {
    /// Builds an argument named `name`.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            title: None,
            description: None,
            required: None,
        }
    }
}

/// The payload of [`ListPromptsResult`], including its cache hint.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListPromptsFields {
    /// How many milliseconds this listing stays fresh.
    #[serde(default, deserialize_with = "deserialize_ttl")]
    pub ttl_ms: u64,
    /// Who may cache this listing.
    #[serde(default = "default_cache_scope")]
    pub cache_scope: CacheScope,
    /// The prompts on this page.
    pub prompts: Vec<Prompt>,
    /// Present when more pages follow.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// The result of `prompts/list`.
pub type ListPromptsResult = ResultFields<ListPromptsFields>;

impl ListPromptsResult {
    /// Builds a page of `prompts` under `hint`, with no further pages.
    pub fn new(prompts: Vec<Prompt>, hint: CacheHint) -> Self {
        Self {
            meta: None,
            result_type: ResultType::complete(),
            extra: MetaObject::new(),
            fields: ListPromptsFields {
                ttl_ms: hint.ttl_ms,
                cache_scope: hint.cache_scope,
                prompts,
                next_cursor: None,
            },
        }
    }
}

/// The parameters of `prompts/get`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GetPromptParams {
    /// The request's protocol metadata. Required.
    #[serde(rename = "_meta")]
    pub meta: RequestMeta,
    /// The name of the prompt to instantiate.
    pub name: String,
    /// The prompt's arguments, when it takes any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arguments: Option<Map<String, Value>>,
}

impl GetPromptParams {
    /// Builds parameters fetching `name` with no arguments.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            meta: RequestMeta::new(),
            name: name.into(),
            arguments: None,
        }
    }

    /// Supplies the prompt's arguments.
    pub fn with_arguments(mut self, arguments: Map<String, Value>) -> Self {
        self.arguments = Some(arguments);
        self
    }
}

/// One message in an instantiated prompt.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PromptMessage {
    /// Who the message is from.
    pub role: Role,
    /// The message content.
    pub content: ContentBlock,
}

impl PromptMessage {
    /// Builds a message from `role` and `content`.
    pub fn new(role: Role, content: ContentBlock) -> Self {
        Self { role, content }
    }

    /// Builds a text message from `role`.
    pub fn text(role: Role, text: impl Into<String>) -> Self {
        Self {
            role,
            content: ContentBlock::text(text),
        }
    }
}

/// The payload of [`GetPromptResult`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetPromptFields {
    /// What this prompt is for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The instantiated messages.
    pub messages: Vec<PromptMessage>,
}

/// The result of `prompts/get`.
pub type GetPromptResult = ResultFields<GetPromptFields>;

impl GetPromptResult {
    /// Builds a result from the instantiated messages.
    pub fn new(messages: Vec<PromptMessage>) -> Self {
        Self {
            meta: None,
            result_type: ResultType::complete(),
            extra: MetaObject::new(),
            fields: GetPromptFields {
                description: None,
                messages,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_prompt_and_its_arguments_round_trip() {
        let mut prompt = Prompt::new("greet");
        prompt.arguments = Some(vec![PromptArgument {
            name: "name".to_owned(),
            title: None,
            description: None,
            required: Some(true),
        }]);
        let wire = serde_json::to_value(&prompt).unwrap();
        assert_eq!(wire["name"], "greet");
        assert_eq!(wire["arguments"][0]["required"], true);
        assert_eq!(serde_json::from_value::<Prompt>(wire).unwrap(), prompt);
    }

    #[test]
    fn a_get_prompt_result_round_trips() {
        let result = GetPromptResult::new(vec![PromptMessage::text(Role::User, "hi")]);
        let wire = serde_json::to_value(&result).unwrap();
        assert_eq!(wire["messages"][0]["role"], "user");
        assert_eq!(wire["messages"][0]["content"]["type"], "text");
        assert_eq!(
            serde_json::from_value::<GetPromptResult>(wire).unwrap(),
            result
        );
    }
}
