//! The stateless request handler: one [`Request`] in, one [`Response`] out.
//!
//! No session is kept between requests. Every request declares its protocol
//! version and capabilities in `_meta`, so the server answers any single request
//! without remembering earlier ones. This module is pure logic — no I/O — so it
//! can be tested by calling [`Server::handle`] directly; [`super::run`] drives it
//! over a transport.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use super::progress::{self, Reporter};
use crate::protocol::jsonrpc::{Id, Request, Response, RpcError};
use crate::protocol::mapping::{ToolFailure, classify_tool_error, tool_from_spec};
use crate::protocol::types::{
    CacheHint, CallToolParams, CallToolResult, DiscoverResult, Implementation, ListToolsResult,
    METHOD_CALL_TOOL, METHOD_DISCOVER, METHOD_LIST_TOOLS, PROTOCOL_VERSION, PaginatedParams,
    RequestMeta, RequestParams, ResultMeta, ServerCapabilities, Tool as WireTool, ToolsCapability,
};
use crate::tool::{Tool, ToolError, registered_tools};

/// How many tools a page carries unless [`Server::with_page_size`] says otherwise.
const DEFAULT_PAGE_SIZE: usize = 50;

/// A stateless MCP server exposing a fixed set of tools.
///
/// Tools are stored sorted by name, which makes `tools/list` deterministic and
/// `tools/call` lookup cheap. Build one from an injected `Vec<Arc<dyn Tool>>`
/// with [`Server::new`], or from the `#[tool]` registry with
/// [`Server::from_registered`].
pub struct Server {
    tools: BTreeMap<String, Arc<dyn Tool>>,
    info: Implementation,
    instructions: Option<String>,
    page_size: usize,
    cache: CacheHint,
}

impl Server {
    /// Builds a server over `tools`, rejecting duplicate names.
    ///
    /// The tools are sorted by name once here, so listing never depends on the
    /// order they were supplied in.
    pub fn new(tools: Vec<Arc<dyn Tool>>) -> Result<Self, ToolError> {
        let mut map = BTreeMap::new();
        for tool in tools {
            let name = tool.spec().name.to_string();
            if map.insert(name.clone(), tool).is_some() {
                return Err(ToolError::duplicate(name));
            }
        }
        Ok(Self {
            tools: map,
            info: Implementation::new("golden-mcp", env!("CARGO_PKG_VERSION")),
            instructions: None,
            page_size: DEFAULT_PAGE_SIZE,
            cache: CacheHint::no_cache(),
        })
    }

    /// Builds a server from every statically registered `#[tool]`.
    ///
    /// Fails with [`ToolError::Duplicate`] if two registered tools share a name.
    pub fn from_registered() -> Result<Self, ToolError> {
        let tools = registered_tools()?
            .into_iter()
            .map(|definition| Arc::new(definition) as Arc<dyn Tool>)
            .collect();
        Self::new(tools)
    }

    /// Sets the software identity reported in result `_meta`.
    pub fn with_info(mut self, info: Implementation) -> Self {
        self.info = info;
        self
    }

    /// Sets natural-language guidance returned by `server/discover`.
    pub fn with_instructions(mut self, instructions: impl Into<String>) -> Self {
        self.instructions = Some(instructions.into());
        self
    }

    /// Sets how many tools each `tools/list` page carries (at least one).
    pub fn with_page_size(mut self, page_size: usize) -> Self {
        self.page_size = page_size.max(1);
        self
    }

    /// Sets the cache hint attached to discovery and listing results.
    pub fn with_cache_hint(mut self, cache: CacheHint) -> Self {
        self.cache = cache;
        self
    }

    /// Answers one request, dispatching on its method.
    ///
    /// Unknown methods get [`METHOD_NOT_FOUND`](crate::protocol::jsonrpc::METHOD_NOT_FOUND);
    /// the response always echoes the request's id.
    pub async fn handle(&self, request: Request) -> Response {
        self.handle_reported(request, None).await
    }

    /// Answers one request, installing `reporter` for the duration of a call.
    ///
    /// Transports that can carry notifications pass a reporter so the tool body
    /// can report progress; everything else about dispatch is unchanged.
    pub(crate) async fn handle_reported(
        &self,
        request: Request,
        reporter: Option<Reporter>,
    ) -> Response {
        match request.method.as_str() {
            METHOD_DISCOVER => self.discover(&request),
            METHOD_LIST_TOOLS => self.list_tools(&request),
            METHOD_CALL_TOOL => self.call_tool(&request, reporter).await,
            other => Response::error(request.id.clone(), RpcError::method_not_found(other)),
        }
    }

