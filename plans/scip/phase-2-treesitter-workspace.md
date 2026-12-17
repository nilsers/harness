# Phase 2 Tasks: Tree-sitter Workspace Navigation — Repo Map, Search, Def, Refs & Impls

- **Parent plan:** [`../scip.md`](../scip.md)
- **Task index:** [`../scip-tasks.md`](../scip-tasks.md)
- **Previous phase:** [`phase-1-treesitter-core.md`](phase-1-treesitter-core.md)
- **Next phase:** [`phase-3-code-cli-plan-mode.md`](phase-3-code-cli-plan-mode.md)
- **Commit:** `feat(code): add Tree-sitter repo map and workspace-wide structural queries`

## Guardrails

- Zero `#[allow(dead_code)]` and zero `.unwrap()` / `.expect()` (including tests).
- `src/code/` must not import `ratatui`/`crossterm` and must not print to stdout/stderr.
- Slice source snippets only at valid UTF-8 character boundaries; tag all Tree-sitter semantic approximations `Provenance::SyntaxOnly`.

---

## Atomic Tasks

### `[ ]` T2.1 — Implement `.gitignore`-aware workspace file enumeration
- **Depends on:** `T1.5`
- **Files:** `src/code/files.rs`
- **Deliverables:**
  - `list_workspace_files(workdir: &Path, scope_rel: Option<&str>, max_files: usize) -> Result<Vec<String>>`:
    - Primary path: runs `git ls-files -z --cached --others --exclude-standard` inside `workdir` (splitting on `\0` so filenames with spaces/UTF-8 work cleanly).
    - Fallback path (non-git dirs or missing `git`): bounded recursive `std::fs::read_dir` skipping `.git`, `target`, `node_modules`, `dist`, `build`, `.venv`, `__pycache__`, `.harness`, and hidden vendor dirs.
    - Filters to files supported by `language_for_path` (or returns all normalized paths when requested), skips files larger than `MAX_PARSE_FILE_BYTES` (e.g. `1 MiB`), and sorts deterministically.
- **Done when:** Unit tests verify gitignored files are skipped, fallback walker skips `target/`/`node_modules/`, and `scope_rel` restricts output to a subdirectory.

### `[ ]` T2.2 — Add Tree-sitter reference, impl/inheritance queries & repo-map ranker
- **Depends on:** `T2.1`
- **Files:** `src/code/treesitter/queries.rs`
- **Deliverables:**
  - Per-language reference query (`@ref.name`) capturing identifier usages, call targets, and type references—explicitly excluding comments and string literals because queries match AST identifier/type nodes.
  - Per-language structural impl/inheritance query (`@impl.subject`, `@impl.target`, `@impl.node`) for:
    - Rust: `impl Trait for Type`
    - TS/JS/Java/C#: `extends` / `implements`
    - Python: base classes `class Child(Base):`
    - C++: base class specifiers
    - Ruby: `< Superclass` / `include Module`
  - Pure ranking helper `rank_repo_map_files(...)`: scores files and definitions by cross-file reference count (ignoring self-file hits) so central types/APIs rank ahead of leaf helpers.
- **Done when:** Every bundled language's reference and impl queries compile cleanly in unit tests.

### `[ ]` T2.3 — Implement workspace `map`, `search`, `def`, `refs`, `impls` & formatters
- **Depends on:** `T2.2`
- **Files:** `src/code/model.rs`, `src/code/treesitter/mod.rs`, `src/code/format.rs`, `src/code/mod.rs`
- **Deliverables:**
  - Add DTOs to `src/code/model.rs`: `CodeStatus`, `RepoMap`, `RepoMapFile`, `SearchHit`, `SearchResult`, `DefTarget` (`Location { path, line, col }` | `Symbol(String)`), `DefItem`, `DefResult`, `RefOccurrence`, `RefFileGroup`, `RefsResult`, `ImplEntry`, `ImplsResult`.
  - Implement in `src/code/treesitter/mod.rs`:
    - `map(workdir, scope, limit)` — returns top-ranked files and symbol signatures within `limit` output lines.
    - `search(workdir, query, limit)` — ranked definition search (`exact > qualified suffix > case-insensitive substring`).
    - `def(workdir, target)` — resolves `file:line[:col]` (extracts identifier under cursor) or symbol name to syntax-level definitions with `Provenance::SyntaxOnly`.
    - `refs(workdir, target, limit)` — finds identifier/call/type occurrences grouped by file with UTF-8-safe source snippets and `Provenance::SyntaxOnly`.
    - `impls(workdir, target, limit)` — bidirectional structural lookup (implementors of trait/interface + traits/interfaces implemented by type) with `Provenance::SyntaxOnly`.
  - Add concise text formatters in `src/code/format.rs` and expose through `CodeWorkspace` in `src/code/mod.rs`.
- **Done when:** `cargo check --all-targets` passes with zero warnings.

### `[ ]` T2.4 — Add Phase 2 workspace tests & pass Phase 2 verification gate
- **Depends on:** `T2.3`
- **Files:** `src/code/tests.rs`
- **Tests to add:**
  - `refs` finds call sites and type usages across files while ignoring identical text in comments and string literals.
  - `map` ranks a heavily referenced shared module above unreferenced helpers and honors `limit`.
  - `search` ranks exact name matches ahead of substring matches.
  - `def` resolves both `src/foo.rs:10:5` cursor targets and bare symbol names, tagging `Provenance::SyntaxOnly`.
  - `impls` resolves both directions on Rust `impl Trait for Struct`, TypeScript `class A implements B`, and Python `class Sub(Base)`.
- **Done when:** `./scripts/check.sh` passes all stages (`rules`, `fmt`, `clippy`, `test`, `deny`, `msrv`, `semver`).
