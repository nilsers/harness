# MCP (Model Context Protocol) Support for harness

Status: implemented (stdio + Streamable HTTP + OAuth 2.1)
Scope: support user-configured local and remote MCP servers as dynamic tools alongside builtin `bash` and `execute_code`.

## 1. Architecture overview

`harness` supports two MCP transports:
- **Stdio (`2024-11-05`)**: dedicated child process group speaking newline-delimited JSON-RPC 2.0 over stdin/stdout.
- **Streamable HTTP (`2025-03-26`)**: HTTP `POST`/`DELETE` with `Mcp-Session-Id` tracking, `application/json` and `text/event-stream` SSE responses, static `Authorization` headers, or full OAuth 2.1 PKCE + Dynamic Client Registration (`plans/mcp-oauth.md`).

Server tools are exposed to the model as OpenAI function tools named `mcp_<server>_<tool>`, sanitized and deduplicated to match `[a-zA-Z0-9_-]{1,64}`.

```
src/mcp/
  mod.rs        — McpManager: concurrent startup, RwLock tool index, live login/logout reload, dispatch
  client.rs     — Unified McpServer over Stdio and Streamable HTTP, 401 refresh/retry, 404 session recovery
  http.rs       — HttpTransport abstraction, ReqwestTransport, and SSE JSON-RPC frame parser
  config.rs     — Config discovery, merging, disabling, ${VAR} expansion, and HTTPS/loopback URL validation
  oauth/
    mod.rs      — OAuth module exports
    store.rs    — ~/.harness/mcp-auth.json (0600) atomic credential store & per-server refresh/login locks
    flow.rs     — RFC 9728/8414 discovery, DCR, PKCE S256, loopback callback, browser launch, paste fallback
    tests.rs    — OAuth & Streamable HTTP unit and end-to-end tests
  tests.rs      — Fake Python stdio MCP servers + unit/integration tests
```

## 2. Configuration (`src/config.rs` + `src/mcp/config.rs`)

Follows the `components.json` global + project layering pattern:

- `~/.harness/mcp.json` (global) merged with `.harness/mcp.json` (project wins on name conflict).
- `--mcp-config <path>` (`HARNESS_MCP_CONFIG`) merges an additional config file on top.
- `--mcp-servers <csv>` (`HARNESS_MCP=server1,server2`) filters active servers by name.
- Setting `"disabled": true` in a higher-precedence file removes a server inherited from a lower-precedence file.

```json
{
  "mcpServers": {
    "github": {
      "command": "npx",
      "args": ["-y", "@modelcontextprotocol/server-github"],
      "env": { "GITHUB_TOKEN": "${GITHUB_TOKEN}" },
      "timeout_secs": 30,
      "requires_approval": true,
      "read_only": false,
      "disabled": false
    },
    "remote_docs": {
      "url": "https://mcp.example.com/mcp",
      "read_only": true
    }
  }
}
```

- **Environment & header security**:
  - For `Stdio`, sensitive parent environment variables (`is_sensitive_env_var` in `src/guardrails/mod.rs`) are scrubbed from the child process first, and only explicit `env` entries from `mcp.json` (with `${VAR}` expansion) are injected into that server.
  - For `Http`, `https://` is required for all non-loopback hosts (`http://` is permitted only on `127.0.0.0/8`, `[::1]`, and `localhost`). `${VAR}` expansion applies to `url`, `headers`, and optional `oauth` client overrides. If an `Authorization` header is present in `headers`, `HttpAuth::StaticHeader` is used; otherwise `HttpAuth::OAuth` manages tokens in `~/.harness/mcp-auth.json` (`0600`).
  - Environment values, headers, and OAuth tokens are redacted from `Debug` formatting and never written to debug logs.

## 3. Lifecycle (`src/mcp/mod.rs`, `src/mcp/client.rs`)

- **Concurrent startup**: `McpManager::from_config` spawns all configured servers concurrently (`join_all`) before `Agent` execution so slow or broken servers do not serialize boot latency.
- **Non-fatal failures & diagnostics**: Failed servers never block startup. `stderr` lines are captured into a bounded ring buffer and `debug_log` (`mcp.stderr`) without touching the TUI terminal, and the failure reason is surfaced in `/mcp` and the welcome screen.
- **Error distinction**:
  - JSON-RPC protocol errors (`"error": {"code": ..., "message": ...}`, such as `-32602` invalid arguments) are reported to the model as tool errors *without* killing the server.
  - Transport failures (EOF, broken pipe, request timeout) record the error + `stderr` tail, kill the server's process group (`kill -KILL -<pgid>`), and mark the server `down`.
