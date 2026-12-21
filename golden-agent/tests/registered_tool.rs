use golden_agent::{Tool, registered_tools, tool};
use serde_json::json;

/// Add one to an integer.
#[tool]
async fn increment(value: i32) -> i32 {
    value + 1
}

#[tokio::test]
async fn registered_tool_can_be_called_through_dyn_tool() {
    let tool: &dyn Tool = registered_tools()
        .unwrap()
        .into_iter()
        .find(|tool| tool.name == "increment")
        .unwrap();
    assert_eq!(tool.spec().input_schema["required"], json!(["value"]));
    assert_eq!(tool.call(json!({"value": 41})).await.unwrap(), "42");
}

#[derive(serde::Deserialize, golden_agent::JsonSchema)]
struct Order<T> {
    /// Items to ship.
    #[serde(rename = "items")]
    products: Vec<T>,
}

#[tool]
async fn count_items(
    #[param(description = "Customer order")] order: Order<String>,
    #[param(required = true)] priority: Option<bool>,
    #[param(required = false)] note: serde_json::Value,
) -> usize {
    let _ = (priority, note);
    order.products.len()
}

#[tokio::test]
async fn tool_schema_preserves_nested_fields_and_parameter_overrides() {
    let tool = registered_tools()
        .unwrap()
        .into_iter()
        .find(|t| t.name == "count_items")
        .unwrap();
    let schema = tool.spec().input_schema;
    assert_eq!(schema["required"], json!(["order", "priority"]));
    let order = &schema["properties"]["order"];
    assert_eq!(order["description"], "Customer order");
    let nested = order["$ref"]
        .as_str()
        .map(|reference| {
            schema
                .pointer(reference.strip_prefix('#').unwrap())
                .unwrap()
        })
        .unwrap_or(order);
    let items = &nested["properties"]["items"];
    assert_eq!(items["description"], "Items to ship.");
    assert_eq!(items["items"]["type"], "string");
    let args = json!({"order": {"items": ["book", "pen"]}, "priority": true});
    assert_eq!(tool.call(args).await.unwrap(), "2");
}

#[tool]
async fn greet(name: String, suffix: Option<String>) -> String {
    format!("{name}{}", suffix.unwrap_or_default())
}

/// A fallible tool whose success value is already model-facing text.
#[tool]
async fn shout(word: String) -> Result<String, golden_agent::ToolError> {
    Ok(word.to_uppercase())
}

#[tokio::test]
async fn string_results_reach_the_model_unquoted_through_result_too() {
    let tool = registered_tools()
        .unwrap()
        .into_iter()
        .find(|tool| tool.name == "shout")
        .unwrap();
    assert_eq!(tool.call(json!({"word":"hi"})).await.unwrap(), "HI");
}

#[tokio::test]
async fn required_and_optional_arguments_match_the_schema() {
    let tool = golden_agent::ToolSet::registered()
        .unwrap()
        .get("greet")
        .unwrap();
    assert_eq!(tool.spec().input_schema["required"], json!(["name"]));
    for args in [
        json!({}),
        json!({"name":false}),
        json!({"name":"A","suffix":42}),
    ] {
        assert!(tool.call(args).await.is_err());
    }
    for args in [json!({"name":"A"}), json!({"name":"A","suffix":null})] {
        // A String result reaches the model unquoted, unlike the numeric tools.
        assert_eq!(tool.call(args).await.unwrap(), "A");
    }
}

#[tokio::test]
async fn selection_rejects_unknown_names_and_runtime_additions_restore_tools() {
    use golden_agent::{ToolError, ToolSet};
    let all = ToolSet::registered().unwrap();
    assert!(
        matches!(all.clone().only(["increment", "missing"]), Err(ToolError::Unknown { name }) if name == "missing")
    );
    let selected = all.only(["increment", "increment"]).unwrap();
    assert_eq!(selected.len(), 1);
    assert!(selected.get("greet").is_none());
    let greet = registered_tools()
        .unwrap()
        .into_iter()
        .find(|tool| tool.name == "greet")
        .unwrap();
    let expanded = selected.with_tool(greet);
    assert_eq!(expanded.len(), 2);
    assert!(expanded.get("greet").is_some());
    assert_eq!(
        expanded
            .get("increment")
            .unwrap()
            .call(json!({"value":1}))
            .await
            .unwrap(),
        "2"
    );
}

#[tool]
async fn search(r#type: String, #[param(required = false)] limit: u32) -> String {
    format!("{type}:{limit}")
}

#[tokio::test]
async fn raw_identifiers_and_optional_scalars_match_the_schema() {
    let tool = golden_agent::ToolSet::registered()
        .unwrap()
        .get("search")
        .unwrap();
    let schema = tool.spec().input_schema;
    assert_eq!(schema["required"], json!(["type"]));
    assert!(schema["properties"].get("limit").is_some());
    for args in [json!({"type":"book"}), json!({"type":"book","limit":null})] {
        assert_eq!(tool.call(args).await.unwrap(), "book:0");
    }
    assert_eq!(
        tool.call(json!({"type":"book","limit":7})).await.unwrap(),
        "book:7"
    );
    assert!(tool.call(json!({"type":"book","limit":"7"})).await.is_err());
    assert!(tool.call(json!({"r#type":"book"})).await.is_err());
}

#[tool]
async fn echo(echo: String) -> String {
    echo
}

#[tokio::test]
async fn argument_can_share_the_function_name() {
    let tool = registered_tools()
        .unwrap()
        .into_iter()
        .find(|t| t.name == "echo")
        .unwrap();
    assert_eq!(tool.call(json!({"echo":"ok"})).await.unwrap(), "ok");
}
