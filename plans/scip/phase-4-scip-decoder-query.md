# Phase 4 Tasks: Pure-Rust SCIP Wire Decoder, Multi-Index Discovery & Query Engine

- **Parent plan:** [`../scip.md`](../scip.md)
- **Task index:** [`../scip-tasks.md`](../scip-tasks.md)
- **Previous phase:** [`phase-3-code-cli-plan-mode.md`](phase-3-code-cli-plan-mode.md)
- **Next phase:** [`phase-5-unified-routing-prompt.md`](phase-5-unified-routing-prompt.md)
- **Commit:** `feat(code): add pure-Rust SCIP wire decoder and multi-index query engine`

## Guardrails

- **Zero new external crates** in `Cargo.toml` for SCIP decoding/querying; `#![forbid(unsafe_code)]`.
- Zero `#[allow(dead_code)]` and zero `.unwrap()` / `.expect()` (including tests).
- `src/code/scip/` must not import `ratatui`/`crossterm` and must not print to stdout/stderr.
- Scope `"local "` SCIP symbols per `(index_id, doc_id, symbol)` and handle UTF-8/UTF-16/UTF-32 columns without panicking.

---

## Atomic Tasks

### `[x]` T4.1 — Implement pure-Rust Protobuf wire reader primitives
- **Depends on:** `T3.4`
- **Files:** `src/code/scip/mod.rs`, `src/code/scip/proto.rs`
- **Deliverables:**
  - `WireReader<'a>` over `&'a [u8]` supporting:
    - `read_varint() -> Result<u64>` (bounds-checked, max 10 bytes, rejects truncated/overflowing varints).
    - `read_tag() -> Result<Option<(u32, u8)>>` (`field_number`, `wire_type`).
    - `read_bytes() -> Result<&'a [u8]>` (length-delimited slice with checked arithmetic).
    - `read_string() -> Result<String>` (validates UTF-8 via `std::str::from_utf8`).
    - `read_packed_i32(out: &mut Vec<i32>) -> Result<()>` (handles both packed wire type `2` and unpacked wire type `0`).
    - `skip_field(wire_type: u8) -> Result<()>` (wire types `0`, `1`, `2`, `5`; rejects invalid wire types `3`/`4`/`6`/`7`).
    - Explicit `MAX_NESTING_DEPTH` guard (e.g. `16`) to prevent stack overflow on crafted binary inputs.
- **Done when:** Wire reader compiles cleanly with zero `.unwrap()`/`.expect()`.

### `[x]` T4.2 — Implement SCIP message decoders and typed data model
- **Depends on:** `T4.1`
- **Files:** `src/code/scip/model.rs`, `src/code/scip/proto.rs`
- **Deliverables:**
  - `src/code/scip/model.rs`: `ScipIndex`, `ScipMetadata`, `ScipToolInfo`, `ScipDocument`, `PositionEncoding` (`Unspecified`, `Utf8`, `Utf16`, `Utf32`), `ScipOccurrence`, `ScipRange` (`start_line`, `start_col`, `end_line`, `end_col` normalized from 3- or 4-element SCIP ranges), `SymbolRoles` bitmask helpers (`is_definition`, `is_import`, `is_write_access`, `is_read_access`, `is_generated`), `ScipSymbolInfo`, `ScipSymbolKind`, `ScipRelationship`.
  - `decode_index(bytes: &[u8]) -> Result<ScipIndex>` decoding:
    - `Index` (`1=metadata`, `2=documents`, `3=external_symbols`)
    - `Metadata` (`1=version`, `2=tool_info`, `3=project_root`, `4=text_document_encoding`) & `ToolInfo` (`1=name`, `2=version`, `3=arguments`)
    - `Document` (`1=relative_path`, `2=occurrences`, `3=symbols`, `4=language`, `5=text`, `6=position_encoding`)
    - `Occurrence` (`1=range`, `2=symbol`, `3=symbol_roles`, `4=syntax_kind`, `5=enclosing_range`, `6=override_documentation`, `7..=10` typed single/multi-line ranges)
    - `SymbolInformation` (`1=symbol`, `2=documentation`, `3=relationships`, `4=kind`, `5=display_name`, `6=signature_documentation` [nested `Document.text`], `7=enclosing_symbol`)
    - `Relationship` (`1=symbol`, `2=is_reference`, `3=is_implementation`, `4=is_type_definition`, `5=is_definition`)
  - Unknown fields are skipped cleanly for forward compatibility.
- **Done when:** `decode_index` compiles cleanly with zero warnings.

