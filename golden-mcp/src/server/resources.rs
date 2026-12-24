//! Server-side resources, prompts and argument completion.
//!
//! The kernel's tool contract is the only abstraction the kernel provides, so
//! resources and prompts are offered through traits a server owns: a
//! [`ResourceProvider`] describes and reads resources, a [`PromptProvider`]
//! lists and instantiates prompts, and a [`CompletionProvider`] suggests
//! argument values. None of these is required; a server with no provider simply
//! does not advertise the corresponding capability and answers the method as
//! not found, exactly as it did before.
//!
//! Providers are consulted per request and kept behind `Arc`, so a server can
//! hand the same provider to several connections.

use std::sync::Arc;

use serde_json::{Map, Value};

use super::Server;
use crate::async_trait;
use crate::protocol::jsonrpc::{Request, Response, RpcError};
use crate::protocol::types::{
    CompleteParams, CompleteResult, CompletionInfo, GetPromptParams, GetPromptResult,
    ListPromptsResult, ListResourceTemplatesResult, ListResourcesResult, METHOD_COMPLETE,
    METHOD_GET_PROMPT, METHOD_LIST_PROMPTS, METHOD_LIST_RESOURCE_TEMPLATES, METHOD_LIST_RESOURCES,
    METHOD_READ_RESOURCE, PaginatedParams, Prompt, PromptMessage, ReadResourceParams,
    ReadResourceResult, Resource, ResourceContents, ResourceTemplate, ServerCapabilities,
};

/// A source of resources a [`Server`] exposes.
///
/// Implement this to advertise resources under `resources/list`, URI templates
/// under `resources/templates/list`, and content under `resources/read`.
#[async_trait]
pub trait ResourceProvider: Send + Sync {
    /// The concrete resources this server offers.
    fn resources(&self) -> Vec<Resource> {
        Vec::new()
    }

    /// URI templates for resources built on demand.
    fn resource_templates(&self) -> Vec<ResourceTemplate> {
        Vec::new()
    }

    /// Reads the resource at `uri`, or `None` when no resource matches.
    ///
    /// Returning `None` surfaces as an invalid-params error naming the URI, the
    /// same shape a missing tool uses.
    async fn read(&self, uri: &str) -> Option<Vec<ResourceContents>>;
}

/// A source of prompt templates a [`Server`] exposes.
#[async_trait]
pub trait PromptProvider: Send + Sync {
    /// The prompts this server offers.
    fn prompts(&self) -> Vec<Prompt>;

    /// Instantiates `name` with `arguments`, or `None` when no such prompt exists.
    ///
    /// Returning `None` surfaces as an invalid-params error naming the prompt,
    /// the same shape a missing tool uses.
    async fn get_prompt(
        &self,
        name: &str,
        arguments: &Map<String, Value>,
    ) -> Option<Vec<PromptMessage>>;
}

/// A source of argument completion suggestions for [`Server`].
#[async_trait]
pub trait CompletionProvider: Send + Sync {
    /// Suggests values for the argument named in `params`.
    async fn complete(&self, params: &CompleteParams) -> CompletionInfo;
}

/// Everything a server needs to answer resource, prompt and completion requests.
///
/// Each part is optional so a server can expose just one surface. The map keys
/// let a server answer by name without the caller having to scan a vector.
#[derive(Default)]
pub(crate) struct Catalogs {
    resource: Option<Arc<dyn ResourceProvider>>,
    prompt: Option<Arc<dyn PromptProvider>>,
    completion: Option<Arc<dyn CompletionProvider>>,
}

impl Catalogs {
    /// Offers resources through `provider`.
    pub(crate) fn with_resources(mut self, provider: Arc<dyn ResourceProvider>) -> Self {
        self.resource = Some(provider);
        self
    }

    /// Offers prompts through `provider`.
    pub(crate) fn with_prompts(mut self, provider: Arc<dyn PromptProvider>) -> Self {
        self.prompt = Some(provider);
        self
    }

    /// Offers completions through `provider`.
    pub(crate) fn with_completions(mut self, provider: Arc<dyn CompletionProvider>) -> Self {
        self.completion = Some(provider);
        self
    }

    /// Whether a resource provider is installed.
    pub(crate) fn has_resources(&self) -> bool {
        self.resource.is_some()
    }

    /// Whether a prompt provider is installed.
    pub(crate) fn has_prompts(&self) -> bool {
        self.prompt.is_some()
    }

    /// Whether a completion provider is installed.
    pub(crate) fn has_completions(&self) -> bool {
        self.completion.is_some()
    }

