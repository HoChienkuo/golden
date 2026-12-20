//! Shared result envelopes and result discriminators.
use super::metadata::{MetaObject, ResultMeta};
use super::pagination::CacheHint;
use serde::{Deserialize, Serialize};

/// The `resultType` marking a finished request.
pub const RESULT_TYPE_COMPLETE: &str = "complete";
/// The `resultType` marking a request that needs more input.
pub const RESULT_TYPE_INPUT_REQUIRED: &str = "input_required";

/// How a result should be read.
///
/// An open set: future versions may add types, and a client that does not know
/// one should treat the result as opaque rather than fail.
///
/// Every variant carries its wire name rather than relying on `untagged` unit
/// variants: results embed this through `#[serde(flatten)]`, which buffers
/// fields into serde's internal content representation, and a unit variant
/// loses its name there and comes back out as `null`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ResultType {
    /// The request completed and the result holds the final content.
    Complete(Complete),
    /// The request needs more input before it can complete.
    InputRequired(InputRequired),
    /// A result type this crate does not know.
    Other(String),
}

/// The payload of [`ResultType::Complete`], fixed to the string `complete`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Complete;

/// The payload of [`ResultType::InputRequired`], fixed to `input_required`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InputRequired;

impl Serialize for Complete {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(RESULT_TYPE_COMPLETE)
    }
}

impl<'de> Deserialize<'de> for Complete {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        expect_wire_name(deserializer, RESULT_TYPE_COMPLETE).map(|()| Self)
    }
}

impl Serialize for InputRequired {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(RESULT_TYPE_INPUT_REQUIRED)
    }
}

impl<'de> Deserialize<'de> for InputRequired {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        expect_wire_name(deserializer, RESULT_TYPE_INPUT_REQUIRED).map(|()| Self)
    }
}

/// Accepts only `expected`, so an untagged enum can try its next variant.
fn expect_wire_name<'de, D>(deserializer: D, expected: &str) -> Result<(), D::Error>
where
    D: serde::Deserializer<'de>,
{
    let name = String::deserialize(deserializer)?;
    if name == expected {
        Ok(())
    } else {
        Err(serde::de::Error::custom(format!(
            "expected result type `{expected}`, got `{name}`"
        )))
    }
}

/// Fields common to every result.
///
/// A result is an open object, so [`extra`](Self::extra) keeps fields this crate
/// does not model instead of dropping them.
///
/// Embed this with `#[serde(flatten)]` and keep every other field of the
/// enclosing result *inside* this type. Two flattened levels do not work: the
/// inner catch-all also receives the outer struct's named fields, so a sibling
/// like `ttlMs` would be swallowed into `extra` and written back twice.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResultFields<F = NoFields> {
    /// The result's metadata.
    #[serde(default, rename = "_meta", skip_serializing_if = "Option::is_none")]
    pub meta: Option<ResultMeta>,
    /// How to read this result. Servers of this version always send it; a
    /// result from an older server omits it and must be read as `complete`.
    #[serde(default = "ResultType::complete")]
    pub result_type: ResultType,
    /// The result's own fields, flattened beside the common ones.
    #[serde(flatten)]
    pub fields: F,
    /// Fields this crate does not model, preserved verbatim.
    #[serde(flatten)]
    pub extra: MetaObject,
}

/// The payload of a result with no fields beyond the common ones.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoFields;

/// A result reporting success with no data of its own.
pub type EmptyResult = ResultFields<NoFields>;

/// A result carrying a cache hint, with no payload of its own.
pub type CacheableResult = ResultFields<CacheHint>;

impl ResultType {
    /// The `complete` result type.
    pub fn complete() -> Self {
        Self::Complete(Complete)
    }

    /// The `input_required` result type.
    pub fn input_required() -> Self {
        Self::InputRequired(InputRequired)
    }
}

impl Default for ResultFields {
    fn default() -> Self {
        Self {
            meta: None,
            result_type: ResultType::complete(),
            fields: NoFields,
            extra: MetaObject::new(),
        }
    }
}
