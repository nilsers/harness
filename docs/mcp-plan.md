# Plan: MCP (Model Context Protocol) Support for harness

Status: implemented
Scope: add support for MCP servers as dynamic tools alongside `bash` and `execute_code`.

Current-code context: tools are a fixed enum (`ToolKind::Bash`/`ExecuteCode`) in
`src/tool/mod.rs`, dispatched in `src/agent/turn.rs`. MCP adds dynamic tools, so the core
change is to make tool dispatch data-driven.

## 1. Architecture overview

Each MCP server is a child process using JSON-RPC 2.0 over stdio. The harness speaks
`initialize` -> `tools/list` -> `tools/call`. Server tools appear to the model as regular
tools, prefixed with the server name: `mcp_<server>_<tool>`.

```
src/mcp/
  mod.rs      — McpManager: start servers, aggregate tools, dispatch calls
  client.rs   — JSON-RPC framing over stdio (newline-delimited, per spec)
  config.rs   — load server definitions from config files
  types.rs    — McpTool (name, description, input_schema), McpServerSpec, wire types
  tests.rs    — mock server process + unit tests
```

Dependency: `rmcp` crate (official Rust SDK, handles framing/sessions) — or hand-rolled
JSON-RPC if we want zero deps. Recommend `rmcp` to avoid protocol edge cases.

## 2. Configuration (`src/config.rs` + config file)

Follow the `components.json` pattern (project + global dirs):

- `~/.harness/mcp.json` and `.harness/mcp.json` (project wins on name conflict).
- Merge with CLI flag `--mcp-config <path>` and env override `HARNESS_MCP=server1,server2`.

```json
{
  "mcpServers": {
    "github": {
      "command": "npx",
      "args": ["-y", "@modelcontextprotocol/server-github"],
      "env": { "GITHUB_TOKEN": "${GITHUB_TOKEN}" },
      "timeout_secs": 30,
      "disabled": false
    }
  }
}
```

- Support `${VAR}` expansion in `env` values (reuse scrubbing rules from
  `src/guardrails/mod.rs` — never log secrets).
- `McpServerSpec` enum (illegal states unrepresentable): `Stdio { command, args, env }`
  now; `Http { url }` as a later variant.

## 3. Lifecycle (`src/mcp/mod.rs`)

- `McpManager::start_all(specs)` at startup (in `main.rs` wiring, before `Agent`
  construction):
  - Spawn each server, send `initialize`, wait with timeout, run `tools/list`.
  - Collect `ToolDefinition`s + a dispatch table `HashMap<String, (server, tool)>`.
  - A failed server must not block startup. Log the error, mark server down, continue.
- `McpManager::call(server, tool, args_json)` — send `tools/call`, clamp timeout to
  existing `MAX_TIMEOUT_SECS`, kill server if it hangs or dies.
- Shutdown: kill all servers on exit (tie into existing TUI cleanup path in
  `src/tui/mod.rs`). Handle server crash mid-session: drop its tools, report to model on
  next call.

## 4. Agent integration (`src/agent/`, `src/tool/`)

The biggest refactor:

- **Generalize `ToolKind`**: keep `ToolKind` for builtin tools, add `ToolRoute` enum:
  `Builtin(ToolKind) | Mcp { server: String, tool: String }`. In `src/agent/turn.rs`
  (~line 489), replace `ToolKind::from_name` with a resolver over
  `builtin_definitions + mcp_definitions`.
- **Agent gains `Arc<McpManager>`** (or a `ToolResolver` trait so tests can inject a mock
  — matches existing mock `LlmClient` test style).
- `tool_definitions()` call at `src/agent/turn.rs:294` becomes `all_tool_definitions()`
  = builtin + MCP tools.
- MCP tool calls execute JSON args directly (no `BashArgs`/`ExecuteCodeArgs` parsing);
  result content (text/image) maps to `ToolOutput` via a new formatter. Reuse
  `truncate_output` and spill-to-log for large results (`next_spill_log_path`).
- Keep the "every tool_call gets a matching tool response" invariant, including on cancel
  and doom-loop skip.

## 5. Safety & guardrails

- MCP tool calls route through existing approval flow (`ApprovalDecision`) when
  `--confirm` is set, at least for servers marked `"requires_approval": true`.
- Plan Mode: MCP tools read-only allowlist per server metadata; simplest v1: all MCP
  tools blocked in Plan Mode except those flagged `read_only`.
- Tool-name collisions: prefixing (`mcp_<server>_<tool>`) prevents clash with
  `bash`/`execute_code`. Validate MCP tool names match `[a-zA-Z0-9_-]{1,64}` (OpenAI
  limit); sanitize on collision.
- Token budget: MCP schemas count toward compaction via existing
  `estimate_tools_tokens`. Warn when tool schema tokens exceed a threshold (e.g., 20% of
  context window) with many servers enabled.

## 6. TUI / UX

- `/mcp` slash command in `src/tui/commands.rs`: list servers, status (up/down), tool
  counts, last error.
- Tool band rendering in `src/ui/transcript_item.rs`: MCP calls show as
  `server · tool` with args summary.
- Startup: log MCP failures to debug log (`src/debug_log.rs`) and a status line in the
  welcome screen.

## 7. Testing

- Unit tests: JSON-RPC framing against a fake stdio server (small script in
  `tests/fixtures/`), split chunks, malformed responses, server crash mid-call, timeout
  kill.
- Integration test: `Agent` with a mock `LlmClient` + mock MCP manager — verify tool
  routing, approval, dangling-call repair, doom-loop skip sends matching response.
- UTF-8 boundary safety in output formatting (same rules as existing tool tests).

## 8. Rollout order

1. `src/mcp/` client + config loading, standalone tests (no agent wiring).
2. Manager start/stop + `/mcp` status command (read-only visibility).
3. Agent tool-routing refactor + MCP calls in normal mode.
4. Guardrails: approvals, Plan Mode policy, token budgets.
5. Docs, CHANGELOG entry, `feat(mcp): ...` commit -> MINOR bump.

## Open questions

- Use `rmcp` crate or hand-rolled JSON-RPC? (Recommend `rmcp`.)
- Streamable HTTP transport now or stdio-only for v1? (Recommend stdio-only.)
- Auto-restart crashed servers, or fail once and drop? (Recommend fail once + `/mcp`
  shows error.)
