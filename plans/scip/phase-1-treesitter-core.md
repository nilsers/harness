# Phase 1 Tasks: Tree-sitter Core — File Outline, Symbol Body Slicing & Syntax Check

- **Parent plan:** [`../scip.md`](../scip.md)
- **Task index:** [`../scip-tasks.md`](../scip-tasks.md)
- **Previous phase:** none
- **Next phase:** [`phase-2-treesitter-workspace.md`](phase-2-treesitter-workspace.md)
- **Commit:** `feat(code): add Tree-sitter core for file outlines, symbol slicing, and syntax checks`

## Guardrails

- Zero `#[allow(dead_code)]` and zero `.unwrap()` / `.expect()` (including tests, respecting `UNWRAP_BUDGET` in `scripts/check-rules.sh`).
- Keep `#![forbid(unsafe_code)]` in `src/lib.rs`.
- `src/code/` must not import `ratatui`/`crossterm` and must not print to stdout/stderr.
- Slice strings/snippets only at valid UTF-8 character boundaries.

---

## Atomic Tasks

### `[ ]` T1.1 — Add aligned Tree-sitter dependencies to `Cargo.toml`
- **Depends on:** none
- **Files:** `Cargo.toml`, `Cargo.lock`
- **Deliverables:**
  - Add `tree-sitter` and MIT-licensed official grammar crates aligned on a single ABI version (e.g. `tree-sitter = "0.25"` + matching `tree-sitter-rust`, `tree-sitter-typescript`, `tree-sitter-javascript`, `tree-sitter-python`, `tree-sitter-go`, `tree-sitter-c`, `tree-sitter-cpp`, `tree-sitter-java`, `tree-sitter-c-sharp`, `tree-sitter-ruby`, `tree-sitter-bash`).
  - Confirm zero duplicate `tree-sitter` major versions and zero disallowed licenses.
- **Done when:** `./scripts/check.sh --stage deny && ./scripts/check.sh --stage msrv` pass.

### `[ ]` T1.2 — Create shared code-intel DTOs and safe file/snippet utilities
- **Depends on:** `T1.1`
- **Files:** `src/code/model.rs`, `src/code/files.rs`
- **Deliverables:**
  - `src/code/model.rs`: `Provenance` (`SyntaxOnly` for Phase 1; extended in Phase 4/5), `SymbolKind`, `LineSpan`, `OutlineItem`, `FileOutline`, `SymbolSlice`, `SyntaxError`, `SyntaxCheckResult`. All derive `Debug, Clone, PartialEq, Eq, Serialize`.
  - `src/code/files.rs`:
    - `normalize_rel_path(path: &str) -> Result<String>` (converts `\` → `/`, strips leading `./`, rejects absolute paths and `..` traversal components).
    - `read_workspace_file(workdir: &Path, rel_path: &str, max_bytes: usize) -> Result<String>` (canonical boundary check + bounded read).
    - `slice_utf8_safe(line: &str, max_bytes: usize) -> &str` and `extract_numbered_lines(content: &str, start_line: usize, end_line: usize, max_lines: usize) -> (String, usize)` (1-based inclusive lines, UTF-8 boundary safe).
- **Done when:** Module compiles cleanly with zero `.unwrap()`/`.expect()` and zero warnings.

### `[ ]` T1.3 — Implement bundled grammar registry & single-file Tree-sitter queries
- **Depends on:** `T1.2`
- **Files:** `src/code/treesitter/mod.rs`, `src/code/treesitter/queries.rs`
- **Deliverables:**
  - `BundledLanguage` enum covering all 11 languages (`Rust`, `TypeScript`, `Tsx`, `JavaScript`, `Python`, `Go`, `C`, `Cpp`, `Java`, `CSharp`, `Ruby`, `Bash`).
  - `language_for_path(rel_path: &str) -> Option<BundledLanguage>` mapping common file extensions (`.rs`, `.ts`, `.mts`, `.cts`, `.tsx`, `.js`, `.jsx`, `.mjs`, `.cjs`, `.py`, `.pyi`, `.go`, `.c`, `.h`, `.cc`, `.cpp`, `.cxx`, `.hpp`, `.hh`, `.java`, `.cs`, `.rb`, `.sh`, `.bash`).
  - `bundled_language_names() -> &'static [&'static str]`.
  - Per-language compiled `tree_sitter::Query` definitions (cached via `OnceLock`) for definition extraction (`@def.node`, `@def.name`, kind metadata) and enclosing container names (e.g. `impl Foo` / `class Bar`).
- **Done when:** Every bundled grammar's query compiles cleanly at runtime (verified by a unit test iterating all `BundledLanguage` variants).

### `[ ]` T1.4 — Implement single-file `outline`, `show`, `check`, formatters, and library exports
- **Depends on:** `T1.3`
- **Files:** `src/code/treesitter/mod.rs`, `src/code/format.rs`, `src/code/mod.rs`, `src/lib.rs`
- **Deliverables:**
  - `treesitter::outline(workdir, rel_path, limit) -> Result<FileOutline>`: parses file, extracts sorted definitions with kind, qualified display name, signature line, and 1-based `start_line..=end_line` span; caps at `limit` with `truncated_count`.
  - `treesitter::show(workdir, rel_path, selector, max_lines) -> Result<SymbolSlice>`: resolves `ShowSelector::Line(usize)` (smallest enclosing definition containing line) or `ShowSelector::Symbol(String)` (exact qualified match > short name match), returning exact AST span lines with line numbers.
  - `treesitter::check(workdir, rel_paths) -> Result<SyntaxCheckResult>`: walks parsed tree for `is_error()` / `is_missing()` nodes, reporting `file:line:col`, node kind, and line snippet.
  - `src/code/format.rs`: compact LLM/terminal text formatters (`format_outline`, `format_symbol_slice`, `format_syntax_check`) + `to_json_pretty` helper.
  - `src/code/mod.rs` & `src/lib.rs`: expose `pub mod code;` with `CodeWorkspace::new(workdir)` delegating `outline`, `show`, `check`.
- **Done when:** `cargo check --all-targets` succeeds with zero warnings and zero unused code.

### `[ ]` T1.5 — Add Phase 1 tests & pass Phase 1 verification gate
- **Depends on:** `T1.4`
- **Files:** `src/code/tests.rs`
- **Tests to add:**
  - All `BundledLanguage` queries compile without query-syntax errors.
  - `outline` extracts expected items & exact spans across Rust, TypeScript, Python, and Go fixtures.
  - `show` resolves qualified symbol (`Foo::bar`), short symbol, and line number, and respects `max_lines` truncation.
  - `check` passes on valid files and pinpoints `ERROR`/`MISSING` nodes on broken mid-edit code (while `outline` still returns valid sibling symbols in the same broken file).
  - Non-ASCII UTF-8 identifiers/comments and path traversal (`../secret`) are handled safely.
- **Done when:** `./scripts/check.sh` passes all stages (`rules`, `fmt`, `clippy`, `test`, `deny`, `msrv`, `semver`).
