//! Client access to resources, prompts and argument completion.
//!
//! [`Client::resources`], [`Client::prompts`] and [`Client::complete`] issue the
//! corresponding requests against a stateless server. Listings follow
//! `nextCursor` across pages, exactly as [`Client::tools`](super::Client::tools)
//! does, and a [`RemoteResource`] wraps one resource as a kernel `Tool` so an
//! agent can read it like any local tool.
//!
//! These surfaces are stateless-only: the legacy revision has no
//! `resources/list`, `prompts/list` or `completion/complete`, so calling them
//! there is an error.

use std::collections::HashSet;
use std::sync::Arc;

use serde_json::{Map, Value};

use super::Client;
use super::request::{decode_complete, to_map};
use crate::Error;
use crate::async_trait;
use crate::protocol::jsonrpc::METHOD_NOT_FOUND;
use crate::protocol::types::{
    CompleteParams, CompleteResult, CompletionInfo, GetPromptParams, GetPromptResult,
    ListPromptsResult, ListResourceTemplatesResult, ListResourcesResult, METHOD_COMPLETE,
    METHOD_GET_PROMPT, METHOD_LIST_PROMPTS, METHOD_LIST_RESOURCE_TEMPLATES, METHOD_LIST_RESOURCES,
    METHOD_READ_RESOURCE, PaginatedParams, Prompt, ReadResourceParams, ReadResourceResult,
    Resource, ResourceContents, ResourceTemplate,
};
use crate::tool::{Tool, ToolError, ToolSpec};

/// The listing limits mirror [`Client::tools`](super::Client::tools): at most
/// 1,024 pages and 65,536 items, so a misbehaving server cannot loop forever.
const MAX_PAGES: usize = 1024;
const MAX_ITEMS: usize = 65_536;

impl Client {
    /// Lists every resource the server offers, following `nextCursor`.
    ///
    /// Each becomes a [`RemoteResource`] that can be read on demand; the raw
    /// [`Resource`] descriptions are available on each handle. Stateless-only:
    /// the legacy revision has no `resources/list`, so this errors there.
    pub async fn resources(self: &Arc<Self>) -> Result<Vec<Resource>, Error> {
        if self.resolved().await?.legacy {
            return Err(legacy_only("resources/list"));
        }
        let mut resources = Vec::new();
        let mut cursor = None;
        let mut seen = HashSet::new();
        let mut remaining = MAX_ITEMS;
        for _ in 0..MAX_PAGES {
            let mut params = PaginatedParams::new();
            params.meta = self.meta();
            params.cursor = cursor.clone();
            let value = self
                .send_request(METHOD_LIST_RESOURCES, to_map(params)?)
                .await?;
            let page: ListResourcesResult = decode_complete(value)?;
            remaining = remaining
                .checked_sub(page.fields.resources.len())
                .ok_or(Error::Pagination("too many resources"))?;
            resources.extend(page.fields.resources);
            match page.fields.next_cursor {
                Some(next) => {
                    if !seen.insert(next.clone()) {
                        return Err(Error::Pagination("repeated cursor"));
                    }
                    cursor = Some(next);
                }
                None => return Ok(resources),
            }
        }
        Err(Error::Pagination("too many pages"))
    }

    /// Lists every resource template the server offers, following `nextCursor`.
    pub async fn resource_templates(&self) -> Result<Vec<ResourceTemplate>, Error> {
        if self.resolved().await?.legacy {
            return Err(legacy_only("resources/templates/list"));
        }
        let mut templates = Vec::new();
        let mut cursor = None;
        let mut seen = HashSet::new();
        let mut remaining = MAX_ITEMS;
        for _ in 0..MAX_PAGES {
            let mut params = PaginatedParams::new();
            params.meta = self.meta();
            params.cursor = cursor.clone();
            let value = self
                .send_request(METHOD_LIST_RESOURCE_TEMPLATES, to_map(params)?)
                .await?;
            let page: ListResourceTemplatesResult = decode_complete(value)?;
            remaining = remaining
                .checked_sub(page.fields.resource_templates.len())
                .ok_or(Error::Pagination("too many resource templates"))?;
            templates.extend(page.fields.resource_templates);
            match page.fields.next_cursor {
                Some(next) => {
                    if !seen.insert(next.clone()) {
                        return Err(Error::Pagination("repeated cursor"));
                    }
                    cursor = Some(next);
                }
                None => return Ok(templates),
            }
        }
        Err(Error::Pagination("too many pages"))
    }

    /// Reads the resource at `uri`.
    pub async fn read_resource(&self, uri: &str) -> Result<ReadResourceResult, Error> {
        if self.resolved().await?.legacy {
            return Err(legacy_only("resources/read"));
        }
        let mut params = ReadResourceParams::new(uri);
        params.meta = self.meta();
        let value = self
            .send_request(METHOD_READ_RESOURCE, to_map(params)?)
            .await?;
        decode_complete(value)
    }

