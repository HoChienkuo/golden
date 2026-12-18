use golden_tools::tool;

/// Increment a number.
#[tool]
async fn increment(value: i32) -> i32 {
    value + 1
}

#[test]
fn discovers_tool_without_agent() {
    assert!(
        golden_tools::tool::registered_tools()
            .unwrap()
            .iter()
            .any(|t| t.name == "increment")
    );
}

use golden_tools::{Tool, ToolError};
use serde_json::json;

#[tool]
async fn fallible(#[param(required = true)] value: Option<i32>) -> Result<i32, ToolError> {
    value.ok_or_else(|| ToolError::execution("fallible", "empty"))
}

#[tool]
async fn io_failure() -> std::io::Result<()> {
    Err(std::io::Error::other("failed"))
}

#[tool]
async fn string_failure() -> Result<(), String> {
    Err("failed".to_owned())
}

#[tokio::test]
async fn propagates_failures_and_checks_arguments() {
    let tools = tool::registered_tools().unwrap();
    let get = |name: &str| *tools.iter().find(|t| t.name == name).unwrap();
    let f = get("fallible");
    assert_eq!(f.call(json!({"value":5})).await.unwrap(), "5");
    for args in [json!({}), json!({"value":1,"extra":true}), json!([])] {
        assert!(matches!(
            f.call(args).await,
            Err(ToolError::InvalidArguments { .. })
        ));
    }
    assert!(matches!(
        f.call(json!({"value":null})).await,
        Err(ToolError::Execution { .. })
    ));
    assert!(
        matches!(get("io_failure").call(json!({})).await,Err(ToolError::Other{source,..}) if source.is::<std::io::Error>())
    );
    assert!(
        matches!(get("string_failure").call(json!({})).await,Err(ToolError::Other{source,..}) if source.to_string()=="failed")
    );
}