    /// The advertised capabilities for the installed providers.
    ///
    /// Only surfaces with a provider are advertised, so a server without one
    /// looks exactly as it did before these features existed.
    pub(crate) fn capabilities(&self) -> ServerCapabilities {
        let mut capabilities = ServerCapabilities::default();
        if self.has_prompts() {
            capabilities.prompts = Some(Default::default());
        }
        if self.has_resources() {
            capabilities.resources = Some(Default::default());
        }
        if self.has_completions() {
            capabilities.completions = Some(Map::new());
        }
        capabilities
    }

    /// Pages `items` the same way `tools/list` pages tools.
    fn page<T: Clone>(
        items: Vec<T>,
        cursor: Option<String>,
        page_size: usize,
    ) -> Result<(Vec<T>, Option<String>), RpcError> {
        let total = items.len();
        let start = match cursor {
            None => 0,
            Some(cursor) => match cursor.parse::<usize>() {
                Ok(start) if start <= total => start,
                _ => {
                    return Err(RpcError::invalid_params(format!(
                        "invalid cursor: {cursor}"
                    )));
                }
            },
        };
        let end = (start + page_size).min(total);
        let page = items.into_iter().skip(start).take(end - start).collect();
        let next_cursor = (end < total).then(|| end.to_string());
        Ok((page, next_cursor))
    }
}

impl Server {
    /// Offers resources through `provider`.
    pub fn with_resources(mut self, provider: Arc<dyn ResourceProvider>) -> Self {
        self.catalogs = Some(
            self.catalogs
                .take()
                .unwrap_or_default()
                .with_resources(provider),
        );
        self
    }

    /// Offers prompts through `provider`.
    pub fn with_prompts(mut self, provider: Arc<dyn PromptProvider>) -> Self {
        self.catalogs = Some(
            self.catalogs
                .take()
                .unwrap_or_default()
                .with_prompts(provider),
        );
        self
    }

    /// Offers completions through `provider`.
    pub fn with_completions(mut self, provider: Arc<dyn CompletionProvider>) -> Self {
        self.catalogs = Some(
            self.catalogs
                .take()
                .unwrap_or_default()
                .with_completions(provider),
        );
        self
    }

    /// Answers `resources/list`, `resources/templates/list` and `resources/read`.
    pub(crate) async fn handle_resource(&self, request: &Request) -> Option<Response> {
        let id = request.id.clone();
        let provider = self.catalogs.as_ref()?.resource.clone();
        match request.method.as_str() {
            METHOD_LIST_RESOURCES => {
                let provider = provider?;
                let page = match self.parse_page(request) {
                    Ok(page) => page,
                    Err(error) => return Some(Response::error(id, error)),
                };
                let page_size = self.page_size;
                match Catalogs::page(provider.resources(), page.cursor, page_size) {
                    Ok((resources, next_cursor)) => {
                        let mut result = ListResourcesResult::new(resources, self.cache.clone());
                        result.fields.next_cursor = next_cursor;
                        result.meta = Some(self.result_meta());
                        Some(crate::server::handler::respond(id, result))
                    }
                    Err(error) => Some(Response::error(id, error)),
                }
            }
            METHOD_LIST_RESOURCE_TEMPLATES => {
                let provider = provider?;
                let page = match self.parse_page(request) {
                    Ok(page) => page,
                    Err(error) => return Some(Response::error(id, error)),
                };
                let page_size = self.page_size;
                match Catalogs::page(provider.resource_templates(), page.cursor, page_size) {
                    Ok((templates, next_cursor)) => {
                        let mut result =
                            ListResourceTemplatesResult::new(templates, self.cache.clone());
                        result.fields.next_cursor = next_cursor;
                        result.meta = Some(self.result_meta());
                        Some(crate::server::handler::respond(id, result))
                    }
                    Err(error) => Some(Response::error(id, error)),
                }
            }
            METHOD_READ_RESOURCE => {
                let provider = provider?;
                let params: ReadResourceParams = match super::handler::parse_params(request) {
                    Ok(params) => params,
                    Err(error) => return Some(Response::error(id, error)),
                };
                if let Err(error) = super::handler::check_version(&params.meta) {
                    return Some(Response::error(id, error));
                }
                match provider.read(&params.uri).await {
                    Some(contents) => {
                        let mut result = ReadResourceResult::new(contents);
                        result.meta = Some(self.result_meta());
                        Some(crate::server::handler::respond(id, result))
                    }
                    None => Some(Response::error(
                        id,
                        RpcError::invalid_params(format!("unknown resource: {}", params.uri)),
                    )),
                }
            }
            _ => None,
        }
    }

