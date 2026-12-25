# GoldenAgent

[中文文档](README_zh.md)

GoldenAgent is the Rust agent framework in [Golden](https://github.com/HoChienkuo/golden).
Register functions with `#[tool]`. The `Agent` runs tools requested by the model and sends the results back.

## Quick start

Add these dependencies to `Cargo.toml` and set `DEEPSEEK_API_KEY` before running the temperature conversion example.

```toml
[dependencies]
golden-agent = "0.1"
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

```rust
use golden_agent::{Agent, ChatRequest, DeepSeekLlm, DeepSeekModel, Message, ToolSet, tool};

/// Convert degrees Celsius to Fahrenheit.
#[tool]
async fn to_fahrenheit(celsius: f64) -> String {
    format!("{} °F", celsius * 1.8 + 32.0)
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let agent = Agent::builder()
        .model(DeepSeekLlm::from_env())
        .request(ChatRequest::new(DeepSeekModel::Flash.as_str()))
        .tools(ToolSet::registered()?)
        .build()?;

    let result = agent
        .invoke(Message::user("Use the tool to convert 20 °C to Fahrenheit."))
        .await?;
    println!("{}", result.text());
    Ok(())
}
```

[More examples](examples)

## Features

- **Models** — Connect to OpenAI, DeepSeek, Anthropic, Gemini, llama.cpp, Ollama, 阿里云百炼, 千问AI and 智谱AI (GLM), and list available models where the provider exposes them.
- **Chat** — Use streaming or non-streaming responses, prompt templates, structured output, reasoning and fast mode. Support varies by model.
- **Tools** — Register functions with `#[tool]` and run tools automatically or in parallel. Optional built-in tools (filesystem, terminal, HTTP fetch, document readers) live in the `golden-tools` crate.
- **History and memory** — Save conversations with `Checkpointer` and long-term memory with `Store`. Both support in-memory storage, SQLite, MySQL and PostgreSQL.
- **Middleware** — Retry requests with `Retry`, adapt system prompts with `DynamicPrompt`, and compact history with `Compacting`.
- **Usage** — Track token counts and context usage per request.

## Roadmap

- [x] History compaction and summaries (`Compacting` middleware)
- [ ] More compaction triggers (`CacheExpiry` / `Manual` / `ModelRequested`) and compaction events
- [ ] Stateful tools and human approval
- [ ] Text splitting, embeddings and retrieval-augmented generation (RAG)
- [ ] Multi-agent orchestration and HTTP / SSE endpoints

MCP support is being developed in the separate [`golden-mcp`](../golden-mcp) crate.

## License

Licensed under either of [MIT](https://github.com/HoChienkuo/golden/blob/master/LICENSE-MIT) or [Apache-2.0](https://github.com/HoChienkuo/golden/blob/master/LICENSE-APACHE), at your option.
