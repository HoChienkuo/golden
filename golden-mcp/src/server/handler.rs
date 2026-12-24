//! The stateless request handler: one [`Request`] in, one [`Response`] out.
//!
//! No session is kept between requests. Every request declares its protocol
//! version and capabilities in `_meta`, so the server answers any single request
//! without remembering earlier ones. This module is pure logic — no I/O — so it
//! can be tested by calling [`Server::handle`] directly; [`super::serve`] drives it
//! over a transport.

use super::Server;
use super::progress::{self, Reporter};
use crate::protocol::jsonrpc::{Id, Request, Response, RpcError};
use crate::protocol::mapping::{ToolFailure, classify_tool_error, tool_from_spec};
use crate::protocol::types::{
    CallToolParams, CallToolResult, DiscoverResult, Implementation, ListToolsResult,
    METHOD_CALL_TOOL, METHOD_DISCOVER, METHOD_LIST_TOOLS, PROTOCOL_VERSION, PaginatedParams,
    RequestMeta, RequestParams, ResultMeta, ServerCapabilities, Tool as WireTool, ToolsCapability,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

impl Server {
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
            _ => {
                if let Some(response) = self.handle_resource(&request).await {
                    return response;
                }
                if let Some(response) = self.handle_prompt(&request).await {
                    return response;
                }
                if let Some(response) = self.handle_completion(&request).await {
                    return response;
                }
                Response::error(
                    request.id.clone(),
                    RpcError::method_not_found(&request.method),
                )
            }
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
            ..self
                .catalogs
                .as_ref()
                .map(|c| c.capabilities())
                .unwrap_or_default()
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
    pub(crate) fn result_meta(&self) -> ResultMeta {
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
pub(crate) fn parse_params<P: DeserializeOwned>(request: &Request) -> Result<P, RpcError> {
    let params = request
        .params
        .as_ref()
        .ok_or_else(|| RpcError::invalid_params("missing params"))?;
    serde_json::from_value::<P>(Value::Object(params.clone()))
        .map_err(|error| RpcError::invalid_params(error.to_string()))
}

/// Rejects a protocol version this server does not speak, listing what it does.
pub(crate) fn check_version(meta: &RequestMeta) -> Result<(), RpcError> {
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
mod tests;
