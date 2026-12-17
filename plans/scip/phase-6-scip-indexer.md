# Phase 6 Tasks: Pluggable Language-Agnostic SCIP Indexer Runner (`harness code index`)

- **Parent plan:** [`../scip.md`](../scip.md)
- **Task index:** [`../scip-tasks.md`](../scip-tasks.md)
- **Previous phase:** [`phase-5-unified-routing-prompt.md`](phase-5-unified-routing-prompt.md)
- **Next phase:** [`phase-7-python-tui-auto-index.md`](phase-7-python-tui-auto-index.md)
- **Commit:** `feat(code): add pluggable language-agnostic SCIP indexer runner`

## Guardrails

- Zero `#[allow(dead_code)]` and zero `.unwrap()` / `.expect()` (including tests).
- Sandboxed subprocess safety: scrub sensitive env vars (`sensitive_env_vars_to_scrub()`), isolate in `process_group(0)`, clamp timeout to `MAX_TIMEOUT_SECS`, kill entire process group on timeout/drop.
- Never dirty the project's git working tree by default; write atomically into `~/.harness/cache/scip/<workdir-hash>/` only after exit code `0` and valid SCIP decode.
- `harness code index` must remain **blocked** in Plan Mode.

---

## Atomic Tasks

### `[x]` T6.1 — Implement built-in indexer registry & `.harness/scip.json` custom indexer merger
- **Depends on:** `T5.4`
- **Files:** `src/code/scip/indexer.rs`, `src/code/scip/config.rs`, `src/code/scip/mod.rs`
- **Deliverables:**
  - Built-in detection table in `src/code/scip/indexer.rs`:
    - `rust`: `Cargo.toml` → `rust-analyzer` (`rust-analyzer scip . --output {out}`)
    - `typescript`: `tsconfig.json` / `package.json` → `scip-typescript` (`scip-typescript index --output {out}`)
    - `python`: `pyproject.toml` / `setup.py` → `scip-python` (`scip-python index . --output-file {out}`)
    - `go`: `go.mod` → `scip-go` (`scip-go --output {out}`)
    - `java`: `pom.xml` / `build.gradle` / `build.gradle.kts` / `build.sbt` → `scip-java` (`scip-java index --output {out}`)
    - `clang`: `compile_commands.json` → `scip-clang` (`scip-clang --compdb-path=compile_commands.json --index-output-path={out}`)
    - `dotnet`: `*.sln` / `*.csproj` → `scip-dotnet` (`scip-dotnet index --output {out}`)
  - `detect_indexers(workdir: &Path) -> Vec<DetectedIndexer>` checking marker files, custom `.harness/scip.json` `indexers`, and binary presence on `PATH` (each reporting `available: bool` + install hint).
- **Done when:** Detection logic compiles cleanly and handles polyglot workspaces with multiple markers.

### `[x]` T6.2 — Implement sandboxed SCIP indexer execution & atomic cache swap
- **Depends on:** `T6.1`
- **Files:** `src/code/scip/indexer.rs`, `src/tool/subprocess.rs` (make `configure_sandboxed_command` / `kill_process_group` `pub(crate)` if needed)
- **Deliverables:**
  - `run_indexers(workdir, opts: IndexRunOptions) -> Result<IndexRunReport>`:
    - Resolves target indexers (all configured/available, or filtered by `--indexer <name>`).
    - Allocates `<target>.tmp.<pid>` inside `~/.harness/cache/scip/<workdir-hash>/` (or explicit `--out`).
    - Substitutes `{out}` safely (with shell quoting), runs in specified `cwd` with `configure_sandboxed_command` (`process_group(0)` + `sensitive_env_vars_to_scrub()`), clamps timeout to `MAX_TIMEOUT_SECS` (default `120s`), and calls `kill_process_group` on timeout/drop.
    - Verifies exit code `0` AND validates the output file decodes cleanly via `decode_index` before atomically renaming `<tmp>` → `<target>`.
    - Cleans up `<tmp>` on failure so an existing valid `.scip` file is never overwritten by a failed run.
    - Produces actionable error/summary when markers exist but indexer binaries are missing on `PATH`.
- **Done when:** `run_indexers` compiles cleanly with zero warnings and zero `.unwrap()`/`.expect()`.

### `[x]` T6.3 — Wire `harness code index` CLI & add indexer-available prompt hint
- **Depends on:** `T6.2`
- **Files:** `src/config/cli.rs`, `src/headless.rs`, `src/code/mod.rs`, `src/code/format.rs`
- **Deliverables:**
  - Add `CodeCommands::Index { indexer: Option<String>, timeout: u64, out: Option<PathBuf>, list_indexers: bool }` to `src/config/cli.rs` and dispatch in `src/headless.rs`.
  - Include detected indexers (installed vs missing) in `harness code status`.
  - Update `format_prompt_section`: when no `.scip` index exists yet *and* at least one matching indexer binary is present on `PATH`, append a single line noting that `harness code index` (supports `background: true`) can upgrade queries from `[syntax-only]` to compiler-accurate `[scip]`.
- **Done when:** `harness code status` and `harness code index --list-indexers` work cleanly on the `harness` repo.

### `[x]` T6.4 — Add Phase 6 indexer tests & pass Phase 6 verification gate
- **Depends on:** `T6.3`
- **Files:** `src/code/tests.rs`, `src/guardrails/tests.rs`
- **Tests to add:**
  - Mock executable script on temporary `PATH` producing a valid encoded `.scip` file verifies auto-detection and atomic write into cache dir (git tree untouched).
  - Custom `.harness/scip.json` indexer with `cwd` runs in subdirectory and merges into multi-index queries.
  - Failing or timed-out mock indexer cleans up temp file, kills child process group, and preserves previously cached valid `.scip`.
  - Missing indexer binary returns clear diagnostic naming the detected language and missing binary.
  - Plan Mode explicitly blocks `harness code index` and `harness code index --list-indexers`.
- **Done when:** `./scripts/check.sh` passes all stages (`rules`, `fmt`, `clippy`, `test`, `deny`, `msrv`, `semver`).
