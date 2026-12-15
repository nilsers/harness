# Plan: MCP OAuth & Streamable HTTP for harness

Status: implemented
Decision date: 2026-12-15

## Decisions

- **Streamable HTTP + OAuth 2.1 built directly on `reqwest` + `tokio::net` + `src/crypto`** (zero new external crate dependencies):
  - Keeps `Cargo.toml` lean and preserves `harness`'s stdio process-group isolation (`process_group(0)` + `kill -KILL -<pgid>`), parent-env secret scrubbing (`sensitive_env_vars_to_scrub()`), and bounded `stderr` ring buffer without external SDK drift.
  - Uses existing `src/crypto` FIPS 180-4 SHA-256 + RFC 4648 `base64url` for PKCE `S256` and OS CSPRNG (`/dev/urandom`) for verifiers and OAuth `state`.
- **`/mcp login <name>`** runs asynchronously in the TUI (non-blocking background flow with paste-redirect-URL interception and `/mcp cancel`), with full CLI parity via `harness mcp login <name>` and `harness mcp logout <name>`.
- **`http://` URLs allowed only for loopback hosts** (`127.0.0.0/8`, `[::1]`, exact `localhost`); every non-loopback MCP endpoint and discovered OAuth endpoint must use `https://`.

## Implemented Architecture

| File | Responsibility |
|---|---|
| `Cargo.toml` | Enabled `tokio` `"net"` and `"io-std"` features (no external crates added) |
| `src/crypto/mod.rs` | `sha256_bytes`, `base64url_encode`, `pkce_s256_challenge`, CSPRNG PKCE verifier & OAuth state generators |
| `src/mcp/config.rs` | `McpServerSpec::{Stdio, Http}`, `HttpAuth::{StaticHeader, OAuth}`, `OAuthClientOverrides`, `${VAR}` expansion, and `validate_mcp_http_url` downgrade/SSRF guard |
| `src/mcp/http.rs` | `HttpTransport` trait + `ReqwestTransport` + Streamable HTTP `text/event-stream` SSE JSON-RPC frame parser |
| `src/mcp/oauth/store.rs` | `~/.harness/mcp-auth.json` (`0600` file, `0700` dir) atomic persistence keyed by `"{name}\|{url}"`, per-server refresh `tokio::sync::Mutex`, and concurrent-login guard |
| `src/mcp/oauth/flow.rs` | `WWW-Authenticate` parsing, RFC 9728 Protected Resource Metadata + RFC 8414/OIDC discovery, issuer & resource validation, RFC 7591 Dynamic Client Registration (with optional static `client_id` override), PKCE `S256`, loopback HTTP callback server, browser launcher, SSH paste-URL fallback, RFC 8707 `resource`-bound token exchange & refresh |
| `src/mcp/client.rs` | Unified `McpServer` over `Stdio` and Streamable `Http` (`Mcp-Session-Id`, `202 Accepted`, JSON & SSE responses, `404` session re-initialization, proactive expiry refresh + reactive `401` refresh/retry, `DELETE` session cleanup, `McpServerStatus::NeedsSignIn`) |
| `src/mcp/mod.rs` | Thread-safe `RwLock<ToolIndex>` for live tool-list rebuilds after `/mcp login` and `/mcp logout`, `McpServerReport.needs_sign_in`, and `McpSummary.needs_sign_in_servers` |
| `src/config.rs`, `src/headless.rs`, `src/main.rs` | `harness mcp [list \| login <name> [--no-browser] [--timeout <secs>] \| logout <name>]` pre-TUI CLI dispatch |
| `src/tui/commands.rs`, `src/tui/commands/misc_cmds.rs`, `src/tui/events/`, `src/tui/state/mod.rs`, `src/ui/welcome.rs` | Non-blocking `/mcp [list \| login <name> \| logout <name> \| callback <url> \| cancel]`, `AgentEvent::McpAuthFinished`, automatic localhost callback paste interception (preventing auth code leakage to history/LLM), and welcome-card sign-in hint |
| `src/mcp/oauth/tests.rs` | Unit & end-to-end tests: `0600` store round-trip/corruption/locks, PKCE S256 RFC 7636 vector, loopback HTTP `400` state-mismatch recovery & `200` HTML, full `401` → discovery → DCR → callback/paste → SSE `tools/list` → `404` session recovery → `401` refresh → revocation → `NeedsSignIn` → logout/re-login, negative discovery/issuer/downgrade checks, and `--debug` zero-token-leak audit |
