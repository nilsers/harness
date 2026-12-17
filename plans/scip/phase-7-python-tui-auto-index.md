# Phase 7 Tasks: Python REPL API (`h.code`), TUI `/code` Command & Opt-In Background Auto-Index

- **Parent plan:** [`../scip.md`](../scip.md)
- **Task index:** [`../scip-tasks.md`](../scip-tasks.md)
- **Previous phase:** [`phase-6-scip-indexer.md`](phase-6-scip-indexer.md)
- **Next phase:** [`phase-8-sidecar-cache-docs.md`](phase-8-sidecar-cache-docs.md)
- **Commit:** `feat(tui): add /code slash command, h.code Python API, and opt-in SCIP auto-index`

## Guardrails

- Zero `#[allow(dead_code)]` and zero `.unwrap()` / `.expect()` (including tests).
- Never raise the frozen `ui -> tui` import budget (`31` in `scripts/check-rules.sh`).
- Background indexing must never block the TUI event loop or startup.
- Use `ratatui::backend::TestBackend` in TUI rendering tests.

---

## Atomic Tasks

### `[x]` T7.1 — Add `h.code` namespace to preloaded Python API
- **Depends on:** `T6.4`
- **Files:** `src/tool/harness_api.py`, `src/tool/tests.rs`
- **Deliverables:**
  - Add `h.code` facade (`status`, `map`, `outline`, `show`, `search`, `definition`, `references`, `implementations`, `check`) invoking `harness code --json ...` with bounded timeout (`MAX_TIMEOUT_SECS`).
  - Return lightweight dataclasses (`CodeResult` / `CodeStatus`) keeping full JSON payload in REPL memory with `.provenance`, `.stale_files`, `.items`, and compact `.summary(max_items=20)` methods.
  - Register `"code"` in `_HELP_TOPICS` and list `h.code.*` in `h.help()`.
  - Add Python REPL integration tests in `src/tool/tests.rs` testing `h.code.outline(...)`, `h.code.status()`, and `h.help("code")`.
- **Done when:** `cargo test` passes all `tool::tests` with zero warnings.

### `[x]` T7.2 — Add `scip_auto_index` pref, `--scip-auto` flag, and `AgentEvent::CodeIndexFinished`
- **Depends on:** `T7.1`
- **Files:** `src/prefs.rs`, `src/config/cli.rs`, `src/agent/events.rs`, `src/headless.rs`
- **Deliverables:**
  - Add `#[serde(default, skip_serializing_if = "Option::is_none")] pub scip_auto_index: Option<bool>` to `UserPrefs` in `src/prefs.rs`.
  - Add `--scip-auto` (`env = "HARNESS_SCIP_AUTO"`) flag to `Config` in `src/config/cli.rs`.
  - Add `AgentEvent::CodeIndexFinished { result: std::result::Result<String, String> }` to `src/agent/events.rs` (and serialize cleanly in `emit_json_event` in `src/headless.rs`).
- **Done when:** `cargo check --all-targets` passes with zero warnings.

### `[x]` T7.3 — Implement TUI `/code` slash command & opt-in background auto-index on startup
- **Depends on:** `T7.2`
- **Files:** `src/tui/commands/mod.rs`, `src/tui/commands/misc_cmds.rs`, `src/tui/events/agent.rs`, `src/tui/state/app_struct.rs`, `src/tui/mod.rs`, `src/main.rs`
- **Deliverables:**
  - Add `SlashCommandSpec { name: "/code", args: "[status|index|auto on|off]", ... }` to `SLASH_COMMANDS` and dispatch in `src/tui/commands/mod.rs`.
  - Implement `code_cmd` in `src/tui/commands/misc_cmds.rs`:
    - `/code` or `/code status`: prints immediate `CodeWorkspace::status()` summary into transcript.
    - `/code index`: guards against concurrent runs (`app.code_indexing: bool`), spawns `tokio::spawn` running `run_indexers(...)`, sends `AgentEvent::CodeIndexFinished`.
    - `/code auto on|off`: updates `UserPrefs.scip_auto_index` via `PrefsStore` and shows confirmation toast.
  - Handle `AgentEvent::CodeIndexFinished` in `src/tui/events/agent.rs` (clears `app.code_indexing`, posts toast `ToastLevel::Info` or `ToastLevel::Error`).
  - In `src/tui/mod.rs` (wired via `TuiOptions.scip_auto_index` from `src/main.rs`): when auto-index is enabled (via `--scip-auto`, `UserPrefs`, or `.harness/scip.json`), spawn a single non-blocking background task on startup if a matching indexer is available and the cache is missing or stale vs `HEAD`.
  - Zero new `crate::tui` imports in `src/ui/`.
- **Done when:** Interactive TUI compiles and `./scripts/check.sh --stage rules` confirms `ui -> tui <= 31`.

### `[x]` T7.4 — Add Phase 7 TUI & prefs tests & pass Phase 7 verification gate
- **Depends on:** `T7.3`
- **Files:** `src/tui/tests.rs`, `src/prefs.rs`
- **Tests to add:**
  - `UserPrefs` JSON round-trip with `scip_auto_index: Some(true)` and backward compatibility when field is absent.
  - `/code status` appends expected Tree-sitter + SCIP status transcript item.
  - `/code auto on` and `/code auto off` toggle preference and emit toast.
  - `AgentEvent::CodeIndexFinished` (both `Ok` and `Err`) updates `app.code_indexing` and renders toast cleanly via `ratatui::backend::TestBackend`.
- **Done when:** `./scripts/check.sh` passes all stages (`rules`, `fmt`, `clippy`, `test`, `deny`, `msrv`, `semver`).
