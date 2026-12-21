# Plan: Save indexer failure output to a file with full content

Status: implemented

## Problem

`run_one` in `src/code/scip/indexer.rs` reads the indexer's combined stdout+stderr
into `_text` and drops it. On any failure the outcome keeps only a one-line message
("exited with status N"). The real diagnostics — what scip-typescript or
rust-analyzer actually complained about — are lost for both humans and the agent.

## Design

- On a failed run (non-zero exit, spawn error with captured output), write the full
  captured output to `<target>.error.log` next to the indexer's output file
  (`rust.scip.error.log` in the cache dir by default; beside the `--out` path when set).
  Full content; no truncation. UTF-8 lossy replacement handles invalid bytes.
- Tmp file handling stays: delete `.tmp.<pid>.scip` on every failure; delete a stale
  `<target>.error.log` on success so a fresh success cannot point at old diagnostics.
- Log-write failures are ignored: diagnostics must never mask the indexer error.
- New `IndexerRunOutcome::error_log: Option<PathBuf>` field, serialized as
  `errorLog` in the headless `--json` report.
- `format_index_run_report` prints `full output saved to <path>` after the failure
  message.

## Alternatives rejected

- Embedding full output in `message`: blows up the TUI transcript and the model
  context; the terminal summary should stay one line.
- Overwriting `<target>` with the error text: `<target>` is typed as a SCIP index;
  a `.error.log` sibling keeps the type space clean (make illegal states
  unrepresentable).

## Proof

`cargo test` — new test `failed_indexer_saves_full_error_output_file`: a mock
indexer exits 1 after printing to stdout and stderr; the outcome's `error_log`
file exists, contains both streams in full, and the success path removes a stale
log. Gate: `./scripts/check.sh`.
