//! Content blocks and audience annotations.
use super::metadata::MetaObject;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One block of unstructured content in a tool result.
///
/// Blocks this crate does not consume are kept as raw JSON so a peer's richer
/// content survives a round trip instead of being dropped.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum ContentBlock {
    /// Text provided to or from a model.
    Text {
        /// The text.
        text: String,
        /// Hints about who should see this block and how important it is.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        annotations: Option<Annotations>,
        /// Application-defined metadata.
        #[serde(default, rename = "_meta", skip_serializing_if = "Option::is_none")]
        meta: Option<MetaObject>,
    },
    /// A base64-encoded image.
    Image {
        /// The base64-encoded image data.
        data: String,
        /// The image's MIME type.
        #[serde(alias = "mime_type")]
        mime_type: String,
        /// Hints about who should see this block and how important it is.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        annotations: Option<Annotations>,
        /// Application-defined metadata.
        #[serde(default, rename = "_meta", skip_serializing_if = "Option::is_none")]
        meta: Option<MetaObject>,
    },
    /// A base64-encoded audio clip.
    Audio {
        /// The base64-encoded audio data.
        data: String,
        /// The audio's MIME type.
        #[serde(alias = "mime_type")]
        mime_type: String,
        /// Hints about who should see this block and how important it is.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        annotations: Option<Annotations>,
        /// Application-defined metadata.
        #[serde(default, rename = "_meta", skip_serializing_if = "Option::is_none")]
        meta: Option<MetaObject>,
    },
    /// A link to a resource the server can read, tagged `resource_link`.
    ///
    /// The payload is flattened so it sits beside the `type` tag, where MCP
    /// puts it; a plain newtype variant would nest it under the variant name.
    ResourceLink {
        /// The resource description, kept as raw JSON.
        #[serde(flatten)]
        resource: Value,
    },
    /// A resource embedded in the result, tagged `resource`.
    #[serde(rename = "resource")]
    EmbeddedResource {
        /// The embedded resource, kept as raw JSON.
        #[serde(flatten)]
        resource: Value,
    },
    /// Any other block type, preserved verbatim.
    #[serde(untagged)]
    Other(Value),
}

impl ContentBlock {
    /// Builds a text block with no annotations.
    pub fn text(text: impl Into<String>) -> Self {
        Self::Text {
            text: text.into(),
            annotations: None,
            meta: None,
        }
    }

    /// Returns this block's text, or `None` for non-text content.
    pub fn as_text(&self) -> Option<&str> {
        match self {
            Self::Text { text, .. } => Some(text),
            _ => None,
        }
    }
}

/// Hints about how a piece of content should be used or displayed.
///
/// For hints about tool behavior, see [`ToolAnnotations`](crate::protocol::types::ToolAnnotations).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Annotations {
    /// Who the content is for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audience: Option<Vec<Role>>,
    /// Importance from `0` (entirely optional) to `1` (effectively required).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<f64>,
    /// When the content last changed, as an ISO 8601 string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_modified: Option<String>,
}

/// The sender or recipient of a piece of content.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// The user.
    User,
    /// The assistant.
    Assistant,
}
