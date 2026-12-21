# Changelog

## Unreleased

## 0.2.0 - 2026-12-21

Golden introduces `golden-mcp` and adopts a shared version for all six crates.
When upgrading, set all direct Golden dependencies to `0.2.0`.

### Breaking changes

- **golden-tools** — `edit_file` now takes 1 to 32 ordered edits. Move
  `old_text` and `new_text` into an `edits` array and keep `path` at the top
  level. Each edit sees the result of the previous one. If any edit fails
  validation, the file stays unchanged. Set `replace_all` on an individual
  edit to replace every match.

  ```json
  {
    "path": "src/main.rs",
    "edits": [{ "old_text": "Hello", "new_text": "Welcome" }]
  }
  ```

- **golden-kernel** — Add `annotations` to `ToolSpec` and `ToolDefinition`
  struct literals. Use `ToolAnnotations::default()` for conservative defaults
  at runtime.
- **golden-agent** — Add `parallel_tool_calls: None` to `ChatRequest` struct
  literals to keep the provider's default behavior.
- **golden-agent** — Patterns that match every field of
  `AgentEvent::ToolResult` must now bind `is_error` or include `..`.
- **golden-macros** — Tools declared with `#[tool]` that return `String` now
  pass the text through verbatim. Remove any extra JSON decoding used to
  unwrap these strings. Other output types still use JSON serialization.

### Added

- **golden-mcp** — Serve registered `#[tool]` functions and use remote MCP
  tools in an agent's `ToolSet`. The default features enable both client and
  server over stdio. Enable `http-client` or `http-server` for Streamable HTTP,
  or `http` for both. The `all` feature includes both transports.
- **golden-mcp** — Support MCP `2026-07-28` discovery, paginated tool listings,
  tool calls, progress notifications, input elicitation, listing cache hints,
  and `x-mcp-header` argument mapping. The stdio server also accepts legacy
  `2025-06-18` initialization. See the [MCP example](examples/agent-with-mcp).
- **golden-boot** — Use `run_with` or `run_fallible_with` to extend the
  assembled Axum router before serving, for example to mount an MCP endpoint.
- **golden-macros** — Declare tool behavior with the `read_only`,
  `destructive`, `idempotent`, and `open_world` flags on `#[tool]`.
- **golden-agent** — Attach a shared `ToolRegistry` with
  `AgentBuilder::tool_registry`. Each model step takes a fresh snapshot.
  Fixed tools and store tools take precedence over registry entries.
- **golden-agent** — Use `ChatRequest::parallel_tool_calls` to control whether
  supported providers may request multiple calls in one turn. Use
  `AgentBuilder::abort_on_tool_error` to stop the run when a tool fails.

### Changed

- **golden-tools** — `read_file` returns up to 400 lines per request and
  reports `next_start` and `total_lines`. The line count can be `null`.
- **golden-tools** — `grep` accepts up to 10 lines of context, limits returned
  text to 64 KiB, and provides hints for empty or truncated results.

### Fixed

- **golden-kernel** — Reject conflicting path parameter names across HTTP
  methods during router assembly.
- **golden-macros** — Validate path variable bindings at compile time, prevent
  generated bindings from shadowing tool arguments, and keep optional
  arguments and raw identifiers consistent with their schemas.
- **golden-agent** — Preserve message names and tool error flags across
  checkpoint restores. Save direct tool results and final answers atomically
  and serialize checkpoint sequence allocation across concurrent writers.
- **golden-agent** — Correct MySQL JSON decoding, PostgreSQL JSONB and boolean
  handling, repeated PostgreSQL migrations, and SQLite namespace pagination.
- **golden-agent** — Preserve direct tool output, concatenate multipart text,
  and bound memory use when reading long SSE lines.
- **golden-tools** — Limit memory growth during batch edits and correct
  `read_file` line counts for oversized lines.

## 0.1.x

Early releases used separate crate versions. This section summarizes the
series as a whole.

- **Web** — Added annotation-based routing, handler parameter extraction,
  application startup, and graceful shutdown on Tokio and Axum.
- **Agents** — Added provider-neutral chat and streaming, a ReAct loop with
  middleware, parallel tool execution, and configurable step limits.
- **Persistence** — Added checkpointing and long-term memory with SQLite,
  MySQL, and PostgreSQL backends.
- **Tools** — Moved the shared tool contract into `golden-kernel` and extracted
  built-in filesystem, terminal, web, document, and spreadsheet tools into
  `golden-tools`.
