//! End-to-end coverage of the stdio client against a real child process.
//!
//! The in-process duplex tests inside `golden-mcp` prove the protocol logic;
//! this proves the part that only a real process can: pipe plumbing, newline
//! framing across a process boundary, stderr staying out of the protocol, and
//! stdin EOF as the shutdown signal.

use golden_mcp::client::{Mode, StdioClient};
use golden_mcp::tool::{Tool, ToolError};
use serde_json::json;

/// The server binary cargo built alongside this test.
fn server_program() -> &'static str {
    env!("CARGO_BIN_EXE_mcp-weather-server")
}

#[tokio::test]
async fn lists_and_calls_tools_over_a_real_child_process() {
    let server = StdioClient::spawn(server_program(), Vec::<String>::new()).unwrap();
    let client = server.client().clone();

    let discovered = client.discover().await.unwrap();
    assert_eq!(
        discovered.fields.supported_versions,
        vec![golden_mcp::protocol::PROTOCOL_VERSION]
    );

    let tools = client.tools().await.unwrap();
    let mut names: Vec<_> = tools.iter().map(|t| t.spec().name.to_string()).collect();
    names.sort();
    assert_eq!(names, vec!["get_weather", "to_fahrenheit"]);

    let weather = tools
        .iter()
        .find(|t| t.spec().name == "get_weather")
        .expect("the weather tool is advertised");
    let answer = weather.call(json!({ "city": "Beijing" })).await.unwrap();
    assert!(answer.contains("Beijing"), "unexpected answer: {answer}");

    let converted = tools
        .iter()
        .find(|t| t.spec().name == "to_fahrenheit")
        .expect("the conversion tool is advertised");
    assert_eq!(
        converted.call(json!({ "celsius": 100.0 })).await.unwrap(),
        "212 °F"
    );

    drop(tools);
    drop(client);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn invalid_arguments_surface_as_kernel_tool_errors() {
    let server = StdioClient::spawn(server_program(), Vec::<String>::new()).unwrap();
    let client = server.client().clone();
    let tools = client.tools().await.unwrap();
    let weather = tools
        .iter()
        .find(|t| t.spec().name == "get_weather")
        .expect("the weather tool is advertised");

    // `city` is required, so the server rejects this in band.
    let error = weather
        .call(json!({}))
        .await
        .expect_err("missing required argument");
    assert!(matches!(error, ToolError::Execution { .. }));

    drop(tools);
    drop(client);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn legacy_mode_negotiates_with_a_real_child_process() {
    let server = StdioClient::spawn_with(server_program(), Vec::<String>::new(), |client| {
        client.with_mode(Mode::Legacy)
    })
    .unwrap();
    let client = server.client().clone();

    // Our server counters the legacy offer down to 2025-06-18, so discovery is
    // synthesized from the handshake rather than sent as `server/discover`.
    let discovered = client.discover().await.unwrap();
    assert_eq!(
        discovered.fields.supported_versions,
        vec![golden_mcp::protocol::LEGACY_PROTOCOL_VERSION]
    );

    let tools = client.tools().await.unwrap();
    let mut names: Vec<_> = tools.iter().map(|t| t.spec().name.to_string()).collect();
    names.sort();
    assert_eq!(names, vec!["get_weather", "to_fahrenheit"]);

    let converted = tools
        .iter()
        .find(|t| t.spec().name == "to_fahrenheit")
        .expect("the conversion tool is advertised");
    assert_eq!(
        converted.call(json!({ "celsius": 100.0 })).await.unwrap(),
        "212 °F"
    );

    drop(tools);
    drop(client);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn shutdown_reaps_the_child() {
    let server = StdioClient::spawn(server_program(), Vec::<String>::new()).unwrap();
    let client = server.client().clone();
    client.discover().await.unwrap();
    drop(client);
    // No lingering references: the child sees stdin EOF and exits on its own.
    server.shutdown().await.unwrap();
}
