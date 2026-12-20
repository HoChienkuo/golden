use super::*;
use crate::async_trait;
use crate::protocol::jsonrpc::{
    INVALID_PARAMS, METHOD_NOT_FOUND, Outcome, UNSUPPORTED_PROTOCOL_VERSION,
};
use crate::protocol::types::{CallToolResult, DiscoverResult, ListToolsResult};
use crate::tool::{Tool, ToolError, ToolSpec};
use serde_json::json;
use std::sync::Arc;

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
