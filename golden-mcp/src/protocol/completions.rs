//! Argument autocompletion.
//!
//! `completion/complete` suggests values for a prompt or resource-template
//! argument. The request names the argument and a partial value; the reply is a
//! bounded list of suggestions ([`CompletionInfo`]) that may be paginated.

use serde::{Deserialize, Serialize};

use super::metadata::{MetaObject, RequestMeta};
use super::result::{ResultFields, ResultType};

/// The method requesting completion values for an argument.
pub const METHOD_COMPLETE: &str = "completion/complete";

/// What the completion is for.
///
/// A prompt reference names a prompt by `name`; a resource reference names a
/// URI template by `uri`. The `type` tag distinguishes them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum Reference {
    /// A prompt reference, tagged `ref/prompt`.
    #[serde(rename = "ref/prompt")]
    Prompt {
        /// The name of the prompt whose argument is being completed.
        name: String,
        /// A human-readable display name.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
    },
    /// A resource-template reference, tagged `ref/resource`.
    #[serde(rename = "ref/resource")]
    Resource {
        /// The URI template whose argument is being completed.
        uri: String,
    },
}

impl Reference {
    /// Builds a prompt reference to `name`.
    pub fn prompt(name: impl Into<String>) -> Self {
        Self::Prompt {
            name: name.into(),
            title: None,
        }
    }

    /// Builds a resource-template reference to `uri`.
    pub fn resource(uri: impl Into<String>) -> Self {
        Self::Resource { uri: uri.into() }
    }
}

/// The argument being completed and its partial value.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ArgumentInfo {
    /// The name of the argument.
    pub name: String,
    /// The partial value typed so far, which the suggestions should extend.
    pub value: String,
}

impl ArgumentInfo {
    /// Builds argument info for `name` with the partial `value`.
    pub fn new(name: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            value: value.into(),
        }
    }
}

/// Previously resolved argument values, offering context for the completion.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CompletionContext {
    /// The argument values already resolved, keyed by argument name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arguments: Option<std::collections::HashMap<String, String>>,
}

/// The parameters of `completion/complete`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CompleteParams {
    /// The request's protocol metadata. Required.
    #[serde(rename = "_meta")]
    pub meta: RequestMeta,
    /// The prompt or resource template the argument belongs to.
    #[serde(rename = "ref")]
    pub reference: Reference,
    /// The argument being completed.
    pub argument: ArgumentInfo,
    /// Context from arguments already resolved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<CompletionContext>,
}

impl CompleteParams {
    /// Builds parameters completing `argument` on `reference`.
    pub fn new(reference: Reference, argument: ArgumentInfo) -> Self {
        Self {
            meta: RequestMeta::new(),
            reference,
            argument,
            context: None,
        }
    }
}

/// The suggested values for one argument.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompletionInfo {
    /// The completion suggestions, capped by the specification at 100 values.
    pub values: Vec<String>,
    /// The total number of suggestions available, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total: Option<u32>,
    /// Whether more suggestions exist beyond `values`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub has_more: Option<bool>,
}

impl CompletionInfo {
    /// Builds a completion carrying `values` with no pagination hints.
    pub fn new(values: Vec<String>) -> Self {
        Self {
            values,
            total: None,
            has_more: None,
        }
    }
}

/// The payload of [`CompleteResult`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompleteFields {
    /// The completion suggestions.
    pub completion: CompletionInfo,
}

/// The result of `completion/complete`.
pub type CompleteResult = ResultFields<CompleteFields>;

impl CompleteResult {
    /// Builds a result carrying `completion`.
    pub fn new(completion: CompletionInfo) -> Self {
        Self {
            meta: None,
            result_type: ResultType::complete(),
            extra: MetaObject::new(),
            fields: CompleteFields { completion },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_prompt_reference_tags_its_type() {
        let reference = Reference::prompt("greet");
        let wire = serde_json::to_value(&reference).unwrap();
        assert_eq!(wire["type"], "ref/prompt");
        assert_eq!(wire["name"], "greet");
        assert_eq!(
            serde_json::from_value::<Reference>(wire).unwrap(),
            reference
        );

        let resource = Reference::resource("file:///{name}");
        let wire = serde_json::to_value(&resource).unwrap();
        assert_eq!(wire["type"], "ref/resource");
    }

    #[test]
    fn complete_params_declare_the_ref_alias() {
        let params =
            CompleteParams::new(Reference::prompt("greet"), ArgumentInfo::new("name", "Ad"));
        let wire = serde_json::to_value(&params).unwrap();
        assert!(wire.get("ref").is_some());
        assert_eq!(wire["argument"]["name"], "name");
        assert_eq!(
            serde_json::from_value::<CompleteParams>(wire).unwrap(),
            params
        );
    }

    #[test]
    fn a_completion_carries_values_and_pagination() {
        let completion = CompletionInfo {
            values: vec!["a".to_owned(), "ab".to_owned()],
            total: Some(2),
            has_more: Some(false),
        };
        let wire = serde_json::to_value(&completion).unwrap();
        assert_eq!(wire["values"], json!(["a", "ab"]));
        assert_eq!(wire["hasMore"], false);
        assert_eq!(
            serde_json::from_value::<CompletionInfo>(wire).unwrap(),
            completion
        );
    }
}
