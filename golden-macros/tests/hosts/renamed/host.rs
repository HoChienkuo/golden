/// Increment a counter.
#[mcp_host::tool]
async fn increment(value: u32) -> u32 {
    value + 1
}

#[test]
fn renamed_dependency_supports_generated_paths() {
    let specs = mcp_host::tool_specs().unwrap();
    let tool = specs.iter().find(|spec| spec.name == "increment").unwrap();
    assert_eq!(tool.input_schema["properties"]["value"]["type"], "integer");
}
