# AGENTS.md

`harness` is a Rust program. It has a text user interface (TUI) and a headless mode with `--goal`. It gives the AI agent two built-in tools: `bash` and `execute_code` (a stateful Python 3 REPL). You can add MCP server tools in the configuration.

## Verification

Before you finish a change, run this command:

```sh
./scripts/check.sh
```

The script runs these checks in order: `./scripts/check-rules.sh` (repo rules), `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`, and `cargo semver-checks`. The git hooks and CI also run this script, so there is one definition of a green build. Run one check with `./scripts/check.sh --stage <name>` (rules, fmt, clippy, test, semver).

`cargo semver-checks` needs a library target. This crate is a binary only, so the check skips now. Run it when you add a library target.

## Release

Use `./scripts/release.sh <version> --local-macos`. This command makes the macOS program on your computer and uploads it. The command `./scripts/release.sh <version>` starts the CI workflow instead.

## Design and Coding Rules

- **Two-tool design:** Do not add new built-in LLM tools. Ask the user first. A test checks that the built-in tool list has exactly two tools.
- **TUI hygiene:** Library, agent, and tool code must not print to stdout or stderr. The TUI controls the terminal. `scripts/check-rules.sh` checks this rule. Always restore raw mode and the alternate screen when the program stops, also if an error occurs.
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
