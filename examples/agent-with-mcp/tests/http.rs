//! End-to-end coverage of the HTTP client against a real child process.
//!
//! The in-process tests inside `golden-mcp` already prove the protocol over a
//! real TCP socket; this proves the example's wiring: the `mcp-weather-http`
//! binary merges the MCP router into a Golden app through the kernel hook, and a
//! separate process consumes it over Streamable HTTP.

use golden_mcp::client::Client;
use golden_mcp::tool::Tool;
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;

/// Picks a free port by binding briefly, then releasing it for the child to use.
fn free_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

#[tokio::test]
async fn lists_and_calls_tools_over_real_http() {
    let port = free_port();
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_mcp-weather-http"))
        .env("MCP_HTTP_PORT", port.to_string())
        .stdout(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();

    let client = Arc::new(Client::http(format!("http://127.0.0.1:{port}/mcp")).unwrap());

    // Wait for the listener separately so discovery errors aren't retried
    // as startup delays. Bound each connect on platforms with slow refusals.
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                panic!("HTTP server exited before binding: {status}");
            }
            if let Ok(Ok(_)) = tokio::time::timeout(
                Duration::from_millis(250),
                tokio::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port)),
            )
            .await
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("HTTP server did not bind within 30 seconds");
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
    let _ = child.kill().await;
}
