# AGENTS.md

`harness` is a single-crate Rust interactive TUI (and headless `--goal`) AI agent equipped with two complementary tools — `bash` (files & processes) and `execute_code` (persistent stateful Python 3 REPL) — and an OpenAI-compatible streaming client (including local MLX/oMLX servers).

## Architecture

- `src/main.rs` — CLI entrypoint and wiring (`Config`, `OpenAiClient`, `Agent`, TUI / headless mode).
- `src/config.rs` — CLI flags, env vars, defaults, and system prompt construction.
- `src/llm/` — OpenAI-compatible HTTP/SSE client (`client.rs`), wire types (`types.rs`), streaming accumulator (`sse.rs`), and `LlmClient` trait (`mod.rs`).
- `src/tool/` — `bash` and stateful `execute_code` schemas & truncation (`mod.rs`), bounded subprocess runner (`subprocess.rs`), and persistent Python 3 REPL worker (`python.rs`).
- `src/guardrails/` — High-risk command detection (`risk.rs`), read-only Plan Mode bash allowlist (`plan_mode.rs`), and sensitive env-var scrubbing (`mod.rs`).
- `src/session.rs` — Global persistent session storage (`~/.harness/sessions/`) with atomic JSON writes.
- `src/agent/` — Conversation state, compaction & goal loop (`mod.rs`), turn/tool execution (`turn.rs`), and doom-loop detection (`loop_detector.rs`).
- `src/goal.rs` — Goal-mode prompt builders and `<GOAL_COMPLETE>` / `<GOAL_BLOCKED>` parsing.
- `src/plan.rs` — Plan Mode system addendum and `/execute` prompt builder.
- `src/theme.rs` — Terminal color themes and `Palette` definitions.
- `src/tui/` — Terminal lifecycle & event loop (`mod.rs`), `App` state (`state.rs`), key/mouse/agent event handlers (`events.rs`), slash commands (`commands.rs`), and clipboard export (`clipboard.rs`).
- `src/ui/` — `ratatui` rendering: header/input/footer (`mod.rs`), transcript & streaming (`transcript.rs`), and session/approval modals (`overlays.rs`).
- `src/markdown/` — Markdown-to-`ratatui` rendering: blocks (`mod.rs`), inline spans (`inline.rs`), and GFM tables (`table.rs`).

Keep core logic (`agent`, `llm`, `tool`, `goal`) independent of `ratatui`/`crossterm` so it stays testable without a terminal.

## Verification

Run before finishing any change:

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

## Design & Coding Rules

- **Search with `rg` (ripgrep) instead of `grep`**: When searching within the codebase, prefer `rg` over `grep`. Use `rg "pattern" src/` for faster, more readable results with colored output. Add `--no-heading` if you need pathless output for simple searches.
- **Two-tool design:** Keep `bash` (files/processes) and `execute_code` (stateful Python 3 REPL) as the two LLM tools unless explicitly asked to introduce another tool.
- **Make illegal states unrepresentable:** Prefer Rust enums over stringly-typed discriminants or parallel `Option`/boolean fields that can drift out of sync (e.g., message roles, tool exit/timeout state, UI modal/streaming states).
- **Delete dead code:** Remove unused modules, fields, flags, and helpers promptly instead of leaving them unreferenced or suppressed with `#[allow(dead_code)]`.
- **TUI hygiene:** Never print directly to `stdout`/`stderr` from library/agent/tool code—the TUI owns the terminal. Always restore raw mode and the alternate screen on exit or error.
- **Safety & protocol invariants:**
  - Slice strings only on valid UTF-8 char boundaries (input cursor movement, `truncate_output`, markdown/tag parsing).
  - Always clamp tool timeouts to `MAX_TIMEOUT_SECS`, kill timed-out/dropped child processes, and truncate stdout/stderr to `max_output_bytes`.
  - Keep message history valid for OpenAI-compatible APIs: every assistant `tool_call` must have a matching `tool` response (including after user cancellation).
- **Testing:**
  - Prefer integration tests with a mock `LlmClient` for `Agent` turns, approvals, cancellation, and goal loops.
  - Use `ratatui::backend::TestBackend` for `ui.rs` rendering changes.
  - Cover malformed/split chunks, non-ASCII UTF-8 boundaries, and provider quirks (OpenAI + local MLX) when touching `llm.rs`, `tool.rs`, or `markdown.rs`.
