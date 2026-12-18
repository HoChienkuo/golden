#![cfg(feature = "fetch")]
use golden_tools::{FetchTool, Tool};
use reqwest::header::{HeaderMap, HeaderValue};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

async fn server(
    responses: Vec<(&'static str, &'static str, u64)>,
) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        for (marker, body, delay_ms) in responses {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut lines = BufReader::new(&mut socket).lines();
            let mut found = false;
            while let Some(line) = lines.next_line().await.unwrap() {
                if line.is_empty() {
                    break;
                }
                found |= line.eq_ignore_ascii_case(&format!("x-transport: {marker}"));
            }
            assert!(found, "missing transport header {marker}");
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(reply.as_bytes()).await;
        }
    });
    (url, task)
}

#[tokio::test]
async fn fetch_uses_custom_builder_and_retains_timeout() {
    let (url, task) = server(vec![("fetch", "late", 200)]).await;
    let mut headers = HeaderMap::new();
    headers.insert("x-transport", HeaderValue::from_static("fetch"));
    let tool = FetchTool::new()
        .with_http_client_builder(
            reqwest::Client::builder()
                .no_proxy()
                .default_headers(headers),
        )
        .unwrap();
    let result = tool
        .call(serde_json::json!({"url":url,"timeout_ms":75}))
        .await;
    assert!(matches!(
        result,
        Err(golden_tools::ToolError::Other { source,.. }) if source.downcast_ref::<reqwest::Error>().is_some_and(reqwest::Error::is_timeout)
    ));
    task.await.unwrap();
}
