# Plan: Unified Code Intelligence (Tree-sitter + SCIP) for `harness`

Status: proposed  
Decision date: 2026-12-17

## Goals

1. **Zero-install structural baseline (Tree-sitter):** Works out of the box on day one with no external tools or indexing step—providing instant repo maps, file outlines, exact AST symbol body slicing, syntax checks, and syntax-level symbol navigation across common languages, even on half-edited files that do not compile yet.
2. **Optional compiler-accurate semantic upgrade (SCIP):** Language-agnostic Protobuf reader + pluggable indexer runner that upgrades `def`, `refs`, `impls`, and `search` to type-checked, cross-file precision whenever a `.scip` index exists (including polyglot monorepos and languages outside the bundled Tree-sitter grammars).
3. **One unified interface (`harness code`):** A single CLI surface over `bash` that automatically picks the best backend per query and labels provenance honestly (`[scip]`, `[scip, stale]`, or `[syntax-only]`), so the agent never has to juggle two command sets or confuse heuristic name matches with compiler-verified references.
4. **Works seamlessly with or without SCIP:**
   - Without SCIP or any external indexer installed: Tree-sitter powers `harness code` immediately; zero errors, zero wasted setup.
   - With SCIP available (existing `index.scip`, CI artifact, `harness code index`, `/code index`, or opt-in background `/code auto on`): semantic queries upgrade automatically while Tree-sitter continues handling always-fresh AST operations (`map`, `outline`, `show`, `check`) and fallback for stale or unindexed files.
5. **Preserve `harness` core design & verification rules:**
   - **Two-tool design:** No new built-in LLM tools (zero tool-schema bloat). Exposed via `harness code <subcommand>` over `bash` (matching `harness jobs` / `harness run`) and `h.code` in `execute_code`.
   - **First-class Plan Mode support:** All read-only `harness code` queries are allowlisted in Plan Mode; `harness code index` is blocked in Plan Mode.
   - **Clean dependency & safety hygiene:** `#![forbid(unsafe_code)]` in `harness`; SCIP Protobuf decoder uses **zero new crates**; Tree-sitter uses MIT-licensed official grammars aligned on a single `tree-sitter` ABI version passing `cargo deny check` and MSRV `1.90`.
   - **Clean git working tree:** Generated SCIP indexes default to `~/.harness/cache/scip/<workdir-hash>/` (keyed via existing `crate::crypto::sha256_bytes`), while still discovering repo-local `index.scip` and `.harness/scip/*.scip`.
   - **Repo verification gates:** Every phase is a single atomic Conventional Commit that passes `./scripts/check.sh` (`rules`, `fmt`, `clippy`, `test`, `deny`, `msrv`, `semver`), adds zero `#[allow(dead_code)]`, adds zero `.unwrap()`/`.expect()` (including tests, respecting `UNWRAP_BUDGET`), keeps `src/code/` free of stdout/stderr printing and `ratatui`/`crossterm`, and never raises the frozen `ui -> tui` import budget (`31`).

---

## Tiered Backend Routing Matrix

