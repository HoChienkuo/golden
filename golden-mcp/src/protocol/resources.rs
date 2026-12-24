//! Resource listings and reads.
//!
//! A resource is server-provided content addressed by URI: a file, a row of a
//! table, anything a client may read on demand. [`Resource`] describes one, and
//! [`ResourceContents`] carries its bytes. A server that also accepts
//! `resources/templates/list` offers URI templates for resources it can build
//! on the fly.
//!
//! Both listings are paginated and carry cache hints like `tools/list`. Reading
//! a single resource is a plain request/response; a subscription to updates is a
//! `subscriptions/listen` stream with `resourceSubscriptions` set.

use serde::{Deserialize, Serialize};

use super::content::Annotations;
use super::metadata::{MetaObject, RequestMeta};
use super::pagination::{CacheHint, CacheScope, default_cache_scope, deserialize_ttl};
use super::result::{ResultFields, ResultType};

/// The method listing the resources a server offers.
pub const METHOD_LIST_RESOURCES: &str = "resources/list";
/// The method listing URI templates for resources a server can build.
pub const METHOD_LIST_RESOURCE_TEMPLATES: &str = "resources/templates/list";
/// The method reading one resource.
pub const METHOD_READ_RESOURCE: &str = "resources/read";

/// A resource a client may read, as advertised by `resources/list`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Resource {
    /// The URI identifying this resource, such as `file:///path/to/file`.
    pub uri: String,
    /// The programmatic name of the resource.
    pub name: String,
    /// A human-readable display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// What this resource represents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The resource's MIME type, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    /// The size of the raw content in bytes, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    /// Hints about how the client should use this resource.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotations: Option<Annotations>,
    /// Application-defined metadata.
    #[serde(default, rename = "_meta", skip_serializing_if = "Option::is_none")]
    pub meta: Option<MetaObject>,
}

impl Resource {
    /// Builds a resource from its URI and name, with nothing else set.
    pub fn new(uri: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            uri: uri.into(),
            name: name.into(),
            title: None,
            description: None,
            mime_type: None,
            size: None,
            annotations: None,
            meta: None,
        }
    }
}

/// A URI template for resources a server builds on demand.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceTemplate {
    /// The RFC 6570 URI template.
    pub uri_template: String,
    /// The programmatic name of the template.
    pub name: String,
    /// A human-readable display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// What this template is for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The MIME type for resources matching this template, when uniform.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    /// Hints about how the client should use resources from this template.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotations: Option<Annotations>,
    /// Application-defined metadata.
    #[serde(default, rename = "_meta", skip_serializing_if = "Option::is_none")]
    pub meta: Option<MetaObject>,
}

impl ResourceTemplate {
    /// Builds a template from its URI template and name.
    pub fn new(uri_template: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            uri_template: uri_template.into(),
            name: name.into(),
            title: None,
            description: None,
            mime_type: None,
            annotations: None,
            meta: None,
        }
    }
}

/// The payload of [`ListResourcesResult`], including its cache hint.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListResourcesFields {
    /// How many milliseconds this listing stays fresh.
    #[serde(default, deserialize_with = "deserialize_ttl")]
    pub ttl_ms: u64,
    /// Who may cache this listing.
    #[serde(default = "default_cache_scope")]
    pub cache_scope: CacheScope,
    /// The resources on this page.
    pub resources: Vec<Resource>,
    /// Present when more pages follow.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// The result of `resources/list`.
pub type ListResourcesResult = ResultFields<ListResourcesFields>;

impl ListResourcesResult {
    /// Builds a page of `resources` under `hint`, with no further pages.
    pub fn new(resources: Vec<Resource>, hint: CacheHint) -> Self {
        Self {
            meta: None,
            result_type: ResultType::complete(),
            extra: MetaObject::new(),
            fields: ListResourcesFields {
                ttl_ms: hint.ttl_ms,
                cache_scope: hint.cache_scope,
                resources,
                next_cursor: None,
            },
        }
    }
}

/// The payload of [`ListResourceTemplatesResult`], including its cache hint.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListResourceTemplatesFields {
    /// How many milliseconds this listing stays fresh.
    #[serde(default, deserialize_with = "deserialize_ttl")]
    pub ttl_ms: u64,
    /// Who may cache this listing.
    #[serde(default = "default_cache_scope")]
    pub cache_scope: CacheScope,
    /// The templates on this page.
    pub resource_templates: Vec<ResourceTemplate>,
    /// Present when more pages follow.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// The result of `resources/templates/list`.
pub type ListResourceTemplatesResult = ResultFields<ListResourceTemplatesFields>;

