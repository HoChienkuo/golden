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
