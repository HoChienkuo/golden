# GoldenAgent

[English](README.md)

GoldenAgent 是 [Golden](https://github.com/HoChienkuo/golden) 的 Rust Agent 框架。用 `#[tool]` 将函数注册为工具，`Agent` 负责执行模型请求的工具并将结果回传给模型。

## 快速开始

在 `Cargo.toml` 中添加依赖，设置环境变量 `DEEPSEEK_API_KEY`，再运行以下温度换算示例。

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

[更多示例](examples)

## 功能

- **模型接入**：OpenAI、DeepSeek、Anthropic、Gemini、llama.cpp、Ollama、阿里云百炼、千问AI 和智谱AI（GLM），支持查询模型列表（部分服务商提供）。
- **对话**：流式与非流式响应、提示词模板、结构化输出、推理模式和快速模式。具体能力取决于模型。
- **工具调用**：`#[tool]` 注册、自动调用与并行执行；可选的内置工具（文件系统、终端、HTTP 抓取、文档读取）位于 `golden-tools` crate。
- **会话与记忆**：`Checkpointer` 保存会话历史，`Store` 管理长期记忆。两者均支持内存、SQLite、MySQL 和 PostgreSQL。
- **中间件**：支持重试（`Retry`）、动态提示词（`DynamicPrompt`）和历史压缩（`Compacting`）。
- **用量统计**：查看每次请求的 Token 用量和上下文占用率。

## 规划

- [x] 历史压缩与摘要（`Compacting` 中间件）
- [ ] 更多压缩触发（`CacheExpiry` / `Manual` / `ModelRequested`）与压缩事件
- [ ] 有状态工具与人工审批
- [ ] 文本切分、向量嵌入与检索增强生成（RAG）
- [ ] 多 Agent 编排与 HTTP / SSE 接口

MCP 支持在独立的 [`golden-mcp`](../golden-mcp) crate 中开发。

## 许可证

在你选择的任一许可证下授权：[MIT](https://github.com/HoChienkuo/golden/blob/master/LICENSE-MIT) 或 [Apache-2.0](https://github.com/HoChienkuo/golden/blob/master/LICENSE-APACHE)。