    /// Advertises the supported version and the server's capabilities.
    fn discover(&self, request: &Request) -> Response {
        let id = request.id.clone();
        let params: RequestParams = match parse_params(request) {
            Ok(params) => params,
            Err(error) => return Response::error(id, error),
        };
        if let Err(error) = check_version(&params.meta) {
            return Response::error(id, error);
        }
        let capabilities = ServerCapabilities {
            tools: Some(ToolsCapability { list_changed: None }),
            ..ServerCapabilities::default()
        };
        let mut result = DiscoverResult::new(
            vec![PROTOCOL_VERSION.to_owned()],
            capabilities,
            self.cache.clone(),
        );
        result.fields.instructions = self.instructions.clone();
        result.meta = Some(self.result_meta());
        respond(id, result)
    }

    /// Lists one page of tools in name order, with a cursor when more follow.
    fn list_tools(&self, request: &Request) -> Response {
        let id = request.id.clone();
        let params: PaginatedParams = match parse_params(request) {
            Ok(params) => params,
            Err(error) => return Response::error(id, error),
        };
        if let Err(error) = check_version(&params.meta) {
            return Response::error(id, error);
        }
        let (tools, next_cursor) = match self.tool_page(params.cursor) {
            Ok(page) => page,
            Err(error) => return Response::error(id, error),
        };
        let mut result = ListToolsResult::new(tools, self.cache.clone());
        result.fields.next_cursor = next_cursor;
        result.meta = Some(self.result_meta());
        respond(id, result)
    }

    /// The shared pagination core: one page of wire tools and the next cursor.
    ///
    /// Both the stateless and legacy listings use this, so cursor semantics and
    /// ordering stay identical across protocol versions.
    pub(crate) fn tool_page(
        &self,
        cursor: Option<String>,
    ) -> Result<(Vec<WireTool>, Option<String>), RpcError> {
        let total = self.tools.len();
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
        let end = (start + self.page_size).min(total);
        let tools = self
            .tools
            .values()
            .skip(start)
            .take(end - start)
            .map(|tool| tool_from_spec(&tool.spec()))
            .collect();
        let next_cursor = (end < total).then(|| end.to_string());
        Ok((tools, next_cursor))
    }

    /// Invokes a tool, reporting tool failures in-band so the model can correct.
    ///
    /// An unknown name is a protocol error ([`INVALID_PARAMS`](crate::protocol::jsonrpc::INVALID_PARAMS));
    /// invalid arguments and execution failures stay inside the result with
    /// `isError` set. The multi round-trip `input_required` flow is not produced
    /// here yet, so retry fields on the request are ignored.
    async fn call_tool(&self, request: &Request, reporter: Option<Reporter>) -> Response {
        let id = request.id.clone();
        let params: CallToolParams = match parse_params(request) {
            Ok(params) => params,
            Err(error) => return Response::error(id, error),
        };
        if let Err(error) = check_version(&params.meta) {
            return Response::error(id, error);
        }
        let arguments = Value::Object(params.arguments.unwrap_or_default());
        match self
            .call_tool_inner(&params.name, arguments, reporter)
            .await
        {
            Ok(mut result) => {
                result.meta = Some(self.result_meta());
                respond(id, result)
            }
            Err(error) => Response::error(id, error),
        }
    }

    /// The shared invocation core: run a tool and classify its failure.
    ///
    /// Returns the result without `_meta`; the caller attaches version-specific
    /// metadata. An unknown name is a protocol error; invalid arguments and
    /// execution failures stay in-band with `isError` set.
    ///
    /// A transport that can carry notifications passes a `reporter`, which is
    /// installed for the duration of the call so the tool body can reach it
    /// through [`report_progress`](crate::report_progress). Without one the tool
    /// runs unscoped and its reports go nowhere.
    pub(crate) async fn call_tool_inner(
        &self,
        name: &str,
        arguments: Value,
        reporter: Option<Reporter>,
    ) -> Result<CallToolResult, RpcError> {
        let Some(tool) = self.tools.get(name) else {
            return Err(RpcError::invalid_params(format!("unknown tool: {name}")));
        };
        let outcome = match reporter {
            Some(reporter) => progress::scoped(reporter, tool.call(arguments)).await,
            None => tool.call(arguments).await,
        };
        match outcome {
            Ok(text) => Ok(CallToolResult::text(text)),
            Err(error) => match classify_tool_error(&error) {
                ToolFailure::Protocol { code, message } => Err(RpcError::new(code, message)),
                ToolFailure::InBand { message } => Ok(CallToolResult::error(message)),
            },
        }
    }

