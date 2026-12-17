//! Run with DEEPSEEK_API_KEY set and Ollama listening on its default port.
use std::time::Duration;

use golden_agent::{
    ChatModel, ChatRequest, DeepSeekLlm, DeepSeekModel, FetchTool, HttpConfig, Message, OllamaLlm,
    reqwest,
};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let connect = Duration::from_secs(10);
    let client = reqwest::Client::builder()
        .connect_timeout(connect)
        .build()?;
    let config = HttpConfig::new().timeout(Duration::from_secs(60));
    let deepseek = DeepSeekLlm::new(std::env::var("DEEPSEEK_API_KEY")?)
        .with_http_client(client.clone())
        .with_http_config(config.clone());
    let ollama = OllamaLlm::new()
        .with_http_config(config)
        .with_http_client(client);

    // Fetch accepts arbitrary URLs. Keep credentials off its dedicated client.
    let _fetch = FetchTool::new()
        .with_http_client_builder(reqwest::Client::builder().connect_timeout(connect))?;

    println!("Local models: {:?}", ollama.list_models().await?);
    let request = ChatRequest::new(DeepSeekModel::Flash.as_str())
        .add_message(Message::user("What is 1 + 1?"));
    println!("{}", deepseek.chat(&request).await?.text());
    Ok(())
}