### `[x]` T4.3 — Implement `.harness/scip.json` config and multi-index discovery
- **Depends on:** `T4.2`
- **Files:** `src/code/scip/config.rs`
- **Deliverables:**
  - `ScipConfig` (`enabled: bool` default `true`, `auto_index: bool` default `false`, `indexes: Vec<ScipIndexEntry>`, `indexers: Vec<ScipIndexerSpec>`), where `ScipIndexEntry` supports either a plain path string or `{ path, root_prefix }`.
  - `default_cache_dir(workdir: &Path) -> Result<PathBuf>` computing `~/.harness/cache/scip/<first-16-hex-of-sha256(canonical_workdir)>/` via `crate::crypto::sha256_bytes`.
  - `discover_index_files(workdir: &Path, explicit_override: Option<&Path>) -> Vec<DiscoveredScipIndex>` in strict priority order:
    1. `explicit_override` (`--scip-index` / `HARNESS_SCIP_INDEX`)
    2. Configured `indexes` in `.harness/scip.json`
    3. Cached `*.scip` files in `default_cache_dir(workdir)`
    4. Project-local `.harness/scip/*.scip` and `<workdir>/index.scip`
  - Returns empty `Vec` immediately if `enabled == false` or no files exist (stat-only, never reads file bytes).
- **Done when:** Discovery returns deterministic deduplicated results and returns empty cleanly when no indexes exist.

### `[x]` T4.4 — Implement `ScipWorkspace` multi-index loader & query engine
- **Depends on:** `T4.3`
- **Files:** `src/code/scip/query.rs`, `src/code/scip/mod.rs`, `src/code/mod.rs`
- **Deliverables:**
  - `ScipWorkspace::load(workdir: &Path, explicit_override: Option<&Path>) -> Result<Option<Self>>` merging all discovered `.scip` files into in-memory lookup indices:
    - Normalizes `relative_path` with optional `root_prefix`.
    - Computes per-document `is_stale` by comparing disk file `mtime` against owning `.scip` file `mtime`.
    - Scopes `"local "` symbols strictly to `(index_id, doc_id, symbol)` via an internal `SymbolKey::{Global(String), Local { index_id, doc_id, symbol }}` enum (making cross-file local-symbol collision unrepresentable).
    - Converts 1-based user `(line, col)` safely against `PositionEncoding::{Utf8, Utf16, Utf32}`.
  - Query methods:
    - `status() -> ScipStatusInfo` (index paths, tool info, doc/symbol counts, stale file list).
    - `outline(rel_path, limit) -> ScipLookup<FileOutline>` (`Found`, `NotIndexed`).
    - `search(query, limit) -> SearchResult`.
    - `definition(target) -> ScipLookup<DefResult>` (resolves `file:line[:col]` or symbol name/SCIP ID; includes signature, docs, enclosing symbol, staleness).
    - `references(target, role_filter, limit) -> ScipLookup<RefsResult>` (supports `RoleFilter::{All, Definition, Read, Write, Import}`; attaches UTF-8-safe source snippets and per-file `is_stale`).
    - `implementations(target, limit) -> ScipLookup<ImplsResult>` (bidirectional `is_implementation` / `is_type_definition` traversal).
- **Done when:** All `ScipWorkspace` methods compile cleanly with zero warnings and zero dead code.

### `[x]` T4.5 — Add in-memory Protobuf test encoder & Phase 4 tests & pass verification gate
- **Depends on:** `T4.4`
- **Files:** `src/code/tests.rs`
- **Tests to add:**
  - Test-only Protobuf encoder helper (`encode_index(...)`) avoiding binary fixtures in git.
  - Round-trip decode of multi-document index with metadata, roles, signatures, docs, relationships, and 3- and 4-element ranges.
  - Forward-compatibility test: injected unknown wire fields (types 0, 1, 2, 5) are skipped cleanly.
  - Negative/fuzz-like corruption tests: truncated varint, length past EOF, invalid wire type, invalid UTF-8 bytes, excessive recursion depth — all return `Err`, zero panics.
  - Local symbol isolation test: `local 0` in `a.rs` never appears in `refs`/`def` for `local 0` in `b.rs`.
  - UTF-16 & multi-byte UTF-8 column matching test (emoji / CJK characters on the same line as a symbol).
  - Multi-index polyglot merge with `root_prefix` and `NotIndexed` vs empty match test.
  - Staleness detection test: modifying one file after `.scip` mtime marks only that file stale.
- **Done when:** `./scripts/check.sh` passes all stages (`rules`, `fmt`, `clippy`, `test`, `deny`, `msrv`, `semver`).