    /// Lists every prompt template the server offers, following `nextCursor`.
    pub async fn prompts(&self) -> Result<Vec<Prompt>, Error> {
        if self.resolved().await?.legacy {
            return Err(legacy_only("prompts/list"));
        }
        let mut prompts = Vec::new();
        let mut cursor = None;
        let mut seen = HashSet::new();
        let mut remaining = MAX_ITEMS;
        for _ in 0..MAX_PAGES {
            let mut params = PaginatedParams::new();
            params.meta = self.meta();
            params.cursor = cursor.clone();
            let value = self
                .send_request(METHOD_LIST_PROMPTS, to_map(params)?)
                .await?;
            let page: ListPromptsResult = decode_complete(value)?;
            remaining = remaining
                .checked_sub(page.fields.prompts.len())
                .ok_or(Error::Pagination("too many prompts"))?;
            prompts.extend(page.fields.prompts);
            match page.fields.next_cursor {
                Some(next) => {
                    if !seen.insert(next.clone()) {
                        return Err(Error::Pagination("repeated cursor"));
                    }
                    cursor = Some(next);
                }
                None => return Ok(prompts),
            }
        }
        Err(Error::Pagination("too many pages"))
    }

    /// Instantiates the prompt `name` with the given arguments.
    pub async fn get_prompt(
        &self,
        name: &str,
        arguments: Map<String, Value>,
    ) -> Result<GetPromptResult, Error> {
        if self.resolved().await?.legacy {
            return Err(legacy_only("prompts/get"));
        }
        let mut params = GetPromptParams::new(name);
        params.meta = self.meta();
        params.arguments = Some(arguments);
        let value = self
            .send_request(METHOD_GET_PROMPT, to_map(params)?)
            .await?;
        decode_complete(value)
    }

    /// Asks for completion suggestions for a prompt or resource-template argument.
    pub async fn complete(&self, mut params: CompleteParams) -> Result<CompletionInfo, Error> {
        if self.resolved().await?.legacy {
            return Err(legacy_only("completion/complete"));
        }
        params.meta = self.meta();
        let value = self.send_request(METHOD_COMPLETE, to_map(params)?).await?;
        let result: CompleteResult = decode_complete(value)?;
        Ok(result.fields.completion)
    }
}

/// The error for a stateless-only method on a legacy connection.
fn legacy_only(method: &str) -> Error {
    Error::Protocol {
        code: METHOD_NOT_FOUND,
        message: format!("{method} is not available in the legacy revision"),
        data: None,
    }
}

/// A remote resource presented as a kernel [`Tool`], so an agent can read it.
///
/// The tool's single argument is `uri`, the resource to read; its result is the
/// concatenated text of the resource's contents, with a placeholder for any
/// non-text block. Build one with [`RemoteResource::new`] or take them from
/// [`Client::resources`].
pub struct RemoteResource {
    client: Arc<Client>,
    uri: String,
    spec: ToolSpec,
}

impl RemoteResource {
    /// Wraps `resource` as a tool reading it through `client`.
    ///
    /// The tool is named `resource:<uri>`, so several resources can coexist in
    /// one tool set. `return_direct` stays `false`, as for [`RemoteTool`](super::RemoteTool).
    pub fn new(client: Arc<Client>, resource: &Resource) -> Self {
        let description = resource
            .description
            .clone()
            .or_else(|| resource.title.clone())
            .unwrap_or_else(|| format!("Read the `{}` resource.", resource.uri));
        let spec = ToolSpec::new(
            format!("resource:{}", resource.uri),
            description,
            resource_input_schema(),
        )
        .with_annotations(crate::tool::ToolAnnotations::READ_ONLY);
        Self {
            client,
            uri: resource.uri.clone(),
            spec,
        }
    }

    /// The URI this tool reads.
    pub fn uri(&self) -> &str {
        &self.uri
    }
}

#[async_trait]
impl Tool for RemoteResource {
    fn spec(&self) -> ToolSpec {
        self.spec.clone()
    }

    async fn call(&self, arguments: Value) -> Result<String, ToolError> {
        let name = self.spec.name.to_string();
        // The tool always reads its own URI; a caller-supplied `uri` is ignored,
        // since each resource is a distinct tool.
        let _ = arguments;
        match self.client.read_resource(&self.uri).await {
            Ok(result) => Ok(render_contents(&result.fields.contents)),
            Err(error) => Err(ToolError::other(name, error)),
        }
    }
}

/// The JSON Schema for a [`RemoteResource`] tool's (unused) argument object.
fn resource_input_schema() -> Value {
    serde_json::json!({ "type": "object", "properties": {} })
}

/// Reduces resource contents to the text an agent reads.
///
/// Text blocks are joined; a binary block contributes a placeholder so its
/// presence is not silently lost, mirroring how `call_result_text` treats
/// non-text content.
fn render_contents(contents: &[ResourceContents]) -> String {
    contents
        .iter()
        .map(|content| match content {
            ResourceContents::Text { text, .. } => text.clone(),
            ResourceContents::Blob { mime_type, .. } => format!(
                "[blob: {}]",
                mime_type.as_deref().unwrap_or("application/octet-stream")
            ),
        })
        .collect::<Vec<_>>()
        .join("\n")
}
