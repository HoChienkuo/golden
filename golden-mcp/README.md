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
  out and are cancelled automatically, and a mid-call request for user input is
  fulfilled through an `ElicitationHandler`.
- **Streamable HTTP** — Both ends also speak the `2026-07-28` Streamable HTTP
  transport (opt-in): the server mounts a POST-only endpoint that merges into any
  axum router, and the client consumes a remote HTTP endpoint. SSE is handled by
  `axum` and `eventsource-stream`, never hand-written.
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

### Serve and consume over HTTP

Streamable HTTP is opt-in so stdio-only users pull in neither axum nor reqwest.
Enable the `http` feature (or just `http-server` / `http-client`):

```toml
[dependencies]
golden-mcp = { version = "0.1", features = ["http"] }
golden-boot = "0.1"
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

The server returns an axum `Router`. Merge it into a Golden application through
the kernel's router-merge hook, so MCP and ordinary web routes share one port:

```rust
use std::sync::Arc;
use golden_mcp::server::{Server, http};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let server = Arc::new(Server::from_registered()?);
    // `run_with` builds the runtime, assembles macro routes, then lets you extend
    // the router before serving. The merged MCP router is not route-validated.
    golden_boot::run_with(8080, async {}, |router| {
        router.merge(http::router(server))
    })?;
    Ok(())
}
```

The endpoint mounts at `/mcp` and accepts **POST only**; GET and DELETE answer
`405`. This revision has no sessions and no standalone stream. By default any
request carrying an `Origin` header is refused (`403`), which blocks DNS-rebinding
against a locally bound server; allow specific origins with
`HttpConfig::with_allowed_origins`. Requests are answered as a single JSON object,
or as an SSE stream scoped to the request when `HttpConfig::with_streaming(true)`
is set. Use `http::router_with(server, config)` to apply a configuration.

The client accepts either response shape automatically:

```rust
use std::sync::Arc;
use golden_mcp::client::Client;

# async fn run() -> Result<(), Box<dyn std::error::Error>> {
let client = Arc::new(Client::http("http://127.0.0.1:8080/mcp")?);
let tools = client.tools().await?;
# Ok(())
# }
```

Supply a configured `reqwest::Client` (authorization headers, proxy, custom TLS
roots) with `Client::http_with`. The `mcp-weather-http` binary in
[`examples/agent-with-mcp`](../examples/agent-with-mcp) serves the weather tools
over HTTP; set `MCP_HTTP_URL` to make the agent example consume them.

## Feature flags

| Feature | Effect |
| --- | --- |
| `default` | Client and server over stdio. |
| `all` | Client and server over both stdio and Streamable HTTP. |
| `server` | Only the server and the stdio server transport. |
| `client` | Only the client, remote tools, and the stdio child-process transport. |
| `http-server` | Adds the Streamable HTTP server (`server` + axum). |
| `http-client` | Adds the Streamable HTTP client (`client` + reqwest + eventsource-stream). |
| `http` | Both HTTP halves. |

HTTP is additive and opt-in: the default build carries no axum or reqwest.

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
over stdio and Streamable HTTP, on both ends, plus legacy `initialize`
compatibility with `2025-06-18` peers.

The client negotiates once per connection: it probes `server/discover` and falls
back to the `initialize` handshake when the server does not know that method.
Pin a dialect with `Client::with_mode(Mode::Stateless | Mode::Legacy)`, or reach
it through `StdioClient::spawn_with`. The stdio server answers `initialize` by
negotiating down to `2025-06-18` and keeps session state in `serve`, so the same
tool logic serves both revisions.

Over HTTP the dialect split is asymmetric: this crate's HTTP **server** answers
only the stateless `2026-07-28` request surface, but still answers the legacy
`initialize` and `ping` handshake so a `2025-06-18` client can negotiate down
and then use its stateless tool requests. The HTTP **client** likewise
negotiates down to a third-party `2025-06-18` HTTP server.

Both ends also have a `ping` liveness probe: `Client::ping` sends one, and the
server answers with an empty result at any point of a session, before
`initialize` too, as that revision allows.

The client fulfills the multi round-trip `input_required` flow: install an
`ElicitationHandler` with `Client::with_elicitation`, and a call that answers
`resultType: "input_required"` is answered and retried, echoing the server's
opaque `requestState` verbatim under a fresh request id. Installing a handler is
also what declares the elicitation capability, so a server may only ask once one
is present; without it, real input requests are a protocol error, while load
shedding (state but no requests) is still retried. Attempts are capped locally
(`Error::TooManyRoundTrips`).

Subscriptions (`subscriptions/listen`) work on both ends. `Client::subscribe`
opens a stream carrying the notification types in a `SubscriptionFilter`; the
first event is the server's acknowledgement, and each `Subscription::next` yields
the changes the server pushes until it closes the stream (dropping the
`Subscription` cancels it). A `tools/list_changed` notification also clears the
client's listing cache, so the next `Client::tools` re-reads it. On the server,
`Server::notify_list_changed` wakes every subscribed stream. Over stdio the
stream is a sequence of frames on the shared connection; over Streamable HTTP it
is an SSE response, regardless of `HttpConfig::with_streaming`.

Over Streamable HTTP the client honors `x-mcp-header`: arguments a tool's
`inputSchema` designates are mirrored into `Mcp-Param-{Name}` headers (Base64
sentinel-encoded when not plain ASCII), and omitted when absent or `null`. A tool
whose annotations violate the specification — a non-token name, a case-insensitive
duplicate, a `number` or composite type, or an annotation not reachable through
`properties` alone — is excluded from `tools/list` and reported on stderr, so one
malformed definition cannot take the usable tools down with it. The server
validates every designated header against the body and answers `400` with
`-32020 HeaderMismatch` on any disagreement; integers compare numerically. A
client that receives a mismatch re-reads the schemas and retries once. Stdio
ignores the annotations entirely.

Resources, prompts and completions are implemented on both ends:
`resources/list`, `resources/templates/list`, `resources/read`, `prompts/list`,
`prompts/get` and `completion/complete`. On the server, install providers with
`Server::with_resources`, `Server::with_prompts` and `Server::with_completions`;
on the client, `Client::resources`, `Client::prompts` and `Client::complete`
issue the requests, and `RemoteResource` wraps a resource as a kernel `Tool` so
an agent can read it. Each capability is advertised in `server/discover` only
when its provider is installed.

Not yet implemented:

- [ ] Server-side production of `input_required`: the kernel tool contract is
      one-shot (`call(args) -> Result<String, ToolError>`), so a tool cannot pause
      mid-execution to ask for input. Only the client half of the flow exists.

Roots, sampling, and logging are deprecated by the specification (SEP-2577) and
are intentionally not implemented.

## License

Licensed under either of [MIT](https://github.com/HoChienkuo/golden/blob/master/LICENSE-MIT) or [Apache-2.0](https://github.com/HoChienkuo/golden/blob/master/LICENSE-APACHE), at your option.