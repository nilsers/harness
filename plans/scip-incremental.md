# Plan: Incremental SCIP Re-index for `harness`

Parent plan: [`plans/scip.md`](scip.md)  
Status: phases 1–3 done (Phase 1: f4c0546; Phase 2–3: see CHANGELOG)  
Created: 2026-12-19

## Problem

Today every `harness code index` / `/code index` run invokes the full indexer
for every detected language and swaps in a fresh `.scip` file. After a few
edited files in a large repo, all semantic queries (`def`, `refs`, `impls`,
`search` through the SCIP tier) are either stale (`[scip, stale]`) or require
a minutes-long full re-index. Auto-index only fires when the cache is missing
or wholly stale, and only at TUI startup — so the `[scip, stale]` window
re-opens after every editing session.

## Goals

1. **Shrink the staleness window:** after small edits, re-run only what
   changed and spend as little time as possible.
2. **Degrade gracefully:** when a cheap incremental strategy is not possible
   for a language, fall back to the full run — never produce a worse index
   than today.
3. **Zero new dependencies, zero protocol drift:** reuse the existing
   indexer runner, cache dir, sidecar cache, and query engine.

## Non-goals

- Partial index merging (see "Rejected alternatives").
- Watching files continuously in the background (a watcher is a daemon
  concern; the TUI already has a natural idle hook — see Phase 3).
- New built-in LLM tools (two-tool design holds: `harness code index --incremental`
  over `bash`, `h.code.index(incremental=True)` over `execute_code`).

## Design

### 1. Change detection: content hash + mtime manifest

New module `src/code/scip/manifest.rs`:

```text
~/.harness/cache/scip/<workdir-hash>/manifest.json
{
  "version": 1,
  "indexers": {
    "rust": {
      "sources": { "<rel-path>": { "mtime": <secs>, "mtime_nanos": <u32>, "hash": "<sha256>" } },
      "skip_dirs": ["target", ".git"],
      "index": "rust.scip"
    }
  }
}
```

- Walk the workspace once per indexer run (same marker-aware walk rules the
  sidecar cache already uses), hashing only files whose mtime changed since
  the last manifest write; fresh files are hashed once.
- Hashes use the existing `crate::crypto::sha256_bytes` (no new deps).
- Manifest lives next to the `.scip` files in the cache dir, never in the
  git tree. Written atomically (tmp + rename), same pattern as `write_sidecar`.
- mtime alone is not trusted for correctness: mtime + size mismatch or a
  recorded new-mtime triggers a rehash. Deleted files are dropped from the
  manifest on the next walk.

### 2. Per-language incremental strategy (enum, not strings)

```rust
pub enum IncrementalStrategy {
    /// No incremental path exists; always full run. (default)
    FullOnly,
    /// Files added/changed since the manifest; union with the previous file
    /// set minus removed files. Indexers receive no file list, so the run is
    /// a normal full invocation guarded by the manifest gate below.
    ReindexOnSourceChange,
}
```

Honest position on true file-filtered indexing: mainstream SCIP indexers
(`rust-analyzer scip`, `scip-typescript`, `scip-go`, …) do not accept a file
list. The first increment therefore is **"skip the run entirely when nothing
changed, and gate re-indexing on changed-source detection"** — which already
eliminates the common no-op re-index and answers "is my index fresh?". True
per-file re-indexing is a Phase 4 stretch goal for indexers that gain
`--files` support (tracked in `DetectedIndexer`).

### 3. CLI / API surface

- `harness code index [--incremental]` — with the flag, skip indexers whose
  sources are unchanged per the manifest (report says `skipped (fresh)`);
  without the flag, always run (escape hatch preserves today's behavior).
- `IndexRunOptions` gains `incremental: bool`; `IndexerRunOutcome` gains a
  `status` enum (`Indexed { duration }`, `SkippedFresh`, `Failed`) so the
  formatter and `h.code` can report skips without parsing strings.
- `h.code.index(incremental=True)` mirrors the flag.
- Plan Mode: unchanged — `harness code index` stays blocked (it writes the
  cache dir), `--incremental` does not relax this.

### 4. TUI integration

- `/code index` keeps full behavior; `/code index incremental` (or
  `/code index --incremental`) maps to the new flag.
- Auto-index gate upgrades from "missing or stale" to a manifest freshness
  check: start auto-index only when changed sources exist and, when
  `auto_interval_secs` is configured, at most once per interval while the
  TUI is idle. No file watcher.
- Freshness in `harness code status` / prompt hint: the stale-document count
  (already computed from mtimes) is cross-checked against the manifest so the
  `[scip, stale]` hint can say "N changed files; run `harness code index
  --incremental`".

### 5. Config

`.harness/scip.json` additions (all optional, defaults preserve today's behavior):

```json
{
  "auto_index": true,
  "incremental": true,
  "auto_interval_secs": 300,
  "skip_dirs": ["target", ".git"]
}
```

## Phases

| Phase | Scope | Commit |
|---|---|---|
| 1 | Manifest: workspace walk, mtime+hash tracking, atomic persistence, `code status` manifest line | `feat(code): add SCIP source manifest for change tracking` |
| 2 | `--incremental` flag through `IndexRunOptions`, per-indexer fresh-skip, outcome status enum, formatter + `h.code` | `feat(code): add incremental SCIP index runs that skip unchanged sources` |
| 3 | TUI: `/code index` flag passthrough, auto-index gating on manifest freshness + interval | `feat(tui): gate SCIP auto-index on source manifest freshness` |
| 4 (stretch) | Per-file filtered indexing for indexers that accept a file list; keep `FullOnly` elsewhere | `feat(code): add file-filtered SCIP indexing where supported` |

Each phase ends with `./scripts/check.sh` and a Conventional Commit, per the
scip-tasks guardrails (no dead code, unwrap budget, no UI imports under
`src/code/`, zero new crates).

## Testing

- Manifest: fake workspace walk with mtime changes, rehash on touch, deleted
  files, hash collisions between mtime-equal edits (content hash catches
  same-second rewrites), corruption fallback to full-index behavior.
- Indexer runner: mock indexer script (same pattern as the herdr tests —
  temp-dir script, log-line assertions, polling waits, no fixed sleeps);
  assert skip-vs-run decisions across two runs with an edit between them.
- Query engine: after an incremental run, `def`/`refs` resolve symbols from
  edited files; after a skipped run, provenance stays `[scip]`.
- UTF-8 and split-chunk tests only if `llm/`-adjacent code changes (none
  expected in this plan).

## Rejected alternatives

- **Partial merge of old+new `.scip` documents:** SCIP indexes are
  cross-file consistent (symbol strings, relationship indices); merging
  per-file documents risks dangling symbol relationships and silently wrong
  `refs` results. Full-run swap stays the correctness floor.
- **File-system watcher daemon:** adds a background process, event-loop
  plumbing, and platform-specific watch APIs for a problem the idle-hook
  gate solves; revisit only if latency requirements demand it.
- **Content-hash-only manifests (no mtime):** hashing every file on every
  check negates the point on large repos; mtime fast-path with hash
  confirmation gives O(changed) checks.
