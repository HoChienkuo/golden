# Golden Plan

Roadmap and capability gap analysis for the four user-facing areas:
[agent](#golden-agent), [tools](#golden-tools), [mcp](#golden-mcp), [boot](#golden-boot).

Each section lists what exists, what is missing, and why it matters, grouped by
priority. Checked items are already done.

---

## golden-agent

The agent framework: `#[tool]` declaration, the ReAct agent loop, chat models
(OpenAI, DeepSeek, Anthropic, llama.cpp, Ollama), checkpointer, and store.

### High priority — needed for a production single-agent

- [x] **Context management (compaction):** `Compacting` middleware replaces
  older turns with a single `system` summary when the context budget is
  exceeded, or when the model reports a context-overflow error. Hidden rows use
  `is_context = false` (via `Checkpointer::set_context`) rather than being
  deleted, so the full history stays available for auditing. Turns are grouped
  by `run_id`, the leading system prompt and the most recent `keep_recent_turns`
  turns are kept verbatim, and summaries are produced by a pluggable
  `Summarizer` (`DeterministicSummarizer` by default, `LlmSummarizer` for a
  model-written summary). Triggers: `OnError` / `Ratio` / `Tokens` / `Any`.
  `build_request` now filters by `is_context`.
  - Still open: `CacheExpiry` / `Manual` / `ModelRequested` triggers; an
    `AgentEvent::Compacted` stream event (and a "compaction in progress" event).
- [x] **Model fallback:** `FallbackModel` tries ordered provider/model
  candidates on transient or provider-specific errors (`429`, `5xx`, `401`,
  `403`, `404`, transport), promotes the healthy candidate to the front, and
  streams an `AgentEvent::Fallback` on a switch. `AgentBuilder::fallback_model`
  wires it in; streaming switches only before the first text/reasoning delta.
- [x] **Gemini support:** OpenAI, DeepSeek, Anthropic, llama.cpp, Ollama, and Gemini are
  supported. `GeminiLlm` speaks Google's native `generateContent` API (not the
  OpenAI-compatible layer), verified against Google's proto/SDK: endpoint
  `https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent`
  (streaming adds `?alt=sse`), auth via `x-goog-api-key`, `contents`/`parts` with
  `model` in place of `assistant`, a top-level `systemInstruction`, `toolConfig`
  for tool choice, `thinkingConfig` for reasoning, `parametersJsonSchema` /
  `responseJsonSchema` for JSON Schema, and `thought` parts for the reasoning
  chain. Model list: `GeminiModel` (`gemini-4-carbon`, `gemini-4-neon`,
  `gemini-helium`, `gemini-4-hydrogen`, `gemini-3.8-flash`, `gemini-3.6-flash`, …).

### Medium priority — feature depth

- [ ] **Structured output into a type:** `ResponseFormat::JsonSchema` exists, but
  there is no first-class API that deserializes the assistant output into
  `T: DeserializeOwned`. (Pydantic AI's standout feature.)
- [ ] **RAG / embeddings / text splitting:** absent. This is the ecosystem moat
  of LangChain / LlamaIndex / Haystack.
- [ ] **Stateful tools + human approval:** `ToolSpec.annotations` describes
  approval hints (used for approval prompts, auto-retry, sandbox escalation in
  golden-kernel), but there is no first-class interrupt mechanism that pauses a
  tool call for human approval and resumes it. See the golden-mcp section for the
  related server-side `input_required` producer.
- [ ] **Multi-agent orchestration:** single agent only; no handoff, no subgraph /
  sub-agent nesting.

### Engineering / observability

- [ ] **Tracing / observability:** no built-in OTel/span/metrics; everything relies
  on middleware. Competitors ship tracing panels/integrations.
- [ ] **HTTP / SSE endpoints:** only a library API, no out-of-the-box server
  endpoint.
- [ ] **Time / budget semantics:** `max_steps` is hard; no token budget cap
  (`Usage` is counted but nothing enforces a total budget).

---

## golden-tools

Optional built-in tools: workspace-scoped filesystem and terminal, HTTP fetch,
and document readers (PDF, Office, CSV).

- [ ] TODO

---

## golden-mcp

Model Context Protocol: expose registered tools to MCP hosts over stdio or
Streamable HTTP, and consume remote MCP tools as agent tools.

The crate implements the stateless `2026-07-28` revision directly (no MCP SDK),
plus legacy `2025-06-18` `initialize` compatibility, on both ends.

### Implemented

- [x] **Tool surface:** `server/discover`, paginated `tools/list`, and `tools/call`
  over stdio and Streamable HTTP, on both ends, with `notifications/cancelled`.
- [x] **Resources, prompts, completions:** `resources/list`, `resources/templates/list`,
  `resources/read`, `prompts/list`, `prompts/get`, and `completion/complete` on
  both ends.
- [x] **Streamable HTTP:** POST-only `/mcp` endpoint (with optional SSE) and an
  HTTP client.
- [x] **Client `input_required`:** an `ElicitationHandler` answers multi
  round-trip input requests.
- [x] **Subscriptions:** `subscriptions/listen` on both ends, with
  `tools/list_changed` notifications.
- [x] **Legacy compatibility:** client/server `initialize` negotiation to
  `2025-06-18`; `ping` on both ends.

### Not yet implemented

- [ ] **Server-side `input_required` (MRTR producer):** add a way for a tool to
  suspend mid-call and ask the client for input, plus the callback/hook on
  `Server`; the kernel `Tool` contract is one-shot today.
- [ ] **Subscription coverage for prompts and resources:** honor
  `prompts_list_changed`, `resources_list_changed`, and
  `resource_subscriptions` in the server's `subscriptions/listen` stream; today
  only `tools_list_changed` is produced and the stream closes for the rest.
- [ ] **Change notifications for resources/prompts:** add
  `Server::notify_resources_changed` / `notify_prompts_changed` (and per-resource
  update signaling).
- [ ] **Server-initiated `elicitation/create`:** support reverse requests from
  the server, with handler registration/routing for `METHOD_ELICIT`.
- [ ] **Legacy (`2025-06-18`) surface:** decide whether to document the
  asymmetry (resource/prompt/completion requests error on a legacy session) or
  add legacy coverage.

---

## golden-boot

The user-facing web framework: mapping annotations, `#[golden_boot_application]`
entry point, handler parameter annotations, and response helpers.

- [ ] TODO
