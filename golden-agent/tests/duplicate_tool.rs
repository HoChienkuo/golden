// Keep deliberately conflicting inventory entries out of the normal tool registry tests.
use golden_agent::{Error, ToolSet, tool};

#[tool(name = "collision")]
async fn first() -> bool {
    true
}

#[tool(name = "collision")]
async fn second() -> bool {
    false
}

#[test]
fn duplicate_wire_names_fail_registration() {
    assert!(matches!(ToolSet::registered(),Err(Error::DuplicateTool{name}) if name=="collision"));
}