impl ListResourceTemplatesResult {
    /// Builds a page of `resource_templates` under `hint`, with no further pages.
    pub fn new(resource_templates: Vec<ResourceTemplate>, hint: CacheHint) -> Self {
        Self {
            meta: None,
            result_type: ResultType::complete(),
            extra: MetaObject::new(),
            fields: ListResourceTemplatesFields {
                ttl_ms: hint.ttl_ms,
                cache_scope: hint.cache_scope,
                resource_templates,
                next_cursor: None,
            },
        }
    }
}

/// The parameters of `resources/read`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReadResourceParams {
    /// The request's protocol metadata. Required.
    #[serde(rename = "_meta")]
    pub meta: RequestMeta,
    /// The URI of the resource to read.
    pub uri: String,
}

impl ReadResourceParams {
    /// Builds parameters reading `uri`.
    pub fn new(uri: impl Into<String>) -> Self {
        Self {
            meta: RequestMeta::new(),
            uri: uri.into(),
        }
    }
}

/// The contents returned for one URI.
///
/// Text and binary content are distinct shapes (`text` versus `blob`), both
/// tagged by their `uri`. This enum is untagged: it tries `Text` first, so a
/// `blob`-bearing object decodes as `Blob`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ResourceContents {
    /// UTF-8 text content.
    Text {
        /// The URI this content belongs to.
        uri: String,
        /// The MIME type, when known.
        #[serde(
            default,
            rename = "mimeType",
            alias = "mime_type",
            skip_serializing_if = "Option::is_none"
        )]
        mime_type: Option<String>,
        /// The text content.
        text: String,
        /// Application-defined metadata.
        #[serde(default, rename = "_meta", skip_serializing_if = "Option::is_none")]
        meta: Option<MetaObject>,
    },
    /// Base64-encoded binary content.
    Blob {
        /// The URI this content belongs to.
        uri: String,
        /// The MIME type, when known.
        #[serde(
            default,
            rename = "mimeType",
            alias = "mime_type",
            skip_serializing_if = "Option::is_none"
        )]
        mime_type: Option<String>,
        /// The base64-encoded bytes.
        blob: String,
        /// Application-defined metadata.
        #[serde(default, rename = "_meta", skip_serializing_if = "Option::is_none")]
        meta: Option<MetaObject>,
    },
}

impl ResourceContents {
    /// Builds text content for `uri`.
    pub fn text(uri: impl Into<String>, text: impl Into<String>) -> Self {
        Self::Text {
            uri: uri.into(),
            mime_type: None,
            text: text.into(),
            meta: None,
        }
    }

    /// The URI this content belongs to.
    pub fn uri(&self) -> &str {
        match self {
            Self::Text { uri, .. } | Self::Blob { uri, .. } => uri,
        }
    }
}

/// The payload of [`ReadResourceResult`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadResourceFields {
    /// The contents of the resource, which may be several blocks.
    pub contents: Vec<ResourceContents>,
}

/// The result of `resources/read`.
pub type ReadResourceResult = ResultFields<ReadResourceFields>;

impl ReadResourceResult {
    /// Builds a read result carrying `contents`.
    pub fn new(contents: Vec<ResourceContents>) -> Self {
        Self {
            meta: None,
            result_type: ResultType::complete(),
            extra: MetaObject::new(),
            fields: ReadResourceFields { contents },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_resource_round_trips_with_camel_case_fields() {
        let resource = Resource {
            uri: "file:///a".to_owned(),
            name: "a".to_owned(),
            title: None,
            description: Some("desc".to_owned()),
            mime_type: Some("text/plain".to_owned()),
            size: Some(10),
            annotations: None,
            meta: None,
        };
        let wire = serde_json::to_value(&resource).unwrap();
        assert_eq!(wire["mimeType"], "text/plain");
        assert_eq!(serde_json::from_value::<Resource>(wire).unwrap(), resource);
    }

    #[test]
    fn text_and_blob_contents_decode_by_shape() {
        let text: ResourceContents = serde_json::from_value(json!({
            "uri": "file:///a", "mimeType": "text/plain", "text": "hi"
        }))
        .unwrap();
        assert!(matches!(
            &text,
            ResourceContents::Text { uri, mime_type, text, .. }
            if uri == "file:///a" && mime_type.as_deref() == Some("text/plain") && text == "hi"
        ));

        let blob: ResourceContents = serde_json::from_value(json!({
            "uri": "file:///b", "blob": "AQ=="
        }))
        .unwrap();
        assert!(matches!(blob, ResourceContents::Blob { .. }));
        assert_eq!(blob.uri(), "file:///b");
    }
}