| Subcommand | Backend Routing | Provenance / Fallback Behavior |
|---|---|---|
| `harness code status` | Both | Lists bundled Tree-sitter languages, active SCIP index(es), staleness count, and detected SCIP indexers on `PATH` |
| `harness code map [path]` | **Tree-sitter** | Always fresh; compact ranked repo map of files & top symbol signatures |
| `harness code outline <file>` | **Tree-sitter** (+ SCIP docs if fresh) | Always fresh & exact AST spans; falls back to SCIP-only outline for languages without a bundled Tree-sitter grammar |
| `harness code show <file>:<sym\|line>` | **Tree-sitter** | Always fresh; extracts exact AST node body (function/method/struct/impl/class) with line numbers |
| `harness code check <file...>` | **Tree-sitter** | Always fresh; reports `ERROR` / `MISSING` syntax nodes in <1 ms per file |
| `harness code search <query>` | **SCIP** → **Tree-sitter** | Uses SCIP definitions when indexed; merges/falls back to Tree-sitter (`[syntax-only]`) for unindexed/stale files |
| `harness code def <target>` | **SCIP** → **Tree-sitter** | Compiler-accurate definition + signature + docs (`[scip]`); falls back to Tree-sitter (`[syntax-only]`) if absent/unindexed |
| `harness code refs <target>` | **SCIP** → **Tree-sitter** | Compiler-accurate references with `[def]/[read]/[write]/[import]` (`[scip]`); falls back to comment/string-free identifier search (`[syntax-only]`) |
| `harness code impls <target>` | **SCIP** → **Tree-sitter** | Compiler-accurate `Relationship` edges (`[scip]`); falls back to structural `impl`/inheritance query (`[syntax-only]`) |
| `harness code index` | **SCIP indexer runner** | Mutating (blocked in Plan Mode); runs configured or auto-detected SCIP indexer(s) into `~/.harness/cache/scip/<hash>/` |

---

## Architectural Decisions

- **Bundled Tree-sitter grammars (Phase 1):** Pin a single `tree-sitter` ABI version (e.g. `0.25`) across MIT-licensed official grammar crates so `cargo deny check` has zero license or duplicate-version warnings:
  - Rust, TypeScript (+ TSX), JavaScript, Python, Go, C, C++, Java, C#, Ruby, Bash.
  - Files outside this set still work with `rg`—and gain full semantic queries if a SCIP index is provided for that language.
- **Workspace file enumeration without extra walker crates (`src/code/files.rs`):**
  - Prefer `git ls-files --cached --others --exclude-standard` inside git repos so `.gitignore` rules are respected exactly, with a bounded recursive `std::fs` fallback (skipping `.git`, `target`, `node_modules`, `dist`, `build`, `.venv`, `__pycache__`, and binary/oversized files) outside git repos.
