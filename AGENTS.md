# AGENTS.md

`harness` is a Rust program. It has a text user interface (TUI) and a headless mode with `--goal`. It gives the AI agent built-in tools: `bash`, `execute_code` (a stateful Python 3 REPL), `skill`, `tasks` (durable per-session Markdown task tracking, opt-out via `--no-tasks` / `/tasks off`), and `tool_search` (MCP tool discovery). You can add MCP server tools in the configuration.

## Verification

Before you finish a change, run this command:

```sh
./scripts/check.sh
```

The workspace has six crates: `crates/harness` (CLI binary, `src/main.rs`), `crates/harness-agent` (frontend-free agent runtime, library), `crates/harness-tui` (ratatui frontend, library), `crates/harness-providers` (provider-neutral types and adapters), `crates/harness-mcp` (MCP client wrapper), and `crates/harness-code` (Tree-sitter/SCIP library plus the `harness-code-server` MCP binary).

## Phase freeze

Feature freeze on `harness-agent` and `harness-tui` was lifted by the Phase 3/4 work in `plans/migration-todo.md`; remaining migration work is tracked there.

## Release

Use `./scripts/release.sh <version> --local-macos`.

## Design and Coding Rules

- **Built-in tool guardrail:** Do not add further built-in LLM tools beyond `bash`, `execute_code`, `skill`, `tasks`, and `tool_search` without asking the user first.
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

- `crates/harness-agent` must not use `ratatui` or `crossterm`. The TUI layer (`crates/harness-tui`) owns the terminal stack.
- `crates/harness-agent` must not print to stdout or stderr, except the `headless` module and `lib.rs`.
- Do not use `#[allow(dead_code)]`. Remove dead code instead. There are no exceptions.

## Working Rules

- Never block on the human: reversible work proceeds, then present; only irreversible actions ask first.
- Explain the number: no perf/eval number without run count, spread, limiter, and "did the work even run?"
- Boundary discipline: validate and parse at boundaries; trust types inside; keep business logic pure.
- Separate before serializing: each actor gets its own state; "we need a lock" is a smell.

## Conventions

- Verification: each repo carries a `verify` project component (see `.harness/components.json`) plus a "how to prove a change works" section in AGENTS.md: how to build, how to run, and the key predicate that proves the change works.
- Output style (UNSLOP): name the source of every claim; no "not just X but Y" phrasing; no abstract metaphor nouns ("empower", "leverage", "seamless"); active voice; one idea per sentence. Applies to commit messages and changelog entries.
- Use Conventional Commits (`feat(scope): ...`, `fix(ui): ...`).
- Use semantic versioning (SemVer) and Keep a Changelog. `feat` means a MINOR version increase. `fix` means a PATCH version increase. A breaking change means a MAJOR version increase. Add an entry in `CHANGELOG.md` under `[Unreleased]`. Put the commit reference `[#hash]` in the entry, and name the check that proves the change (`tests green`, `clippy clean`, or a specific test name).