    /// Answers `prompts/list` and `prompts/get`.
    pub(crate) async fn handle_prompt(&self, request: &Request) -> Option<Response> {
        let id = request.id.clone();
        let provider = self.catalogs.as_ref()?.prompt.clone();
        match request.method.as_str() {
            METHOD_LIST_PROMPTS => {
                let provider = provider?;
                let page = match self.parse_page(request) {
                    Ok(page) => page,
                    Err(error) => return Some(Response::error(id, error)),
                };
                let page_size = self.page_size;
                match Catalogs::page(provider.prompts(), page.cursor, page_size) {
                    Ok((prompts, next_cursor)) => {
                        let mut result = ListPromptsResult::new(prompts, self.cache.clone());
                        result.fields.next_cursor = next_cursor;
                        result.meta = Some(self.result_meta());
                        Some(crate::server::handler::respond(id, result))
                    }
                    Err(error) => Some(Response::error(id, error)),
                }
            }
            METHOD_GET_PROMPT => {
                let provider = provider?;
                let params: GetPromptParams = match super::handler::parse_params(request) {
                    Ok(params) => params,
                    Err(error) => return Some(Response::error(id, error)),
                };
                if let Err(error) = super::handler::check_version(&params.meta) {
                    return Some(Response::error(id, error));
                }
                let arguments = params.arguments.clone().unwrap_or_default();
                match provider.get_prompt(&params.name, &arguments).await {
                    Some(messages) => {
                        let mut result = GetPromptResult::new(messages);
                        result.meta = Some(self.result_meta());
                        Some(crate::server::handler::respond(id, result))
                    }
                    None => Some(Response::error(
                        id,
                        RpcError::invalid_params(format!("unknown prompt: {}", params.name)),
                    )),
                }
            }
            _ => None,
        }
    }

    /// Answers `completion/complete`.
    pub(crate) async fn handle_completion(&self, request: &Request) -> Option<Response> {
        if request.method != METHOD_COMPLETE {
            return None;
        }
        let id = request.id.clone();
        let provider = self.catalogs.as_ref()?.completion.clone()?;
        let params: CompleteParams = match super::handler::parse_params(request) {
            Ok(params) => params,
            Err(error) => return Some(Response::error(id, error)),
        };
        if let Err(error) = super::handler::check_version(&params.meta) {
            return Some(Response::error(id, error));
        }
        let completion = provider.complete(&params).await;
        let mut result = CompleteResult::new(completion);
        result.meta = Some(self.result_meta());
        Some(crate::server::handler::respond(id, result))
    }

