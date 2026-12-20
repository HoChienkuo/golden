# golden-mcp

[中文文档](README_zh.md)

Model Context Protocol (MCP) support for [Golden](https://github.com/HoChienkuo/golden).
Expose tools registered with `#[tool]` to MCP hosts, and consume remote MCP tools as
kernel `Tool` values that an agent calls like any local tool.

The protocol is implemented directly against MCP version `2026-07-28` (the stateless
revision: no handshake, no session, capabilities declared per request). There is no
MCP SDK dependency.

## Features

- **Server** — Serve every statically registered `#[tool]` over stdio:
  `server/discover`, paginated `tools/list`, and `tools/call` with concurrent
  execution and `notifications/cancelled` support. Tool failures are reported
  in band (`isError`), protocol problems as JSON-RPC errors.
- **Client** — Spawn an MCP server as a child process, list its tools, and call
  them. Each remote tool implements the kernel `Tool` contract, so it plugs
  straight into `golden-agent`'s `ToolSet` with no adapter code. Requests time
  out and are cancelled automatically.
- **Tool macro host** — An application that depends only on `golden-mcp` can
  register tools with `#[tool]`, exactly like one depending on `golden-agent`.

## Quick start

### Serve your tools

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

### Consume remote tools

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

    let result = agent.invoke(Message::user("Convert 20 °C to Fahrenheit.")).await?;
    println!("{}", result.text());

    // Drop the agent (and thus the tools) before shutting down, so the child
    // sees stdin EOF and exits gracefully.
    drop(agent);
    server.shutdown().await?;
    Ok(())
}
```

A runnable pair of binaries lives in
[`examples/agent-with-mcp`](../examples/agent-with-mcp).

## Feature flags

| Feature | Effect |
| --- | --- |
| `all` (default) | Both halves. |
| `server` | Only the server and the stdio server transport. |
| `client` | Only the client, remote tools, and the stdio child-process transport. |

```toml
golden-mcp = { version = "0.1", default-features = false, features = ["client"] }
```

## Errors

Transport and protocol failures surface as `golden_mcp::Error`. When a remote
tool is called through the kernel `Tool` contract, failures are translated to
`ToolError`: an in-band `isError` result becomes `ToolError::Execution`, and a
transport/protocol failure becomes `ToolError::Other` wrapping the typed
`golden_mcp::Error` (still reachable through `source()`).

## Scope and roadmap

Implemented: the tool surface (`server/discover`, `tools/list`, `tools/call`)
over stdio, on both ends, plus legacy `initialize` compatibility with
`2025-06-18` peers.

The client negotiates once per connection: it probes `server/discover` and falls
back to the `initialize` handshake when the server does not know that method.
Pin a dialect with `Client::with_mode(Mode::Stateless | Mode::Legacy)`, or reach
it through `StdioClient::spawn_with`. The server answers `initialize` by
negotiating down to `2025-06-18` and keeps session state in `serve`, so the same
tool logic serves both revisions.

Not yet implemented:

- [ ] Streamable HTTP transport
- [ ] Subscriptions (`subscriptions/listen`) and change notifications
- [ ] Multi round-trip `input_required` (elicitation) flows
- [ ] Resources, prompts, and completions

Roots, sampling, and logging are deprecated by the specification (SEP-2577) and
are intentionally not implemented.

## License

Licensed under either of [MIT](https://github.com/HoChienkuo/golden/blob/master/LICENSE-MIT) or [Apache-2.0](https://github.com/HoChienkuo/golden/blob/master/LICENSE-APACHE), at your option.