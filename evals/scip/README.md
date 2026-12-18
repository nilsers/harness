# SCIP Code Intelligence Eval

Measures the quality of the `harness code` SCIP tier against the Tree-sitter
fallback. Each case is a task the agent would do while navigating a repo.
The eval checks (a) the right symbol/location is returned and (b) the
provenance is `scip` (not `scip, stale` or `syntax-only`).

## Layout

- `evals/scip/cases.jsonl` — one JSON case per line.
- `evals/scip/run.py` — runner. Builds a fixture workspace, runs the CLI,
  scores each case, writes `evals/scip/report.json` and a table to stdout.
- Fixture workspace is generated in a temp dir (deterministic Rust sample).

## Case schema

| field        | meaning                                        |
|--------------|------------------------------------------------|
| `id`         | unique case name                               |
| `command`    | argv for the CLI, e.g. `["code","def","src/lib.rs:10"]` |
| `expect`     | matcher: `symbol_contains`, `line_span`, `kind`, `count_gte` |
| `provenance` | required provenance: `scip`, `any`, `syntax-only` |

## Running

```sh
python3 evals/scip/run.py --harness ./target/release/harness
```

Exit code 1 if any case fails. Suitable for CI as a nightly job; keep it out
of `scripts/check.sh` (needs a real index build).