    /// Decodes the shared paginated parameters and checks the version.
    fn parse_page(&self, request: &Request) -> Result<PaginatedParams, RpcError> {
        let params: PaginatedParams = super::handler::parse_params(request)?;
        super::handler::check_version(&params.meta)?;
        Ok(params)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::jsonrpc::{Id, Outcome};
    use crate::protocol::types::{Prompt, PromptArgument, RequestMeta, Resource, ResourceContents};
    use crate::server::Server;
    use serde_json::json;

    struct Docs;

    #[async_trait]
    impl ResourceProvider for Docs {
        fn resources(&self) -> Vec<Resource> {
            vec![Resource::new("file:///readme.md", "readme")]
        }

        fn resource_templates(&self) -> Vec<ResourceTemplate> {
            vec![ResourceTemplate::new("file:///{name}", "file")]
        }

        async fn read(&self, uri: &str) -> Option<Vec<ResourceContents>> {
            (uri == "file:///readme.md").then(|| vec![ResourceContents::text(uri, "# docs")])
        }
    }

    struct Greet;

    #[async_trait]
    impl PromptProvider for Greet {
        fn prompts(&self) -> Vec<Prompt> {
            let mut prompt = Prompt::new("greet");
            prompt.arguments = Some(vec![PromptArgument::new("name")]);
            vec![prompt]
        }

        async fn get_prompt(
            &self,
            name: &str,
            arguments: &Map<String, Value>,
        ) -> Option<Vec<PromptMessage>> {
            if name != "greet" {
                return None;
            }
            let who = arguments
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("world");
            Some(vec![PromptMessage::text(
                crate::protocol::types::Role::User,
                format!("hello {who}"),
            )])
        }
    }

    struct Names;

    #[async_trait]
    impl CompletionProvider for Names {
        async fn complete(&self, params: &CompleteParams) -> CompletionInfo {
            CompletionInfo {
                values: vec![format!("{}!", params.argument.value)],
                total: Some(1),
                has_more: Some(false),
            }
        }
    }

    fn server() -> Server {
        Server::new(vec![])
            .unwrap()
            .with_resources(Arc::new(Docs))
            .with_prompts(Arc::new(Greet))
            .with_completions(Arc::new(Names))
    }

    fn params<T: serde::Serialize>(params: &T) -> Map<String, Value> {
        serde_json::to_value(params)
            .unwrap()
            .as_object()
            .unwrap()
            .clone()
    }

    fn result_of(response: Response) -> Value {
        match response.outcome {
            Outcome::Result(value) => value,
            Outcome::Error(error) => panic!("unexpected error: {error:?}"),
        }
    }

    #[tokio::test]
    async fn resources_list_read_and_templates_work() {
        let server = server();
        let list = result_of(
            server
                .handle(Request::new(
                    Id::Number(1),
                    METHOD_LIST_RESOURCES,
                    params(&PaginatedParams::new()),
                ))
                .await,
        );
        assert_eq!(list["resources"][0]["uri"], "file:///readme.md");

        let read = result_of(
            server
                .handle(Request::new(
                    Id::Number(2),
                    METHOD_READ_RESOURCE,
                    params(&ReadResourceParams::new("file:///readme.md")),
                ))
                .await,
        );
        assert_eq!(read["contents"][0]["text"], "# docs");

        let templates = result_of(
            server
                .handle(Request::new(
                    Id::Number(3),
                    METHOD_LIST_RESOURCE_TEMPLATES,
                    params(&PaginatedParams::new()),
                ))
                .await,
        );
        assert_eq!(
            templates["resourceTemplates"][0]["uriTemplate"],
            "file:///{name}"
        );
    }

    #[tokio::test]
    async fn an_unknown_resource_is_invalid_params() {
        let server = server();
        let response = server
            .handle(Request::new(
                Id::Number(1),
                METHOD_READ_RESOURCE,
                params(&ReadResourceParams::new("file:///missing")),
            ))
            .await;
        assert!(matches!(response.outcome, Outcome::Error(_)));
    }

    #[tokio::test]
    async fn prompts_list_and_get_work() {
        let server = server();
        let list = result_of(
            server
                .handle(Request::new(
                    Id::Number(1),
                    METHOD_LIST_PROMPTS,
                    params(&PaginatedParams::new()),
                ))
                .await,
        );
        assert_eq!(list["prompts"][0]["name"], "greet");

        let mut get = GetPromptParams::new("greet");
        get.arguments = Some(json!({ "name": "Ada" }).as_object().unwrap().clone());
        let result = result_of(
            server
                .handle(Request::new(Id::Number(2), METHOD_GET_PROMPT, params(&get)))
                .await,
        );
        assert_eq!(result["messages"][0]["content"]["text"], "hello Ada");
    }

    #[tokio::test]
    async fn completion_returns_suggestions() {
        let server = server();
        let mut complete = CompleteParams::new(
            crate::protocol::types::Reference::prompt("greet"),
            crate::protocol::types::ArgumentInfo::new("name", "Ad"),
        );
        complete.meta = RequestMeta::new();
        let result = result_of(
            server
                .handle(Request::new(
                    Id::Number(1),
                    METHOD_COMPLETE,
                    params(&complete),
                ))
                .await,
        );
        assert_eq!(result["completion"]["values"], json!(["Ad!"]));
    }

    #[tokio::test]
    async fn a_server_without_providers_hides_the_capabilities() {
        let plain = Server::new(vec![]).unwrap();
        let discovered = result_of(
            plain
                .handle(Request::new(
                    Id::Number(1),
                    crate::protocol::types::METHOD_DISCOVER,
                    params(&crate::protocol::types::RequestParams::new()),
                ))
                .await,
        );
        assert!(discovered["capabilities"].get("resources").is_none());
        assert!(discovered["capabilities"].get("prompts").is_none());
        assert!(discovered["capabilities"].get("completions").is_none());

        let full = server();
        let discovered = result_of(
            full.handle(Request::new(
                Id::Number(1),
                crate::protocol::types::METHOD_DISCOVER,
                params(&crate::protocol::types::RequestParams::new()),
            ))
            .await,
        );
        assert!(discovered["capabilities"]["resources"].is_object());
        assert!(discovered["capabilities"]["prompts"].is_object());
        assert!(discovered["capabilities"]["completions"].is_object());
    }
}