    /// The advertised `inputSchema` of a tool, when this server exposes it.
    ///
    /// The HTTP transport needs it to know which `Mcp-Param-*` headers a call
    /// owes; an unknown name yields `None` so the call's own lookup reports it.
    #[cfg(feature = "http-server")]
    pub(crate) fn input_schema(&self, name: &str) -> Option<Value> {
        self.tools.get(name).map(|tool| tool.spec().input_schema)
    }

    /// The server identity reported in results and `initialize`.
    pub(crate) fn info(&self) -> &Implementation {
        &self.info
    }

    /// Natural-language guidance, when configured.
    pub(crate) fn instructions(&self) -> Option<&str> {
        self.instructions.as_deref()
    }

    /// The result `_meta` identifying this server.
    fn result_meta(&self) -> ResultMeta {
        ResultMeta {
            server_info: Some(self.info.clone()),
            extra: Map::new(),
        }
    }
}

/// Decodes a request's parameters, mapping any absence or malformed shape to
/// [`INVALID_PARAMS`](crate::protocol::jsonrpc::INVALID_PARAMS).
///
/// MCP requires `params` even when empty, and `_meta` within it carries the
/// required version and capabilities; a missing required field therefore fails
/// deserialization here rather than being silently defaulted.
fn parse_params<P: DeserializeOwned>(request: &Request) -> Result<P, RpcError> {
    let params = request
        .params
        .as_ref()
        .ok_or_else(|| RpcError::invalid_params("missing params"))?;
    serde_json::from_value::<P>(Value::Object(params.clone()))
        .map_err(|error| RpcError::invalid_params(error.to_string()))
}

/// Rejects a protocol version this server does not speak, listing what it does.
fn check_version(meta: &RequestMeta) -> Result<(), RpcError> {
    if meta.protocol_version != PROTOCOL_VERSION {
        return Err(RpcError::unsupported_version(
            meta.protocol_version.clone(),
            vec![PROTOCOL_VERSION.to_owned()],
        ));
    }
    Ok(())
}

