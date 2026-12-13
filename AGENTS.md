# AGENTS.md

`harness` is a single-crate Rust interactive TUI (and headless `--goal`) AI agent equipped with two complementary tools — `bash` (files & processes) and `execute_code` (persistent stateful Python 3 REPL) — and an OpenAI-compatible streaming client (including local MLX/oMLX servers).

## Architecture

- `src/main.rs` — CLI entrypoint, `harness run` dispatch, and wiring (`Config`, `OpenAiClient`, `Agent`, TUI / headless mode).
- `src/config.rs` — CLI flags, env vars, defaults, and system prompt construction.
- `src/debug_log.rs` — File-backed debug logger (`--debug`, `--debug-log`, `/debug`).
- `src/components/` — User-extendable software components (`.harness/components.json`, `.harness/bin/`), output filters (`filters.rs`), and runner (`runner.rs`).
- `src/llm/` — OpenAI-compatible HTTP/SSE client (`client.rs`), wire types (`types.rs`), streaming accumulator (`sse.rs`), and `LlmClient` trait (`mod.rs`).
- `src/tool/` — `bash` and stateful `execute_code` schemas & truncation (`mod.rs`), bounded subprocess runner (`subprocess.rs`), and persistent Python 3 REPL worker (`python.rs`).
- `src/guardrails/` — High-risk command detection (`risk.rs`), read-only Plan Mode bash allowlist (`plan_mode.rs`), and sensitive env-var scrubbing (`mod.rs`).
- `src/session.rs` — Global persistent session storage (`~/.harness/sessions/`) with atomic JSON writes.
- `src/prefs.rs` — Persisted user preferences (`~/.harness/prefs.json`).
- `src/agent/` — Conversation state, compaction & goal loop (`mod.rs`), turn/tool execution (`turn.rs`), and doom-loop detection (`loop_detector.rs`).
- `src/goal.rs` — Goal-mode prompt builders and `<GOAL_COMPLETE>` / `<GOAL_BLOCKED>` parsing.
- `src/plan.rs` — Plan Mode system addendum and `/execute` prompt builder.
- `src/theme.rs` — Terminal color themes and `Palette` definitions.
- `src/tui/` — Terminal lifecycle & event loop (`mod.rs`), `App` state (`state.rs`), key/mouse/agent event handlers (`events.rs`), slash commands (`commands.rs`), and clipboard export (`clipboard.rs`).
- `src/ui/` — `ratatui` rendering: header/input/footer (`mod.rs`), transcript orchestration (`transcript.rs`), item & tool-band rendering (`transcript_item.rs`), viewport cache (`cache.rs`), streaming/status/welcome/search/format helpers, and modals (`overlays.rs`).
- `src/markdown/` — Markdown-to-`ratatui` rendering: blocks (`mod.rs`), inline spans (`inline.rs`), and GFM tables (`table.rs`).

Keep core logic (`agent`, `llm`, `tool`, `goal`) independent of `ratatui`/`crossterm` so it stays testable without a terminal.

## Verification

Run before finishing any change:

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

## Versioning & Changelog

This project follows **[Semantic Versioning](https://semver.org/)** (MAJOR.MINOR.PATCH) and **[Keep a Changelog](https://keepachangelog.com/en/1.1.0/)**.

### Semantic Versioning

- **MAJOR** — incompatible API changes (breaking changes).
- **MINOR** — backwards-compatible functionality (new features).
- **PATCH** — backwards-compatible bug fixes.

When bumping the version:

- Bump **MAJOR** when removing or changing public API signatures.
- Bump **MINOR** when adding new functionality.
- Bump **PATCH** when fixing bugs with no API surface change.

### Keep a Changelog

Maintain a `CHANGELOG.md` at the repository root with these rules:

- Each release gets its own versioned section with a link to the git tag and the release date.
- Group changes into categories: `Added`, `Changed`, `Deprecated`, `Removed`, `Fixed`, `Security`.
- Keep an `[Unreleased]` section at the top for changes not yet shipped.
- Write entries for humans: if a change is interesting or notable enough to mention, include it.
- Reference the relevant git commit hash next to each entry (e.g., `[#abc1234]`).

Example:

```markdown
## [0.2.0] – 2025-01-15

### Added

- Goal mode for multi-step tasks [#def5678]
- Headless `--goal` CLI mode [#ghi9012]

### Changed

- Reduced memory usage in conversation compaction [#jkl3456]

### Fixed

- Panic on empty tool responses [#mno7890]

## [0.1.0] – 2024-12-01

### Added

- Initial release
```

### Relationship between Conventional Commits and Semver

- **`feat(...)`** → MINOR bump (new feature).
- **`fix(...)`** → PATCH bump (bug fix).
- **Breaking `fix(...)!` or `feat(...)!`** → MAJOR bump.
- **`chore(...)`, `docs(...)`, `refactor(...)`, `style(...)`, `test(...)`** → no version bump (no public API change).

Use `cargo semver-checks` (via [`cargo-semver-checks`](https://crates.io/crates/cargo-semver-checks)) after API surface changes to verify version bump correctness.

## Release

Releases use the `Release` GitHub Actions workflow (`.github/workflows/release.yml`).

**Process:**

1. Update `CHANGELOG.md` — move `[Unreleased]` entries to a new versioned section with date.
2. Run `cargo semver-checks` if the public API changed to confirm correct bump level.
3. Trigger **Actions → Release** manually, entering the version (e.g. `0.2.0`).
4. Workflow steps:
   - Bumps `Cargo.toml` version via `sed`.
   - Builds release binaries for macOS aarch64 and Linux x86_64.
   - Packages each binary as a `.tar.gz` with a SHA-256 checksum.
   - Creates a GitHub Release with both artifacts attached.
5. (Optional later) Publish to crates.io with `cargo publish`.

**Version bump rules:**

- **MAJOR** — breaking public API changes.
- **MINOR** — new backwards-compatible functionality.
- **PATCH** — backwards-compatible bug fixes.

## Design & Coding Rules

- **Always use `rg` (ripgrep) for codebase search**; fall back to `grep` only when `rg` is unavailable. Use `rg "pattern" src/` for fast, readable, color-highlighted results. Add `--no-heading` for pathless output on simple searches.
- **Conventional Commits:** Always format git commit messages using [Conventional Commits](https://www.conventionalcommits.org/) (e.g., `feat(tui): ...`, `fix(ui): ...`, `refactor(agent): ...`, `docs: ...`).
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
