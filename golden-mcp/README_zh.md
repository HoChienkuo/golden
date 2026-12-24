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
  请求超时后会自动取消；调用中途索取用户输入时，由 `ElicitationHandler` 应答。
- **Streamable HTTP** — 两端还支持 `2026-07-28` 的 Streamable HTTP 传输（按需启用）：
  服务端挂载一个仅接受 POST 的端点，可合并进任意 axum router；客户端消费远端 HTTP
  端点。SSE 由 `axum` 与 `eventsource-stream` 处理，绝不手写帧。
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

### 通过 HTTP 暴露与消费

Streamable HTTP 按需启用，只用 stdio 的用户不会引入 axum 或 reqwest。
启用 `http` feature（或单独的 `http-server` / `http-client`）：

```toml
[dependencies]
golden-mcp = { version = "0.1", features = ["http"] }
golden-boot = "0.1"
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

服务端返回一个 axum `Router`。通过内核的 router-merge 钩子把它合并进 Golden 应用，
让 MCP 与普通 web 路由共用一个端口：

```rust
use std::sync::Arc;
use golden_mcp::server::{Server, http};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let server = Arc::new(Server::from_registered()?);
    // `run_with` 构建运行时、装配宏路由，然后在服务前让你扩展 router。
    // 合并进来的 MCP router 不参与路由校验。
    golden_boot::run_with(8080, async {}, |router| {
        router.merge(http::router(server))
    })?;
    Ok(())
}
```

端点默认挂载在 `/mcp`，**仅接受 POST**；GET 与 DELETE 返回 `405`。该修订版没有会话，
也没有独立流。默认拒绝任何携带 `Origin` 头的请求（`403`），以阻断针对本地绑定服务器的
DNS-rebinding 攻击；可用 `HttpConfig::with_allowed_origins` 放行特定来源。请求默认以单个
JSON 对象应答，设置 `HttpConfig::with_streaming(true)` 后则以限定于该请求的 SSE 流应答。
用 `http::router_with(server, config)` 应用配置。

客户端会自动接受两种应答形态：

```rust
use std::sync::Arc;
use golden_mcp::client::Client;