/// Serializes a result into a successful response, or an internal error if it
/// cannot be encoded (which a well-formed result never should).
pub(crate) fn respond<T: Serialize>(id: Id, result: T) -> Response {
    match serde_json::to_value(result) {
        Ok(value) => Response::result(id, value),
        Err(error) => Response::error(id, RpcError::internal(error.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::async_trait;
    use crate::protocol::jsonrpc::{
        INVALID_PARAMS, METHOD_NOT_FOUND, Outcome, UNSUPPORTED_PROTOCOL_VERSION,
    };
    use crate::protocol::types::{CallToolResult, DiscoverResult, ListToolsResult};
    use crate::tool::ToolSpec;
    use serde_json::json;

    /// Echoes its `text` argument; missing text is an invalid-arguments failure.
    struct Echo;

    #[async_trait]
    impl Tool for Echo {
        fn spec(&self) -> ToolSpec {
            ToolSpec::new(
                "echo",
                "Echo the text back.",
                json!({
                    "type": "object",
                    "properties": { "text": { "type": "string" } },
                    "required": ["text"]
                }),
            )
        }

        async fn call(&self, args: Value) -> Result<String, ToolError> {
            let text = args
                .get("text")
                .and_then(Value::as_str)
                .ok_or_else(|| ToolError::invalid_arguments("echo", "missing text"))?;
            Ok(text.to_owned())
        }
    }

    /// Always fails while running.
    struct Boom;

    #[async_trait]
    impl Tool for Boom {
        fn spec(&self) -> ToolSpec {
            ToolSpec::new("boom", "Always fails.", json!({ "type": "object" }))
        }

        async fn call(&self, _args: Value) -> Result<String, ToolError> {
            Err(ToolError::execution("boom", "exploded"))
        }
    }

    /// A named no-op, for ordering and pagination tests.
    struct Named(&'static str);

    #[async_trait]
    impl Tool for Named {
        fn spec(&self) -> ToolSpec {
            ToolSpec::new(self.0, "A named tool.", json!({ "type": "object" }))
        }

        async fn call(&self, _args: Value) -> Result<String, ToolError> {
            Ok(self.0.to_owned())
        }
    }

    fn server(tools: Vec<Arc<dyn Tool>>) -> Server {
        Server::new(tools).expect("no duplicate names")
    }

    fn params_map<T: Serialize>(params: &T) -> Map<String, Value> {
        serde_json::to_value(params)
            .expect("serializable")
            .as_object()
            .expect("an object")
            .clone()
    }

    fn request(id: i64, method: &str, params: Map<String, Value>) -> Request {
        Request::new(Id::Number(id), method, params)
    }

    fn result_of(response: Response) -> Value {
        match response.outcome {
            Outcome::Result(value) => value,
            Outcome::Error(error) => panic!("unexpected error: {error:?}"),
        }
    }

    fn error_of(response: Response) -> RpcError {
        match response.outcome {
            Outcome::Error(error) => error,
            Outcome::Result(value) => panic!("unexpected result: {value:?}"),
        }
    }

    #[tokio::test]
    async fn discover_advertises_the_version_and_tools_capability() {
        let server = server(vec![Arc::new(Echo)]);
        let response = server
            .handle(request(
                1,
                METHOD_DISCOVER,
                params_map(&RequestParams::new()),
            ))
            .await;
        let value = result_of(response);
        let result: DiscoverResult = serde_json::from_value(value).unwrap();
        assert_eq!(result.fields.supported_versions, vec![PROTOCOL_VERSION]);
        assert!(result.fields.capabilities.tools.is_some());
        assert_eq!(
            result.result_type,
            crate::protocol::types::ResultType::complete()
        );
    }

    #[tokio::test]
    async fn an_unsupported_version_is_rejected_with_the_supported_list() {
        let server = server(vec![]);
        let mut params = RequestParams::new();
        params.meta.protocol_version = "2025-11-25".to_owned();
        let error = error_of(
            server
                .handle(request(1, METHOD_DISCOVER, params_map(&params)))
                .await,
        );
        assert_eq!(error.code, UNSUPPORTED_PROTOCOL_VERSION);
        assert_eq!(error.data.unwrap()["supported"], json!([PROTOCOL_VERSION]));
    }

    #[tokio::test]
    async fn missing_meta_is_invalid_params() {
        let server = server(vec![]);
        // params present but no _meta.
        let error = error_of(server.handle(request(1, METHOD_DISCOVER, Map::new())).await);
        assert_eq!(error.code, INVALID_PARAMS);
    }

    #[tokio::test]
    async fn missing_params_is_invalid_params() {
        let server = server(vec![]);
        let mut req = request(1, METHOD_DISCOVER, Map::new());
        req.params = None;
        assert_eq!(error_of(server.handle(req).await).code, INVALID_PARAMS);
    }

    #[tokio::test]
    async fn an_unknown_method_is_not_found() {
        let server = server(vec![]);
        let error = error_of(
            server
                .handle(request(
                    1,
                    "prompts/list",
                    params_map(&RequestParams::new()),
                ))
                .await,
        );
        assert_eq!(error.code, METHOD_NOT_FOUND);
    }

    #[tokio::test]
    async fn tools_are_listed_in_name_order_regardless_of_input_order() {
        let server = server(vec![Arc::new(Named("zeta")), Arc::new(Named("alpha"))]);
        let value = result_of(
            server
                .handle(request(
                    1,
                    METHOD_LIST_TOOLS,
                    params_map(&PaginatedParams::new()),
                ))
                .await,
        );
        let result: ListToolsResult = serde_json::from_value(value).unwrap();
        let names: Vec<_> = result
            .fields
            .tools
            .iter()
            .map(|t| t.name.as_str())
            .collect();
        assert_eq!(names, vec!["alpha", "zeta"]);
        assert!(result.fields.next_cursor.is_none());
    }

    #[tokio::test]
    async fn listing_paginates_with_a_cursor() {
        let server = Server::new(vec![
            Arc::new(Named("alpha")) as Arc<dyn Tool>,
            Arc::new(Named("beta")),
            Arc::new(Named("gamma")),
        ])
        .unwrap()
        .with_page_size(1);

        let page = |cursor: Option<String>| {
            let params = match cursor {
                None => PaginatedParams::new(),
                Some(c) => PaginatedParams::new().with_cursor(c),
            };
            params_map(&params)
        };
        let names = |value: Value| -> (Vec<String>, Option<String>) {
            let result: ListToolsResult = serde_json::from_value(value).unwrap();
            (
                result.fields.tools.into_iter().map(|t| t.name).collect(),
                result.fields.next_cursor,
            )
        };

        let first = names(result_of(
            server
                .handle(request(1, METHOD_LIST_TOOLS, page(None)))
                .await,
        ));
        assert_eq!(first, (vec!["alpha".to_owned()], Some("1".to_owned())));

        let second = names(result_of(
            server
                .handle(request(2, METHOD_LIST_TOOLS, page(Some("1".to_owned()))))
                .await,
        ));
        assert_eq!(second, (vec!["beta".to_owned()], Some("2".to_owned())));

        let third = names(result_of(
            server
                .handle(request(3, METHOD_LIST_TOOLS, page(Some("2".to_owned()))))
                .await,
        ));
        assert_eq!(third, (vec!["gamma".to_owned()], None));
    }

    #[tokio::test]
    async fn a_malformed_or_out_of_range_cursor_is_invalid_params() {
        let server = server(vec![Arc::new(Named("alpha"))]);
        for cursor in ["abc", "99"] {
            let params = PaginatedParams::new().with_cursor(cursor);
            let error = error_of(
                server
                    .handle(request(1, METHOD_LIST_TOOLS, params_map(&params)))
                    .await,
            );
            assert_eq!(error.code, INVALID_PARAMS, "cursor {cursor}");
        }
    }

    #[tokio::test]
    async fn calling_a_tool_returns_its_text() {
        let server = server(vec![Arc::new(Echo)]);
        let params = CallToolParams::new("echo", params_map(&json!({ "text": "hi mcp" })));
        let value = result_of(
            server
                .handle(request(1, METHOD_CALL_TOOL, params_map(&params)))
                .await,
        );
        let result: CallToolResult = serde_json::from_value(value).unwrap();
        assert!(!result.fields.is_error);
        assert_eq!(result.fields.content[0].as_text(), Some("hi mcp"));
    }

    #[tokio::test]
    async fn an_unknown_tool_name_is_a_protocol_error() {
        let server = server(vec![Arc::new(Echo)]);
        let params = CallToolParams::without_arguments("nope");
        let error = error_of(
            server
                .handle(request(1, METHOD_CALL_TOOL, params_map(&params)))
                .await,
        );
        assert_eq!(error.code, INVALID_PARAMS);
        assert!(error.message.contains("nope"));
    }

    #[tokio::test]
    async fn invalid_arguments_are_reported_in_band() {
        let server = server(vec![Arc::new(Echo)]);
        // echo requires `text`; omitting it must reach the model, not abort.
        let params = CallToolParams::without_arguments("echo");
        let value = result_of(
            server
                .handle(request(1, METHOD_CALL_TOOL, params_map(&params)))
                .await,
        );
        let result: CallToolResult = serde_json::from_value(value).unwrap();
        assert!(result.fields.is_error);
    }

    #[tokio::test]
    async fn an_execution_failure_is_reported_in_band() {
        let server = server(vec![Arc::new(Boom)]);
        let params = CallToolParams::without_arguments("boom");
        let value = result_of(
            server
                .handle(request(1, METHOD_CALL_TOOL, params_map(&params)))
                .await,
        );
        let result: CallToolResult = serde_json::from_value(value).unwrap();
        assert!(result.fields.is_error);
        assert_eq!(
            result.fields.content[0].as_text(),
            Some("tool `boom` failed: exploded")
        );
    }

    #[test]
    fn duplicate_names_are_rejected_at_construction() {
        let result = Server::new(vec![Arc::new(Named("same")), Arc::new(Named("same"))]);
        assert!(matches!(result, Err(ToolError::Duplicate { .. })));
    }
}
