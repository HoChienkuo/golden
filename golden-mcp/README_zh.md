# golden-mcp

[English Docs](README.md)

[Golden](https://github.com/HoChienkuo/golden) 的 Model Context Protocol（MCP）支持。
把用 `#[tool]` 注册的工具暴露给 MCP 宿主，也把远端 MCP 工具变成内核 `Tool` 值——
Agent 调用它们与调用本地工具完全一致。

协议直接按 MCP `2026-07-28` 版本实现（无状态修订版：无握手、无会话，能力在每次请求中声明），
不依赖任何 MCP SDK。

## 功能

- **服务端** — 通过 stdio 提供所有静态注册的 `#[tool]`：`server/discover`、
  分页的 `tools/list`、并发执行且支持 `notifications/cancelled` 的 `tools/call`。
  工具执行失败以带内方式上报（`isError`），协议问题则以 JSON-RPC 错误返回。
- **客户端** — 把 MCP 服务器作为子进程启动，列出并调用其工具。每个远端工具都实现
  内核 `Tool` 契约，无需任何适配代码即可接入 `golden-agent` 的 `ToolSet`。
  请求超时后会自动取消。
- **工具宏宿主** — 只依赖 `golden-mcp` 的应用也能用 `#[tool]` 注册工具，
  与依赖 `golden-agent` 的应用完全一样。

## 快速开始

### 暴露你的工具

```toml
[dependencies]
golden-mcp = "0.1"
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

```rust
use std::sync::Arc;
use golden_mcp::server::{Server, serve};
use golden_mcp::transport::stdio_server;
use golden_mcp::tool;

/// Convert degrees Celsius to Fahrenheit.
#[tool]
async fn to_fahrenheit(celsius: f64) -> String {
    format!("{} °F", celsius * 1.8 + 32.0)
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let server = Arc::new(Server::from_registered()?);
    serve(stdio_server(), server).await?;
    Ok(())
}
```

### 消费远端工具

```toml
[dependencies]
golden-agent = "0.1"
golden-mcp = "0.1"
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

```rust
use golden_agent::{Agent, ChatRequest, DeepSeekLlm, DeepSeekModel, Message, ToolSet};
use golden_mcp::client::StdioClient;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let server = StdioClient::spawn("my-mcp-server", ["--stdio"])?;
    let tools = server.client().tools().await?;

    let mut set = ToolSet::new();
    for tool in tools {
        set = set.with_tool(tool);
    }

    let agent = Agent::builder()
        .model(DeepSeekLlm::from_env())
        .request(ChatRequest::new(DeepSeekModel::Flash.as_str()))
        .tools(set)
        .build()?;

    let result = agent.invoke(Message::user("把 20 °C 换算成华氏度。")).await?;
    println!("{}", result.text());

    // 先丢弃 Agent（连同工具），再关闭连接，
    // 子进程才能看到 stdin EOF 并优雅退出。
    drop(agent);
    server.shutdown().await?;
    Ok(())
}
```

可直接运行的双二进制示例见
[`examples/agent-with-mcp`](../examples/agent-with-mcp)。

## Feature 开关

| Feature | 作用 |
| --- | --- |
| `all`（默认） | 同时启用两端。 |
| `server` | 仅服务端与 stdio 服务端传输。 |
| `client` | 仅客户端、远端工具与 stdio 子进程传输。 |

```toml
golden-mcp = { version = "0.1", default-features = false, features = ["client"] }
```

## 错误

传输与协议失败以 `golden_mcp::Error` 呈现。通过内核 `Tool` 契约调用远端工具时，
失败会被翻译为 `ToolError`：带内 `isError` 结果变为 `ToolError::Execution`；
传输/协议失败变为 `ToolError::Other`，内部包裹的类型化 `golden_mcp::Error`
仍可通过 `source()` 取回。

## 范围与规划

已实现：stdio 之上、两端的工具面（`server/discover`、`tools/list`、`tools/call`），
以及与 `2025-06-18` 对端兼容的旧版 `initialize`。

客户端每条连接只协商一次：先探测 `server/discover`，若服务器不认识该方法则回退到
`initialize` 握手。可用 `Client::with_mode(Mode::Stateless | Mode::Legacy)` 固定方言，
或通过 `StdioClient::spawn_with` 设置。服务器在应答 `initialize` 时协商降级到
`2025-06-18`，会话状态保存在 `serve` 中，因此同一套工具逻辑同时服务两个修订版。

尚未实现：

- [ ] Streamable HTTP 传输
- [ ] 订阅（`subscriptions/listen`）与变更通知
- [ ] 多轮 `input_required`（elicitation）流程
- [ ] Resources、prompts 与 completions

Roots、sampling 与 logging 已被规范弃用（SEP-2577），有意不实现。

## 许可证

在你选择的任一许可证下授权：[MIT](https://github.com/HoChienkuo/golden/blob/master/LICENSE-MIT) 或 [Apache-2.0](https://github.com/HoChienkuo/golden/blob/master/LICENSE-APACHE)。