# Phase 3 Tasks: Unified `harness code` CLI & Plan Mode Read-Only Allowlist

- **Parent plan:** [`../scip.md`](../scip.md)
- **Task index:** [`../scip-tasks.md`](../scip-tasks.md)
- **Previous phase:** [`phase-2-treesitter-workspace.md`](phase-2-treesitter-workspace.md)
- **Next phase:** [`phase-4-scip-decoder-query.md`](phase-4-scip-decoder-query.md)
- **Commit:** `feat(cli): add harness code subcommands and Plan Mode read-only allowlist`

## Guardrails

- Zero `#[allow(dead_code)]` and zero `.unwrap()` / `.expect()` (including tests).
- Keep all CLI stdout/stderr printing inside `src/headless.rs` and `src/main.rs` (never in `src/code/`).
- Preserve two-tool design: zero new built-in LLM tool definitions.

---

## Atomic Tasks

### `[x]` T3.1 — Add `SubCommand::Code(CodeArgs)` to CLI definitions
- **Depends on:** `T2.4`
- **Files:** `src/config/cli.rs`
- **Deliverables:**
  - Add `SubCommand::Code(CodeArgs)` to `SubCommand` enum.
  - Define `CodeArgs` (`--json`) and `CodeCommands`:
    - `Status`
    - `Map { path: Option<String>, #[arg(long, default_value_t = 80)] limit: usize }`
    - `Outline { file: String, #[arg(long, default_value_t = 200)] limit: usize }`
    - `Show { target: String, #[arg(long, default_value_t = 120)] max_lines: usize }`
    - `Search { query: String, #[arg(long, default_value_t = 30)] limit: usize }`
    - `Def { target: String }`
    - `Refs { target: String, #[arg(long, default_value_t = 50)] limit: usize }`
    - `Impls { target: String, #[arg(long, default_value_t = 50)] limit: usize }`
    - `Check { files: Vec<String> }`
  - Target parser helper for `show` (`<file>:<symbol_or_line>`) and `def`/`refs`/`impls` (`<file>:<line>[:<col>]` vs `<symbol>`).
- **Done when:** `cargo check --all-targets` compiles cleanly.

### `[x]` T3.2 — Implement `run_code_subcommand` and pre-TUI CLI dispatch
- **Depends on:** `T3.1`
- **Files:** `src/headless.rs`, `src/main.rs`
- **Deliverables:**
  - `run_code_subcommand(args: &CodeArgs, workdir: &Path, max_output_bytes: usize) -> i32` in `src/headless.rs`:
    - Dispatches each `CodeCommands` variant against `CodeWorkspace`.
    - Formats text or JSON output, applies `truncate_output` to stdout, prints errors to stderr, returns exit code `0` on success / `1` on error (e.g. missing file, syntax errors found by `check`).
  - Dispatch `SubCommand::Code(ref code_args)` in `src/main.rs` before API-key validation (matching `Jobs`, `Run`, `Mcp`).
- **Done when:** Running `cargo run -- code status` and `cargo run -- code outline src/lib.rs` work cleanly on the `harness` repo itself.

### `[x]` T3.3 — Allow read-only `harness code` subcommands in Plan Mode
- **Depends on:** `T3.2`
- **Files:** `src/guardrails/plan_mode.rs`
- **Deliverables:**
  - Extend `classify_harness_plan_mode(segment: &str)` in `src/guardrails/plan_mode.rs`:
    - Support `sub == "code"` alongside `sub == "jobs"`.
    - Allow read-only actions: `status`, `map`, `outline`, `show`, `search`, `def`, `refs`, `impls`, `check` (including global flags `--json`, `--workdir <dir>` appearing before or after the action, and read-only action flags `--limit`, `--max-lines`).
    - Block any other action (e.g. `index` or unknown words) with a clear `PlanModeDecision::BlockMutation` reason.
- **Done when:** `classify_plan_mode_command` allows read-only `harness code ...` pipelines (e.g. `harness code outline src/lib.rs | head -n 20`) and rejects redirection/mutation/unknown subcommands.

### `[x]` T3.4 — Add Phase 3 CLI & Plan Mode tests & pass Phase 3 verification gate
- **Depends on:** `T3.3`
- **Files:** `src/config/tests.rs`, `src/guardrails/tests.rs`
- **Tests to add:**
  - `Config::try_parse_from` tests for every `harness code` subcommand and flag combination (`--json`, `--limit`, `--max-lines`).
  - Plan Mode allow tests for all 9 read-only `harness code` subcommands (including piped to `head`/`rg` and with `--json` / `--limit`).
  - Plan Mode block tests for `harness code index`, `harness code unknown`, `harness code map > out.txt`, `harness code show $(whoami)`.
- **Done when:** `./scripts/check.sh` passes all stages (`rules`, `fmt`, `clippy`, `test`, `deny`, `msrv`, `semver`).
