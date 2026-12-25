# SCIP Code Intelligence Eval

Measures the `harness-code-server` SCIP tier against the Tree-sitter
fallback. Each case is a task the agent would do while navigating a repo.
The eval checks (a) the right symbol/location is returned and (b) the
provenance is as expected (`scip`, `scip, stale`, or `syntax-only`).

The `harness code` CLI was removed in Phase 5. The runner indexes the
fixture with rust-analyzer's `scip` subcommand, then speaks MCP
(JSON-RPC over stdio) to `harness-code-server` — the same server the
agent uses — and scores the JSON payloads.

## Layout

- `evals/scip/cases.jsonl` — one JSON case per line.
- `evals/scip/run.py` — runner. Builds a fixture workspace in a temp dir,
  indexes it, drives the MCP server, scores each case, writes
  `evals/scip/report.json` and a table to stdout.
- Fixture workspace is copied from `fixture/` (deterministic multi-module Rust
  sample covering call chains, ambiguous symbol names across modules, an
  oversized container module, `&dyn Animal` dynamic dispatch, tests, and a
  `fixtures/` directory excluded by `.harness/scip.json`).

## Case schema

| field          | meaning                                        |
|----------------|------------------------------------------------|
| `id`           | unique case name                               |
| `tool`         | MCP tool name: `outline`, `show`, `search`, `def`, `refs`, `impls`, `callers`, `callees`, `impact`, `explore`, `check` |
| `arguments`    | JSON arguments for the tool                    |
| `expect`       | matcher: `symbol_contains`, `name_equals`, `kind_equals`, `line_span`, `line_contains`, `count_gte`, `list_len_eq`, `first_field_equals`, `field_equals`, `error_contains`, `no_stale`, `all_of` |
| `expect_error` | optional bool; when `true`, requires MCP `isError: true` (e.g. path traversal) |
| `provenance`   | required provenance: `scip`, `scip, stale`, `syntax-only`, `none` (no provenance field), `any` |
| `touch_file`   | append a comment to this file before the call (staleness) |

Note: `refs` for a bare trait-method name such as `speak` falls back to
Tree-sitter (`syntax-only`) because three distinct SCIP symbols share the
name and none resolves unambiguously. That is the current intended
behaviour; the case pins it.

## Running

```sh
cargo build --release --bin harness-code-server
python3 evals/scip/run.py --harness ./target/release/harness
```

Exit code 1 if any case fails; exit 0 with `SKIP` when no suitable
rust-analyzer or code-server binary is available. Suitable for CI as a
nightly job; keep it out of `scripts/check.sh` (needs a real index build).
