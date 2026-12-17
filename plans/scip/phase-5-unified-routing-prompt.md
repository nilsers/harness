# Phase 5 Tasks: Unified Tiered Routing (`SCIP` → `Tree-sitter`) & Prompt Integration

- **Parent plan:** [`../scip.md`](../scip.md)
- **Task index:** [`../scip-tasks.md`](../scip-tasks.md)
- **Previous phase:** [`phase-4-scip-decoder-query.md`](phase-4-scip-decoder-query.md)
- **Next phase:** [`phase-6-scip-indexer.md`](phase-6-scip-indexer.md)
- **Commit:** `feat(code): unify SCIP and Tree-sitter tiered routing and prompt guidance`

## Guardrails

- Zero `#[allow(dead_code)]` and zero `.unwrap()` / `.expect()` (including tests).
- Prompt construction (`format_prompt_section`) must remain stat-only — **never** decode `.scip` payloads or walk repo source files on startup.
- Keep provenance explicit (`[scip]`, `[scip, stale]`, `[syntax-only]`) in both text and JSON output.

---

## Atomic Tasks

### `[x]` T5.1 — Wire tiered `SCIP → Tree-sitter` routing and provenance in `CodeWorkspace`
- **Depends on:** `T4.5`
- **Files:** `src/code/model.rs`, `src/code/mod.rs`, `src/code/format.rs`
- **Deliverables:**
  - Extend `Provenance` enum to `{ Scip, ScipStale, SyntaxOnly }` and add `CodeBackend` (`Auto`, `Scip`, `TreeSitter`) and `RefRoleFilter` (`Def`, `Read`, `Write`, `Import`).
  - Update `CodeWorkspace` in `src/code/mod.rs` to hold `workdir`, `backend`, `explicit_scip_index`, and lazy `ScipWorkspace`:
    - `status`: reports both bundled Tree-sitter languages and SCIP index summary (or `"none"`).
    - `map`, `show`, `check`: always route to Tree-sitter (reject explicitly if `--backend scip` is forced).
    - `outline`: routes to Tree-sitter when `language_for_path` matches (attaching fresh SCIP docs if available), falling back to SCIP for languages outside bundled Tree-sitter grammars.
    - `search`, `def`, `refs`, `impls`: when `backend` is `Auto`, try SCIP first; if SCIP returns `NotIndexed` or no SCIP index exists, fall back cleanly to Tree-sitter (`Provenance::SyntaxOnly`). When SCIP hits modified files, mark provenance `ScipStale` and list stale paths.
  - Update `src/code/format.rs` to show clear `[scip]`, `[scip, stale]`, or `[syntax-only]` provenance headers and stale-file warnings.
- **Done when:** `cargo check --all-targets` compiles cleanly.

### `[x]` T5.2 — Add `--backend`, `--scip-index`, `--role`, and `--no-code-intel` CLI flags
- **Depends on:** `T5.1`
- **Files:** `src/config/cli.rs`, `src/headless.rs`, `src/guardrails/plan_mode.rs`
- **Deliverables:**
  - Add to `CodeArgs`: `--backend <auto|scip|treesitter>` (default `auto`), `--scip-index <path>` (`env = "HARNESS_SCIP_INDEX"`).
  - Add to `CodeCommands::Refs`: `--role <def|read|write|import>`.
  - Add to top-level `Config`: `--no-code-intel` (`env = "HARNESS_NO_CODE_INTEL"`).
  - Update `classify_harness_plan_mode` in `src/guardrails/plan_mode.rs` to permit read-only flags `--backend`, `--scip-index`, `--role`.
- **Done when:** All new flags parse cleanly and remain allowed in Plan Mode for read-only subcommands.

### `[x]` T5.3 — Add fast stat-only `format_prompt_section` & wire into `build_default_prompt`
- **Depends on:** `T5.2`
- **Files:** `src/code/mod.rs`, `src/config/prompt.rs`, `src/config/cli.rs`
- **Deliverables:**
  - `crate::code::format_prompt_section(workdir: &Path, explicit_scip: Option<&Path>) -> Option<String>`:
    - Performs **only** fast config/stat checks (`discover_index_files`) — never decodes `.scip` files or walks source files at startup.
    - Emits a compact ~8-line `# Code Navigation` section advertising `harness code map|outline|show|search|def|refs|impls|check`, stating whether `[scip]` or `[syntax-only]` mode is active, and noting to fall back to `rg` for literal text or `[stale]` files.
  - Wire `append_code_intel(...)` into `build_default_prompt` in `src/config/prompt.rs` (skipped entirely when `--no-code-intel` is active).
- **Done when:** `build_default_prompt` reflects workspace SCIP presence without reading any `.scip` payload bytes.

### `[x]` T5.4 — Add Phase 5 integration & prompt tests & pass verification gate
- **Depends on:** `T5.3`
- **Files:** `src/code/tests.rs`, `src/config/tests.rs`, `src/guardrails/tests.rs`
- **Tests to add:**
  - Same `def`/`refs`/`impls` query returns `Provenance::SyntaxOnly` without `.scip` and upgrades to `Provenance::Scip` once `.scip` is present.
  - Editing a file marks `refs` as `Provenance::ScipStale` while `outline`/`show`/`check` reflect the live edit via Tree-sitter.
  - Non-bundled language (e.g. `.zig`) works for `outline`/`def`/`refs` via SCIP.
  - `--backend scip` without an index returns an actionable error; `--backend treesitter` bypasses SCIP.
  - Prompt tests: SCIP-absent prompt notes `[syntax-only]`, SCIP-present prompt notes `[scip]`, `--no-code-intel` omits `# Code Navigation` entirely.
- **Done when:** `./scripts/check.sh` passes all stages (`rules`, `fmt`, `clippy`, `test`, `deny`, `msrv`, `semver`).