- **Mid-session crash handling**: `Agent` refreshes active tool definitions each round; if a server crashes mid-session, its tools are omitted from subsequent LLM requests, while stale calls return a clear server-down error message.
- **Shutdown**: `McpManager::shutdown()` (and `Drop` on `McpServer`) kills all server process groups on TUI or headless exit.

## 4. Agent & Session Integration (`src/agent/`, `src/tool/`, `src/session.rs`)

- **Routing**: `ToolKind` remains the enum for builtin tools (`Bash`, `ExecuteCode`); `ToolRoute` (`Builtin(ToolKind) | Mcp { wire_name, server, tool }`) routes dynamic MCP calls while preserving backward-compatible serde deserialization for pre-`v0.11.0` saved sessions that serialized bare `"Bash"` / `"ExecuteCode"` strings.
- **Output bounds**: MCP tool outputs pass through `sanitize_terminal_output` and `truncate_output_with_spill` (bounded to `budgets.max_output_bytes`, spilling up to `MAX_SPILL_BYTES` via `next_spill_log_path`). Binary resource blobs are summarized rather than dumped raw into context.
- **Protocol invariant**: Every `tool_call` receives a matching `tool` message, including on JSON parse error, approval decline, Plan Mode block, timeout, or doom-loop skip.

## 5. Safety & Guardrails

- **Approvals**:
  - In `Confirm` mode (`--confirm`), all MCP tool calls prompt via `RequestApproval`.
  - In `Auto` mode, servers marked `"requires_approval": true` *still* require explicit user approval before each call.
- **Plan Mode**: MCP tools are blocked in Plan Mode (emitting `ToolBlockedInPlanMode`) unless their server is configured with `"read_only": true`, in which case calls execute and are prefixed with `Plan Mode (read-only):`.
- **Tool-name sanitization**: Names are sanitized to `[a-zA-Z0-9_-]{1,64}` (`mcp_<server>_<tool>`) and deterministically deduplicated (`_2`, `_3`, ...) against builtin tools and other MCP tools.
- **Token budget**: Active MCP tool schemas are tracked in `Agent::current_tool_definitions` across turns and compactions (`estimate_tools_tokens`). When tool schemas exceed 20% of the model's context window, `harness` logs and emits a one-time warning suggesting `HARNESS_MCP`.

## 6. TUI & CLI UX

- `/mcp` slash command (`src/tui/commands/misc_cmds.rs`):
  - `/mcp` or `/mcp list`: lists configured servers, status (`up (N tools)`, `needs sign-in — run /mcp login <name>`, or `down (<error>)`), policy flags (`requires-approval`, `read-only`), and sanitized wire tool names.
  - `/mcp login <name> [--no-browser]`: runs non-blocking OAuth 2.1 PKCE sign-in, reconnects the server, and hot-reloads its tools into the active session (supports pasting the localhost redirect URL directly into the prompt or `/mcp callback <url>` over SSH, and `/mcp cancel`).
  - `/mcp logout <name>`: terminates the HTTP session, deletes stored OAuth credentials, and returns the server to `needs sign-in`.
- CLI subcommands (`harness mcp list`, `harness mcp login <name> [--no-browser] [--timeout <secs>]`, `harness mcp logout <name>`) for headless/SSH workflows.
- Transcript tool bands (`src/ui/transcript_item.rs`): render MCP calls as `<server> · <tool>` with a concise `key=value` JSON argument summary.
- Welcome card (`src/ui/welcome.rs`): displays an `MCP` summary row when servers are configured, highlighting connected tools, servers needing sign-in, and startup failures.

## 7. Resolved Design Decisions

- **SDK vs. zero-dep JSON-RPC**: Built focused zero-new-dependency stdio and Streamable HTTP JSON-RPC clients (`src/mcp/client.rs`, `src/mcp/http.rs`, `src/mcp/oauth/`) using `tokio` + `reqwest` + `serde_json` + `src/crypto` to keep compile times fast and process-group/security invariants explicit.
- **Transports**: Both `Stdio` (`command`) and Streamable `Http` (`url`) are supported in v1, with OAuth 2.1 PKCE + Dynamic Client Registration and `~/.harness/mcp-auth.json` (`0600`) token persistence.
- **Crash & session recovery**: Stdio servers fail-fast per server without background restart loops (`stderr` reason visible via `/mcp`); Streamable HTTP sessions transparently re-initialize on HTTP `404` session expiration and refresh tokens on expiry/`401`.
