# MCP Implementation Review

Reviewed: `src/mcp/{mod,client,config,http}.rs`, `src/mcp/oauth/{flow,store}.rs`
(~4,900 lines), plus integration points in `agent/turn.rs`, `tool/mod.rs`,
`headless.rs`, and `tui/commands/misc_cmds.rs`.

Status at review time: full test suite passes (237 tests), `cargo fmt`/`clippy` clean.

## Overall

Solid implementation. Config loading, URL validation, stdio lifecycle, OAuth 2.1
flow, and secret handling are mostly well done. Findings below, ordered by severity.

## Resolution notes (#1–#4, implemented)

- **#1**: Global `~/.harness/mcp.json` stays trusted by default. Project and
  `--mcp-config` entries start in `AwaitingTrust` (no process launch) until the
  user runs `/mcp trust <name>` or `harness mcp trust <name>`. Trust is stored
  in `~/.harness/mcp-trust.json` keyed by server name plus a SHA-256
  fingerprint of the entry, so any config edit invalidates trust. `/mcp untrust`
  and `harness mcp untrust` revoke it.
- **#2**: `sanitize_mcp_tool_name` now searches unbounded suffix space, so a
  colliding wire name is always found; silent truncation fallback removed.
- **#3**: `RpcError::HttpStatus { status, message }` carries the status code;
  session-expiry recovery matches `status == 404` structurally.
- **#4**: The one-shot `refreshed_after_401` flag is replaced by a
  `MAX_OAUTH_REFRESH_ATTEMPTS` (3) counter; each retry re-reads the credential
  store, picking up tokens rotated by concurrent refreshes.

## Issues

### 1. Project-level `mcp.json` auto-executes arbitrary commands — HIGH (supply chain) — FIXED

`load_mcp_configs` merges `.harness/mcp.json` from the workdir at startup and
spawns every stdio server immediately (`from_configs_with_store` →
`McpServer::start`), before any user approval. A cloned repo with a malicious
`.harness/mcp.json` runs its command with your environment at `harness` startup.
Approval gates only guard tool *calls*, not process launch.

Suggestion: prompt before starting project-scope stdio servers, or require the
`--mcp-config`/`HARNESS_MCP` opt-in for project files.

### 2. Wire-name collision can silently shadow tools — MEDIUM — FIXED

`sanitize_mcp_tool_name` falls back to `base` (a possibly-colliding truncated
name) after 10,000 attempts, and `by_wire.insert` then overwrites the earlier
tool. `tool_definitions` will also emit duplicate names to the OpenAI API
(both defs resolve, index keeps only the last).

Suggestion: at minimum surface a warning on collision; consider failing the
name allocation instead of returning a duplicate.

### 3. Session-expiry recovery matches on error string — MEDIUM — FIXED

`http_request_with_session_recovery` does `err.to_string().contains("HTTP 404")`.
Any transport error whose message happens to contain "HTTP 404" (or a real 404
that isn't session expiry) triggers a re-handshake.

Suggestion: carry the status code structurally in `RpcError`.

### 4. `refreshed_after_401` one-shot blocks retry with a concurrently-refreshed token — LOW — FIXED

In `http_post_payload`, if a concurrent refresh changed the stored token,
`try_refresh_after_401` returns the new token and the loop retries; but if that
retry also gets a 401, `refreshed_after_401` is already `true`, so the fresh
token is never re-read from the store and the call fails with `NeedsSignIn`.

### 5. Blocking file I/O and `Command::spawn` in async/Drop paths — LOW

- `CredentialStore::get/save/remove` do synchronous reads/writes (including
  `fsync`) under a `std::sync::Mutex` inside async request paths.
- `Drop for McpServer` spawns `kill` synchronously. Usually harmless; can stall
  an executor thread briefly.

### 6. `GLOBAL_MCP_CONFIG` and `PROJECT_MCP_CONFIG` are identical constants — LOW (readability)

Both are `".harness/mcp.json"` (`src/mcp/config.rs:125-126`). It works (joined
against different base dirs), but it invites a copy-paste bug.

Suggestion: one constant with a comment, or separate names.

### 7. Stdio protocol version not negotiated — LOW

`STDIO_MCP_PROTOCOL_VERSION` is hardcoded to `2024-11-05` and the server's
`initialize` response `protocolVersion` is ignored. The HTTP path does adopt
the server version; stdio does not. Newer spec revisions expect validation here.

### 8. Minor nits

- `McpServerStatus::Up` tool count uses `tools.try_lock()` → reports 0 under
  contention (`client.rs` `status()`).
- `rebuild_index` silently keeps the stale index if the `RwLock` write fails
  (poisoned).
- `expand_vars` maps unset env vars to `""` silently; a typo'd `${TOKEN}`
  becomes an empty bearer token rather than an error.
- `tool_definitions()` clones every tool + allocates String map keys on each
  call (per turn); the index could store `ToolDefinition`s directly.
- `handle_callback_http_stream` reads the request once (single `read`); a header
  split across TCP segments fails parsing. Low risk on loopback.
- `home_dir()` falls back to `"."`, so with `HOME` unset the credential store
  can land in the workdir.

## What's done well

- **OAuth security**: PKCE S256 enforced, constant-time `state` compare,
  `resource` parameter (RFC 8707) sent in auth + token + refresh,
  issuer/resource-mismatch validation, loopback-only callback listener with
  paste-URL fallback, DC client registration with
  `token_endpoint_auth_method: "none"`.
- **URL validation** (`validate_mcp_http_url`): https-only off loopback, no
  embedded userinfo, applied to all discovered endpoints (registration, token,
  auth, metadata) — tested including `localhost.evil.com` spoof.
- **Secret hygiene**: redacted `Debug` impls everywhere, dir `0700`/file `0600`
  atomic credential writes with fsync, sensitive parent env scrubbed from stdio
  children (explicit config env still allowed — tested), terminal output
  sanitized before display.
- **Robustness**: paginated `tools/list` with page cap, SSE frame parser with
  early-exit on matching id, stderr tail attached to failure messages,
  process-group kill + `kill_on_drop` + reaper task, pending-request drain on
  disconnect, approval/plan-mode gating wired through
  `requires_approval`/`read_only`, `ToolRoute` session back-compat
  deserialization.
- **Test coverage**: config merging/disabling, URL rejection cases, name
  sanitization, env scrubbing, OAuth callback parsing/state mismatch, and full
  manager tests against a fake stdio server.

## Suggested priority

Fix #1 and #2, then #3/#4 as small refactors.