# async fn run() -> Result<(), Box<dyn std::error::Error>> {
let client = Arc::new(Client::http("http://127.0.0.1:8080/mcp")?);
let tools = client.tools().await?;
# Ok(())
# }
```

用 `Client::http_with` 传入自行配置的 `reqwest::Client`（授权头、代理、自定义 TLS 根）。
[`examples/agent-with-mcp`](../examples/agent-with-mcp) 中的 `mcp-weather-http` 二进制
通过 HTTP 提供天气工具；设置 `MCP_HTTP_URL` 即可让 agent 示例消费它们。

## Feature 开关

| Feature | 作用 |
| --- | --- |
| `default` | 启用 stdio 客户端和服务端。 |
| `all` | 启用 stdio 和 Streamable HTTP 的客户端和服务端。 |
| `server` | 仅服务端与 stdio 服务端传输。 |
| `client` | 仅客户端、远端工具与 stdio 子进程传输。 |
| `http-server` | 增加 Streamable HTTP 服务端（`server` + axum）。 |
| `http-client` | 增加 Streamable HTTP 客户端（`client` + reqwest + eventsource-stream）。 |
| `http` | 同时启用 HTTP 两端。 |

HTTP 是叠加且按需启用的：默认构建不含 axum 或 reqwest。

```toml
golden-mcp = { version = "0.1", default-features = false, features = ["client"] }
```

## 错误

传输与协议失败以 `golden_mcp::Error` 呈现。通过内核 `Tool` 契约调用远端工具时，
失败会被翻译为 `ToolError`：带内 `isError` 结果变为 `ToolError::Execution`；
传输/协议失败变为 `ToolError::Other`，内部包裹的类型化 `golden_mcp::Error`
仍可通过 `source()` 取回。

## 范围与规划

已实现：stdio 与 Streamable HTTP 之上、两端的工具面（`server/discover`、`tools/list`、
`tools/call`），以及与 `2025-06-18` 对端兼容的旧版 `initialize`。

客户端每条连接只协商一次：先探测 `server/discover`，若服务器不认识该方法则回退到
`initialize` 握手。可用 `Client::with_mode(Mode::Stateless | Mode::Legacy)` 固定方言，
或通过 `StdioClient::spawn_with` 设置。stdio 服务端在应答 `initialize` 时协商降级到
`2025-06-18`，会话状态保存在 `serve` 中，因此同一套工具逻辑同时服务两个修订版。

HTTP 上的方言支持是不对称的：本 crate 的 HTTP **服务端**只提供 `2026-07-28` 的无状态请求面，
但仍会应答旧版的 `initialize` 与 `ping` 握手，因此 `2025-06-18` 客户端可以协商降级后再使用无状态
工具请求；HTTP **客户端**同样能向下协商到第三方的 `2025-06-18` HTTP 服务器。

两端都提供 `ping` 存活探针：`Client::ping` 发送一个，服务端在会话的任何时点都会以空结果应答
（包括 `initialize` 之前），正如该修订版所允许的。

客户端已实现多轮 `input_required` 流程：用 `Client::with_elicitation` 安装
`ElicitationHandler` 后，若某次调用返回 `resultType: "input_required"`，客户端会应答并
重试，原样回传服务器的不透明 `requestState`，且每次重试用新的请求 id。安装 handler 同时
也是声明 elicitation 能力的前提，因此只有装了 handler 服务器才可以索取输入；没有 handler
时，真正的输入请求会作为协议错误上报，而负载卸减（只有 state、没有请求）仍会重试。
重试次数有本地上限（`Error::TooManyRoundTrips`）。

订阅（`subscriptions/listen`）两端都已实现。`Client::subscribe` 按 `SubscriptionFilter`
打开一条通知流：首个事件是服务器的确认（acknowledgement），之后每次 `Subscription::next`
返回服务器推送的变更，直到服务器关闭流（丢弃 `Subscription` 即取消）。收到
`tools/list_changed` 通知还会清掉客户端的列表缓存，使下次 `Client::tools` 重新读取。
服务端用 `Server::notify_list_changed` 唤醒所有已订阅的流。stdio 上该流是共享连接上的
一串帧；Streamable HTTP 上则是 SSE 响应（无论 `HttpConfig::with_streaming` 如何）。

在 Streamable HTTP 上，客户端支持 `x-mcp-header`：工具 `inputSchema` 中标注的参数会被
镜像到 `Mcp-Param-{Name}` 头（非纯 ASCII 时用 Base64 sentinel 编码），参数缺失或为 `null`
时则省略该头。若注解违反规范——名称不是 HTTP token、大小写不敏感重复、类型为 `number`
或复合类型、或者注解无法仅经 `properties` 链静态到达——该工具会从 `tools/list` 中剔除
并在 stderr 上报，因此一个畸形定义不会连带干掉其他可用工具。服务端会把每个被标注的头
与 body 比对，不一致时回 `400` 与 `-32020 HeaderMismatch`；整数按数值比较。客户端收到
mismatch 后会重读 schema 并重试一次。stdio 完全忽略这些注解。

Resources、prompts 与 completions 两端都已实现：`resources/list`、
`resources/templates/list`、`resources/read`、`prompts/list`、`prompts/get` 与
`completion/complete`。服务端用 `Server::with_resources`、`Server::with_prompts`、
`Server::with_completions` 安装提供者；客户端用 `Client::resources`、
`Client::prompts`、`Client::complete` 发起请求，`RemoteResource` 还把资源包成
内核 `Tool` 供 agent 读取。只有安装了对应提供者时，`server/discover` 才会通告该能力。

尚未实现：

- [ ] 服务端产出 `input_required`：内核工具契约是一次性的
      （`call(args) -> Result<String, ToolError>`），工具无法在执行中途暂停去索取输入。
      目前只有该流程的客户端一侧。

Roots、sampling 与 logging 已被规范弃用（SEP-2577），有意不实现。

## 许可证

在你选择的任一许可证下授权：[MIT](https://github.com/HoChienkuo/golden/blob/master/LICENSE-MIT) 或 [Apache-2.0](https://github.com/HoChienkuo/golden/blob/master/LICENSE-APACHE)。