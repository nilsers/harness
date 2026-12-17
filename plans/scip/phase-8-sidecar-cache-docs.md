# Phase 8 Tasks: Sidecar Binary Cache for Large SCIP Indexes & Documentation

- **Parent plan:** [`../scip.md`](../scip.md)
- **Task index:** [`../scip-tasks.md`](../scip-tasks.md)
- **Previous phase:** [`phase-7-python-tui-auto-index.md`](phase-7-python-tui-auto-index.md)
- **Next phase:** none (final phase)
- **Commit:** `perf(code): add SCIP sidecar binary cache and code intelligence docs`

## Guardrails

- **Zero new external crates**; pure safe Rust (`#![forbid(unsafe_code)]`).
- Zero `#[allow(dead_code)]` and zero `.unwrap()` / `.expect()` (including tests).
- Cache corruption, version mismatch, or stale metadata must silently discard and rebuild from `.scip` without ever failing a user query.
- Follow SemVer & Keep a Changelog conventions in `CHANGELOG.md` under `## [Unreleased]`.

---

## Atomic Tasks

### `[ ]` T8.1 — Implement pure-Rust versioned binary sidecar cache (`src/code/scip/cache.rs`)
- **Depends on:** `T7.4`
- **Files:** `src/code/scip/cache.rs`, `src/code/scip/mod.rs`
- **Deliverables:**
  - Constant threshold `SIDECAR_CACHE_MIN_BYTES = 2 * 1024 * 1024` (2 MiB).
  - Binary format with fixed header: magic (`b"HSCIP01\0"`), format version (`u32`), source file byte length (`u64`), source `mtime` seconds (`u64`) + nanos (`u32`), and payload SHA-256 checksum (`crate::crypto::sha256_bytes`) for corruption detection.
  - Compact string interning table + serialized inverted lookup tables (`symbol -> occurrences/info/relationships`, `doc -> outline`, `lowercase_name -> symbol_ids`).
  - Atomic temp-file write + rename into `~/.harness/cache/scip/<workdir-hash>/<source-hash>.hcache`.
  - Pure safe Rust, zero external crates, zero `.unwrap()`/`.expect()`.
- **Done when:** Cache encode/decode round-trips cleanly in unit tests.

### `[ ]` T8.2 — Wire sidecar cache into `ScipWorkspace::load` & add parity/corruption tests
- **Depends on:** `T8.1`
- **Files:** `src/code/scip/query.rs`, `src/code/tests.rs`
- **Deliverables:**
  - In `ScipWorkspace::load`: when a `.scip` file exceeds the threshold (configurable helper for tests), try loading its sidecar cache; on miss, version mismatch, `(len, mtime)` mismatch, or checksum/truncation corruption, decode from `.scip` and rewrite cache atomically without failing the query.
- **Tests to add:**
  - Cache hit avoids re-decoding source `.scip` and returns identical results across `search`, `outline`, `def`, `refs`, `impls`.
  - Touching/modifying the source `.scip` invalidates the cache automatically.
  - Truncated or bit-flipped `.hcache` file silently recovers and rebuilds cleanly.
- **Done when:** All cache tests pass with zero warnings.

### `[ ]` T8.3 — Update documentation & changelog & run final full verification gate
- **Depends on:** `T8.2`
- **Files:** `README.md`, `CHANGELOG.md`, `plans/scip.md`, `plans/scip-tasks.md`
- **Deliverables:**
  - `README.md`: document `harness code` subcommands, bundled zero-install Tree-sitter languages, optional SCIP upgrade (`.harness/scip.json` example, `harness code index`, `/code` TUI command), and env vars (`HARNESS_SCIP_INDEX`, `HARNESS_NO_CODE_INTEL`, `HARNESS_SCIP_AUTO`).
  - `CHANGELOG.md`: add concise entries under `## [Unreleased]` with commit references.
  - Mark plan and task index statuses accordingly once implemented.
- **Done when:** `./scripts/check.sh` passes all 7 stages (`rules`, `fmt`, `clippy`, `test`, `deny`, `msrv`, `semver`).
