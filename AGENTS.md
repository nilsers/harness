# AGENTS.md

`harness` is a Rust program. It has a text user interface (TUI) and a headless mode with `--goal`. It gives the AI agent two built-in tools: `bash` and `execute_code` (a stateful Python 3 REPL). You can add MCP server tools in the configuration.

## Verification

Before you finish a change, run this command:

```sh
./scripts/check.sh
```

The crate has a library target (`src/lib.rs`) and a binary target (`src/main.rs`). Static verification includes:

- `cargo fmt --check` and `cargo clippy --all-targets -- -D warnings` with extra denies (`print_stdout`, `print_stderr`, `dbg_macro`, `unwrap_used`, `expect_used`, `todo`, `unimplemented`). Test modules and proptests allow `unwrap`/`expect`.
- `#![forbid(unsafe_code)]` in `src/lib.rs`.
- `scripts/check-rules.sh` repo rules, including an unwrap/expect count ratchet. Lower the budget when you remove panicking call sites; never raise it without asking.
- `cargo deny check` (advisories, licenses, bans, sources) via `./scripts/check.sh --stage deny`. Requires `cargo install cargo-deny`.
- `cargo semver-checks` via `./scripts/check.sh --stage semver` (needs `cargo +stable`; run `cargo install cargo-semver-checks --locked`).
- MSRV is pinned in `Cargo.toml` (`rust-version`) and `rust-toolchain.toml`. CI checks the MSRV builds.

## Release

Use `./scripts/release.sh <version> --local-macos`. This command makes the macOS program on your computer and uploads it. The command `./scripts/release.sh <version>` starts the CI workflow instead.

## Design and Coding Rules

- **Two-tool design:** Do not add new built-in LLM tools. Ask the user first.
- **Safety and protocol rules:**
  - Cut strings only at valid UTF-8 character boundaries. This applies to the input cursor, `truncate_output`, and markdown/tag parsing.
  - Limit tool time to `MAX_TIMEOUT_SECS`. Stop child processes that time out or are dropped. Limit output to `max_output_bytes`.
  - Keep message history valid for OpenAI-compatible APIs. Every assistant `tool_call` must have one matching `tool` response. This is also true after cancellation. The code also repairs broken pairings with `repair_dangling_tool_calls()` as a backstop.
- **Tests:**
  - Use a mock `LlmClient` in tests for `Agent` turns, approvals, cancellation, and goal loops.
  - Use `ratatui::backend::TestBackend` in UI rendering tests.
  - Test broken or split chunks and non-ASCII UTF-8 boundaries. Do this when you change `llm/`, `tool/`, or `markdown/`.

## Enforcement

`scripts/check-rules.sh` checks these rules automatically:

- Modules outside the UI layer (`tui`, `ui`, `markdown`, `theme`, `osc`, `herdr`, `main`, `headless`, `browser`) must not use `ratatui` or `crossterm`.
- Modules outside the UI layer must not print to stdout or stderr.
- Do not use `#[allow(dead_code)]`. Remove dead code instead. There are no exceptions.

## Conventions

- Use Conventional Commits (`feat(scope): ...`, `fix(ui): ...`).
- Use semantic versioning (SemVer) and Keep a Changelog. `feat` means a MINOR version increase. `fix` means a PATCH version increase. A breaking change means a MAJOR version increase. Add an entry in `CHANGELOG.md` under `[Unreleased]`. Put the commit reference `[#hash]` in the entry.
