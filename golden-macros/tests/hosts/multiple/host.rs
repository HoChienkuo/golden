/// Registered through the agent facade.
#[agent_host::tool]
async fn local_tool() -> String {
    String::new()
}

/// Registered through the MCP facade.
#[golden_mcp::tool]
async fn remote_tool() -> String {
    String::new()
}

#[test]
fn both_facades_share_one_tool_registry() {
    let agent = agent_host::registered_tools().unwrap();
    let mcp = golden_mcp::registered_tools().unwrap();
    for name in ["local_tool", "remote_tool"] {
        let a = agent.iter().find(|tool| tool.name == name).unwrap();
        let b = mcp.iter().find(|tool| tool.name == name).unwrap();
        assert!(std::ptr::eq(*a, *b), "different registrations for {name}");
    }
}
