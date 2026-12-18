use std::time::Duration;

use futures_util::StreamExt;
use golden_agent::{
    ChatModel, ChatRequest, Error, FetchTool, HttpConfig, LlamaCppLlm, Message, OllamaLlm,
    OpenAiLlm, Tool, reqwest,
};
use reqwest::header::{HeaderMap, HeaderValue};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

fn client(marker: &'static str) -> reqwest::Client {
    let mut headers = HeaderMap::new();
    headers.insert("x-transport", HeaderValue::from_static(marker));
    reqwest::Client::builder()
        .no_proxy()
        .default_headers(headers)
        .build()
        .unwrap()
}

const MODELS: &str = r#"{"data":[{"id":"test","context_window":8192}]}"#;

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
async fn chat_stream_and_catalog_use_the_selected_client() {
    let chat = r#"{"id":"1","object":"chat.completion","created":1,"model":"test","choices":[{"index":0,"message":{"role":"assistant","content":"ok"}}]}"#;
    let (url, task) = server(vec![
        ("shared", chat, 0),
        ("shared", "data: [DONE]\n\n", 150),
        ("other", MODELS, 0),
        ("shared", MODELS, 0),
    ])
    .await;
    let shared = client("shared");
    let config = HttpConfig::new().timeout(Duration::from_millis(50));
    let openai = OpenAiLlm::new(&url, "").with_http_client(shared.clone());
    let ollama = OllamaLlm::with_base_url(&url)
        .with_http_client(shared)
        .with_http_config(config);
    let llama = LlamaCppLlm::new(&url)
        .with_http_config(HttpConfig::new())
        .with_http_client(client("other"));
    let request = ChatRequest::new("test").add_message(Message::user("hello"));
    assert_eq!(openai.chat(&request).await.unwrap().text(), "ok");
    assert!(ollama.chat_stream(&request).next().await.is_none());
    assert_eq!(
        llama.list_models().await.unwrap()[0].context_window,
        Some(8192)
    );
    assert_eq!(openai.list_models().await.unwrap()[0].id, "test");
    task.await.unwrap();
}

#[tokio::test]
async fn non_streaming_timeout_survives_both_builder_orders() {
    for first in [true, false] {
        let (url, task) = server(vec![("custom", MODELS, 200)]).await;
        let config = HttpConfig::new().timeout(Duration::from_millis(75));
        let llm = OpenAiLlm::new(url, "");
        let llm = if first {
            llm.with_http_client(client("custom"))
                .with_http_config(config)
        } else {
            llm.with_http_config(config)
                .with_http_client(client("custom"))
        };
        assert!(matches!(llm.list_models().await, Err(Error::Request(e)) if e.is_timeout()));
        task.await.unwrap();
    }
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
        Err(golden_agent::ToolError::Execution { .. })
    ));
    task.await.unwrap();
}
