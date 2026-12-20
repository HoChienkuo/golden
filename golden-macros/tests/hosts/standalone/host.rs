use golden_mcp::tool;

/// Echo a message.
#[tool]
async fn echo(message: String) -> String {
    message
}

#[test]
fn mcp_alone_supplies_the_macro_runtime_and_schema() {
    let specs = golden_mcp::tool_specs().unwrap();
    let echo = specs.iter().find(|spec| spec.name == "echo").unwrap();
    assert_eq!(echo.input_schema["properties"]["message"]["type"], "string");
    assert_eq!(echo.input_schema["required"][0], "message");
}