- **SCIP correctness invariants:**
  - **Local symbol scoping:** SCIP symbols starting with `"local "` are document-scoped and keyed by `(index_id, doc_id, symbol)`, never merged globally across documents.
  - **Position encoding & UTF-8 safety:** Honor `Document.position_encoding` (`UTF-8`, `UTF-16`, `UTF-32`) and slice all source snippets strictly at valid UTF-8 character boundaries.
  - **Path normalization & traversal safety:** Normalize relative paths (`\` → `/`, strip `./`, prepend monorepo `cwd` prefix) and reject `..` or absolute paths when reading snippets from disk.
  - **Staleness transparency:** Compare source file `mtime` against the owning `.scip` `mtime`; mark modified files `[stale]` inline instead of silently returning shifted line numbers.
  - **Process safety for indexing:** Run SCIP indexers via `configure_sandboxed_command` (`process_group(0)` + `sensitive_env_vars_to_scrub()`), clamp timeout to `MAX_TIMEOUT_SECS`, kill the full process group on timeout/drop, and atomically rename the `.scip` output only on exit code `0`.
- **Index generation ergonomics (3 non-intrusive paths):**
  1. **Zero-action default:** Tree-sitter works immediately with no indexing.
  2. **On-demand (user or agent):** `harness code index` / `/code index`—and when an indexer binary is detected on `PATH` without a `.scip` file yet, the prompt includes a 1-line note so the agent can trigger it for large refactors.
  3. **Opt-in background auto-index:** `--scip-auto` / `/code auto on` (persisted in `~/.harness/prefs.json` or `.harness/scip.json`) triggers non-blocking background indexing on startup when stale or missing, never delaying startup or running silently in untrusted repos by default.
- **Bounded output:** All query subcommands enforce sensible default `--limit` caps and report `... (+N more)` so large repos or ubiquitous symbols never blow up LLM context.

---

## Planned Module Layout

| File | Responsibility |
|---|---|
| `src/code/mod.rs` | Unified `CodeWorkspace` façade, tiered `SCIP → Tree-sitter` routing, fast `format_prompt_section(workdir, ...)` |
| `src/code/model.rs` | Backend-agnostic query DTOs (`Provenance`, `CodeStatus`, `RepoMap`, `FileOutline`, `SymbolSlice`, `SearchHit`, `DefResult`, `RefGroup`, `ImplResult`, `SyntaxDiagnostic`) |
| `src/code/format.rs` | Concise LLM/terminal text rendering and `Serialize` JSON output (zero stdout/stderr printing) |
| `src/code/files.rs` | `.gitignore`-aware workspace file discovery, path normalization, traversal guard, UTF-8-safe snippet extraction |
| `src/code/treesitter/mod.rs` | Bundled grammar registry, parser lifecycle, `outline`, `show`, `check`, `map`, `search`, `def`, `refs`, `impls` |
| `src/code/treesitter/queries.rs` | Per-language `.scm` queries (definitions, references, enclosing spans, impl/inheritance) and reference-weighted repo-map ranking |
| `src/code/scip/proto.rs` | Dependency-free Protobuf wire decoder for `scip.proto` (skips unknown fields safely, recursion-depth capped) |
| `src/code/scip/model.rs` | Typed SCIP structs (`ScipIndex`, `Metadata`, `ToolInfo`, `Document`, `Occurrence`, `ScipRange`, `SymbolRole`, `SymbolInfo`, `SymbolKind`, `Relationship`) |
| `src/code/scip/config.rs` | `.harness/scip.json` schema, multi-index discovery order, `~/.harness/cache/scip/<sha256>/` resolution |
| `src/code/scip/query.rs` | `ScipWorkspace` multi-index loader, local-symbol scoping, UTF-8/UTF-16 range matching, staleness tracking |
| `src/code/scip/indexer.rs` | Built-in language marker → indexer registry, `.harness/scip.json` custom/monorepo indexers, sandboxed execution, atomic temp-file swap |
| `src/code/scip/cache.rs` | Pure-Rust versioned binary inverted-index sidecar cache for large `.scip` files (`>= 2 MiB`) |
| `src/code/tests.rs` | Unit, multi-language Tree-sitter, in-memory SCIP Protobuf encoder, UTF-8, corruption, staleness, and fallback tests |
| `src/config/cli.rs` | `SubCommand::Code(CodeArgs)`, `--no-code-intel` / `HARNESS_NO_CODE_INTEL`, `HARNESS_SCIP_INDEX`, `--scip-auto` |
| `src/config/prompt.rs` | Unified `append_code_intel(&mut prompt, ...)` |
| `src/guardrails/plan_mode.rs` | Allow read-only `harness code status\|map\|outline\|show\|search\|def\|refs\|impls\|check` in Plan Mode; block `harness code index` |
| `src/headless.rs`, `src/main.rs` | Pre-TUI `SubCommand::Code` dispatch and bounded output/exit-code handling |
| `src/tool/harness_api.py` | `h.code` Python REPL façade over `harness code --json` |
| `src/agent/events.rs`, `src/tui/commands/`, `src/tui/events/agent.rs`, `src/prefs.rs` | Non-blocking `/code [status\|index\|auto on\|off]` slash command, `AgentEvent::CodeIndexFinished`, and toast notification |

---

## Phased Atomic Implementation Plan

Each phase is a single self-contained Conventional Commit with zero dead code that passes `./scripts/check.sh`.

### Phase 1: Tree-sitter Core — File Outline, Symbol Body Slicing & Syntax Check

**Commit:** `feat(code): add Tree-sitter core for file outlines, symbol slicing, and syntax checks`

**Files:**
- Edit `Cargo.toml`, `src/lib.rs`
- Create `src/code/mod.rs`, `src/code/model.rs`, `src/code/files.rs`, `src/code/format.rs`, `src/code/treesitter/mod.rs`, `src/code/treesitter/queries.rs`, `src/code/tests.rs`

**Tasks:**
1. Add `tree-sitter` and aligned MIT-licensed official grammars (Rust, TypeScript/TSX, JavaScript, Python, Go, C, C++, Java, C#, Ruby, Bash) to `Cargo.toml`; verify `cargo deny check` and MSRV `1.90` pass cleanly.
2. Implement `src/code/files.rs` (path normalization, path-traversal guard, UTF-8-safe line/column snippet extraction, file size cap).
3. Implement `src/code/treesitter/` single-file structural operations:
   - `language_for_path(path)` mapping extensions to bundled grammars and compiled queries.
   - `outline(file, limit)` — extracts top-level and nested definitions (functions, methods, structs, enums, traits, classes, interfaces, impl blocks) with signature lines and exact 1-based `start_line..=end_line` spans.
   - `show(file, target)` — resolves a symbol name (e.g. `Agent::run_turn` or `run_turn`) or line number to its exact AST node body with line numbers, bounded safely at UTF-8 boundaries.
   - `check(files)` — parses each file and reports Tree-sitter `ERROR` / `MISSING` nodes (`file:line:col` + offending line excerpt).
4. Implement shared DTOs (`src/code/model.rs`) and compact text + JSON formatters (`src/code/format.rs`).
5. Add tests in `src/code/tests.rs` covering Rust, TypeScript, Python, Go, non-ASCII UTF-8 identifiers/comments, broken/incomplete mid-edit syntax, unsupported extensions, and zero `.unwrap()`/`.expect()`.

**Acceptance criteria:**
- `outline`, `show`, and `check` work across all bundled languages with zero external tools installed.
- `./scripts/check.sh` (including `deny` and `msrv`) passes cleanly.

---

### Phase 2: Tree-sitter Workspace Navigation — Repo Map, Search, Def, Refs & Impls

**Commit:** `feat(code): add Tree-sitter repo map and workspace-wide structural queries`

**Files:**
- Edit `src/code/files.rs`, `src/code/model.rs`, `src/code/format.rs`, `src/code/treesitter/mod.rs`, `src/code/treesitter/queries.rs`, `src/code/mod.rs`, `src/code/tests.rs`

**Tasks:**
1. Implement `.gitignore`-aware workspace file enumeration in `src/code/files.rs` (`git ls-files --cached --others --exclude-standard` with bounded `std::fs` fallback skipping common build/vendor dirs and binary/oversized files).
2. Implement workspace-wide Tree-sitter queries in `src/code/treesitter/`:
   - `map(workdir, scope_path, limit)` — builds a compact **Repo Map** by extracting definitions and identifier references across supported files, ranking files/symbols by cross-file reference frequency so the most central APIs appear first within the line budget.
   - `search(workdir, query, limit)` — ranked definition search across workspace files (exact > suffix/qualified > substring).
   - `def(workdir, target)` — resolves `file:line[:col]` (extracting the identifier node under the cursor) or symbol name to syntax-level definitions tagged `Provenance::SyntaxOnly`.
   - `refs(workdir, target, limit)` — finds identifier/call/type occurrences across parsed ASTs (automatically excluding comments and string literals!) grouped by file, tagged `Provenance::SyntaxOnly`.
   - `impls(workdir, target, limit)` — structural lookup for `impl Trait for Type`, `class A implements B`, subclass inheritance, etc., tagged `Provenance::SyntaxOnly`.
3. Add tests in `src/code/tests.rs` verifying:
   - `refs` ignores matches inside comments and string literals.
   - `map` ranks heavily referenced symbols ahead of leaf helpers and stays within `--limit`.
   - `def` / `impls` work across multi-file Rust, TypeScript, and Python fixtures and always report `SyntaxOnly` provenance.

**Acceptance criteria:**
- Full workspace navigation works zero-install via Tree-sitter library APIs.
- `./scripts/check.sh` passes cleanly.

---

### Phase 3: Unified `harness code` CLI & Plan Mode Read-Only Allowlist

**Commit:** `feat(cli): add harness code subcommands and Plan Mode read-only allowlist`

**Files:**
- Edit `src/config/cli.rs`, `src/headless.rs`, `src/main.rs`, `src/guardrails/plan_mode.rs`, `src/guardrails/tests.rs`, `src/config/tests.rs`

**Tasks:**
1. Add `SubCommand::Code(CodeArgs)` to `src/config/cli.rs` with `--json` and subcommands:
   - `status`
   - `map [path] [--limit N]`
   - `outline <file> [--limit N]`
   - `show <file>:<symbol_or_line> [--max-lines N]`
   - `search <query> [--limit N]`
   - `def <target>`
   - `refs <target> [--limit N]`
   - `impls <target> [--limit N]`
   - `check <file...>`
2. Add `run_code_subcommand(...) -> i32` in `src/headless.rs` and dispatch `SubCommand::Code` in `src/main.rs` (pre-TUI, before API-key checks, matching `jobs`, `run`, `mcp`), bounding stdout via `truncate_output`.
3. Extend `classify_harness_plan_mode` in `src/guardrails/plan_mode.rs`:
   - Allow read-only `harness code status|map|outline|show|search|def|refs|impls|check` (with standard flags).
   - Reject unknown `harness code <other>` subcommands (including `index` in Phase 6) and preserve redirection/substitution/background blocks.
4. Add CLI parsing and Plan Mode allow/block tests in `src/config/tests.rs` and `src/guardrails/tests.rs`.

**Acceptance criteria:**
- `harness code ...` works end-to-end in shell, `bash` tool calls, and read-only Plan Mode with zero external dependencies.
- `./scripts/check.sh` passes cleanly.

---

### Phase 4: Pure-Rust SCIP Wire Decoder, Multi-Index Discovery & Query Engine

**Commit:** `feat(code): add pure-Rust SCIP wire decoder and multi-index query engine`

**Files:**
- Create `src/code/scip/mod.rs`, `src/code/scip/proto.rs`, `src/code/scip/model.rs`, `src/code/scip/config.rs`, `src/code/scip/query.rs`
- Edit `src/code/mod.rs`, `src/code/tests.rs`

**Tasks:**
1. Implement dependency-free Protobuf wire reader in `src/code/scip/proto.rs` (varints, packed/unpacked `int32`, UTF-8 strings, nested messages, safe skipping of unknown fields for forward compatibility, recursion-depth cap).
2. Decode core `scip.proto` messages into `src/code/scip/model.rs`:
   - `Index` (`metadata`, `documents`, `external_symbols`)
   - `Metadata` (`version`, `tool_info`, `project_root`, `text_document_encoding`) & `ToolInfo`
   - `Document` (`relative_path`, `occurrences`, `symbols`, `language`, `text`, `position_encoding`)
   - `Occurrence` (`range` 3- and 4-element normalization, `symbol`, `symbol_roles`, `enclosing_range`, `override_documentation`, plus typed range fields `7..=10`)
   - `SymbolInformation` (`symbol`, `documentation`, `relationships`, `kind`, `display_name`, `signature_documentation.text`, `enclosing_symbol`)
   - `Relationship` (`symbol`, `is_reference`, `is_implementation`, `is_type_definition`, `is_definition`)
3. Implement `.harness/scip.json` config (`enabled`, `indexes`, `indexers`) and multi-index discovery in `src/code/scip/config.rs`:
   1. Explicit override (`--scip-index` / `HARNESS_SCIP_INDEX`)
   2. Configured `indexes` in `.harness/scip.json` (with optional monorepo `root_prefix`)
   3. Cache dir `~/.harness/cache/scip/<sha256(canonical_workdir)>/*.scip` (via `crate::crypto::sha256_bytes`)
   4. Project-local `.harness/scip/*.scip` and `<workdir>/index.scip`
4. Implement `ScipWorkspace` in `src/code/scip/query.rs`:
   - Merge multiple `.scip` files (polyglot monorepos), scoping `"local "` symbols strictly to `(index_id, doc_id, symbol)`.
   - Convert 1-based user lines/columns safely across `UTF-8`, `UTF-16`, and `UTF-32` encodings.
   - Implement `status`, `outline`, `search`, `definition`, `references` (with role filtering: `def|read|write|import`), and bidirectional `implementations`.
   - Compare source file `mtime` vs owning `.scip` `mtime` to produce per-file `is_stale`, and distinguish `NotIndexed` from empty matches.
5. Add an in-memory Protobuf test encoder in `src/code/tests.rs` and test round-trip decoding, unknown fields, truncated/corrupted bytes, non-ASCII UTF-8/UTF-16 columns, local-symbol isolation, multi-index merging, and staleness detection.

**Acceptance criteria:**
- SCIP decoding and querying work with zero new crates, zero panics, and full test coverage.
- `./scripts/check.sh` passes cleanly.

---

### Phase 5: Unified Tiered Routing (`SCIP` → `Tree-sitter`) & Prompt Integration

**Commit:** `feat(code): unify SCIP and Tree-sitter tiered routing and prompt guidance`

**Files:**
- Edit `src/code/mod.rs`, `src/code/model.rs`, `src/code/format.rs`, `src/config/cli.rs`, `src/config/prompt.rs`, `src/headless.rs`, `src/guardrails/plan_mode.rs`, `src/code/tests.rs`, `src/config/tests.rs`

**Tasks:**
1. Connect `ScipWorkspace` and Tree-sitter inside `CodeWorkspace` (`src/code/mod.rs`):
   - Add `--backend auto|scip|treesitter`, `--scip-index <path>` (`HARNESS_SCIP_INDEX`), and `--role def|read|write|import` (for `refs`) to `CodeArgs` (and allow those read-only flags in `classify_harness_plan_mode`).
   - Route per the Tiered Backend Routing Matrix:
     - `map`, `show`, `check` → Tree-sitter (always fresh).
     - `outline` → Tree-sitter when language is bundled (optionally attaching SCIP docs when fresh), falling back to SCIP for non-bundled languages.
     - `search`, `def`, `refs`, `impls` → SCIP when available and covering the target (`[scip]` or `[scip, stale]` on modified files), seamlessly falling back to Tree-sitter (`[syntax-only]`) when no SCIP index exists or a file is unindexed.
   - Include explicit provenance headers in text output and `"provenance"` fields in `--json` output.
2. Add `--no-code-intel` (`HARNESS_NO_CODE_INTEL`) to `Config` and wire `append_code_intel(...)` in `src/config/prompt.rs`:
   - Performs **only** a fast stat check for SCIP presence (never parses `.scip` or walks files on startup).
   - Appends a compact `# Code Navigation` section advertising `harness code map|outline|show|search|def|refs|impls|check`, noting whether compiler-accurate `[scip]` or `[syntax-only]` Tree-sitter mode is currently active, and instructing the agent to use `rg` for literal text or stale files.
   - Suppressed completely when `--no-code-intel` is passed.
3. Add end-to-end tests in `src/code/tests.rs` and `src/config/tests.rs` covering:
   - Same query returning `[syntax-only]` without `.scip` and upgrading automatically to `[scip]` when `.scip` is present.
   - Modifying a file triggers `[scip, stale]` while `outline`/`show`/`check` remain exact via Tree-sitter.
   - Language without bundled Tree-sitter grammar still works via SCIP.
   - `--backend scip` without an index returns a clear actionable error; `--no-code-intel` keeps the prompt unchanged.

**Acceptance criteria:**
- Unified tiered routing works seamlessly with or without SCIP across both bundled and arbitrary SCIP languages.
- `./scripts/check.sh` passes cleanly.

---

### Phase 6: Pluggable Language-Agnostic SCIP Indexer Runner (`harness code index`)

**Commit:** `feat(code): add pluggable language-agnostic SCIP indexer runner`

**Files:**
- Create `src/code/scip/indexer.rs`
- Edit `src/code/scip/mod.rs`, `src/code/mod.rs`, `src/config/cli.rs`, `src/config/prompt.rs`, `src/headless.rs`, `src/guardrails/tests.rs`, `src/code/tests.rs`

**Tasks:**
1. Implement built-in language marker → indexer registry in `src/code/scip/indexer.rs`:
   - Rust (`Cargo.toml` → `rust-analyzer scip . --output {out}`)
   - TypeScript / JS (`tsconfig.json` / `package.json` → `scip-typescript index --output {out}`)
   - Python (`pyproject.toml` / `setup.py` → `scip-python index . --output-file {out}`)
   - Go (`go.mod` → `scip-go --output {out}`)
   - Java / Kotlin / Scala (`pom.xml` / `build.gradle` / `build.gradle.kts` / `build.sbt` → `scip-java index --output {out}`)
   - C / C++ (`compile_commands.json` → `scip-clang --compdb-path=compile_commands.json --index-output-path={out}`)
   - C# / .NET (`*.sln` / `*.csproj` → `scip-dotnet index --output {out}`)
2. Merge custom/monorepo `indexers` from `.harness/scip.json` (`name`, `command`, optional `cwd`, optional `output`, optional `timeout_secs`).
3. Execute indexers safely:
   - Use sandboxed subprocess configuration (`process_group(0)` + `sensitive_env_vars_to_scrub()`), clamp timeout to `MAX_TIMEOUT_SECS` (default `120s`), and kill the entire process group on timeout or drop.
   - Write to `<target>.tmp.<pid>` inside `~/.harness/cache/scip/<workdir-hash>/` (or explicit `--out`) and atomically rename into place only after exit code `0` and valid SCIP decode verification.
   - Report detected project markers and clear install/config hints when an indexer binary is missing on `PATH` (without affecting Tree-sitter operation).
4. Wire `harness code index [--indexer <name>] [--timeout <secs>] [--out <path>] [--list-indexers]` in `src/config/cli.rs` and `src/headless.rs`, and add a Plan Mode test verifying `harness code index` is **blocked**.
5. Update `format_prompt_section`: when no `.scip` index exists yet *and* a matching SCIP indexer is detected on `PATH`, add a single line noting the agent may run `harness code index` (e.g. with `background: true`) to upgrade from `[syntax-only]` to compiler-accurate `[scip]`.
6. Add tests using mock executable scripts on a temporary `PATH` (no real indexers needed in CI): auto-detection, custom monorepo `cwd`, timeout/failure preserving previous valid index, missing indexer diagnostics.

**Acceptance criteria:**
- Users and agents can generate/refresh SCIP indexes for any language without dirtying git status.
- `./scripts/check.sh` passes cleanly.

---

### Phase 7: Python REPL API (`h.code`), TUI `/code` Command & Opt-In Background Auto-Index

**Commit:** `feat(tui): add /code slash command, h.code Python API, and opt-in SCIP auto-index`

**Files:**
- Edit `src/tool/harness_api.py`, `src/tool/tests.rs`
- Edit `src/prefs.rs`, `src/config/cli.rs`, `src/agent/events.rs`, `src/tui/commands/mod.rs`, `src/tui/commands/misc_cmds.rs`, `src/tui/events/agent.rs`, `src/tui/mod.rs`, `src/tui/tests.rs`

**Tasks:**
1. Add `h.code` namespace to `src/tool/harness_api.py`:
   - `h.code.status()`, `map()`, `outline()`, `show()`, `search()`, `definition()`, `references()`, `implementations()`, `check()` backed by `harness code --json ...`.
   - Returns structured in-memory dataclasses with `.provenance`, `.stale_files`, and concise `.summary()` helpers so multi-hop analysis in `execute_code` stays compact in LLM context.
   - Document under `h.help("code")`.
2. Add `/code [status|index|auto on|off]` to `SLASH_COMMANDS` in `src/tui/commands/mod.rs`:
   - `/code` / `/code status`: prints immediate Tree-sitter + SCIP status in transcript (never blocks).
   - `/code index`: launches background `tokio::spawn` indexing (guarded against concurrent runs), emits `AgentEvent::CodeIndexFinished { result }`, and displays a toast notification.
   - `/code auto on|off`: toggles opt-in `scip_auto_index: bool` in `~/.harness/prefs.json` (also configurable via `--scip-auto` CLI flag or `"auto_index": true` in `.harness/scip.json`). When enabled, TUI startup spawns non-blocking background SCIP indexing if an indexer is available and the cache is missing or older than `HEAD`.
   - Keep `src/ui` `crate::tui` import count `<= 31`.
3. Add Python REPL integration tests (`src/tool/tests.rs`) and TUI command/event/`TestBackend` tests (`src/tui/tests.rs`).

**Acceptance criteria:**
- `execute_code` gains structured in-memory `h.code` queries; TUI gains non-blocking `/code` management and optional background auto-refresh.
- `./scripts/check.sh` passes cleanly.

---

### Phase 8: Sidecar Binary Cache for Large SCIP Indexes & Documentation

**Commit:** `perf(code): add SCIP sidecar binary cache and code intelligence docs`

**Files:**
- Create `src/code/scip/cache.rs`
- Edit `src/code/scip/query.rs`, `src/code/scip/mod.rs`, `src/code/tests.rs`, `README.md`, `CHANGELOG.md`

**Tasks:**
1. Implement a pure-Rust, versioned binary inverted-index sidecar cache in `src/code/scip/cache.rs`:
   - Stored in `~/.harness/cache/scip/<workdir-hash>/<source-hash>.hcache`.
   - Activated automatically for `.scip` files `>= 2 MiB` (smaller files decode directly without extra disk I/O).
   - Validates magic bytes, format version, source file length, and source `mtime` (nanoseconds); silently discards and rebuilds from the source `.scip` on any mismatch or corruption.
   - Indexed lookup tables: `symbol_id -> occurrences/info/relationships`, `doc_id -> outline`, `lowercase_name -> symbol_ids`.
2. Add tests verifying cache hit, invalidation on `.scip` modification, corruption fallback, and exact query parity between cached and uncached execution.
3. Update `README.md` (unified `harness code`, bundled Tree-sitter languages, optional SCIP / `.harness/scip.json`, env vars `HARNESS_SCIP_INDEX` / `HARNESS_NO_CODE_INTEL`, `/code` TUI command) and add a `## [Unreleased]` entry in `CHANGELOG.md`.

**Acceptance criteria:**
- Large SCIP indexes query rapidly with identical output to uncached decoding and full corruption resilience.
- `./scripts/check.sh` passes all stages (`rules`, `fmt`, `clippy`, `test`, `deny`, `msrv`, `semver`).

---

## Verification Checklist (Run After Every Phase)

```sh
./scripts/check.sh
```

Specifically verify:
- `cargo deny check` passes cleanly (all `tree-sitter` crates MIT-licensed and aligned on one ABI version; zero external crates for SCIP protobuf).
- Zero `#[allow(dead_code)]`, zero new `.unwrap()`/`.expect()` across `src/` (including tests).
- No `println!`/`eprintln!` or `ratatui`/`crossterm` imports inside `src/code/`.
- `src/ui` `crate::tui` import count stays `<= 31`.
- Non-ASCII UTF-8, mid-edit broken syntax, and truncated/corrupted binary inputs are covered in `src/code/tests.rs`.
- `harness code` works out of the box with zero external tools installed and upgrades seamlessly when a SCIP index is present.
