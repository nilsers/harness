# Code Intelligence A/B Eval (`evals/code`)

Measures tool calls, LLM round-trips, prompt tokens, and ground-truth accuracy on multi-file navigation and refactoring tasks across two arms:

- **`code_intel`**: uses `execute_code` with `h.code.explore`, `h.code.impact`, `h.code.callers`, `h.code.callees`, and `h.code.show` (optionally pre-indexed with `rust-analyzer scip` via `--index-scip`).
- **`bash_baseline`**: uses `bash` (`rg`/`grep`/`cat`/`sed`) without `h.code`.

## Layout

- `evals/code/cases.jsonl` — four tasks (`trace_checkout_flow`, `blast_radius_analysis`, `safe_refactor_with_callers`, `dynamic_dispatch_audit`) with ground-truth predicates.
- `evals/code/fixture/` — isolated multi-module Rust crate (`pricing`, `inventory`, `audit`, `dispatch`, `checkout`, `tests/integration.rs`, plus an excluded `fixtures/sample_orders.rs` configured in `.harness/scip.json`).
- `evals/code/run.py` — runner supporting:
  - **Tier A (`--mock-server`)**: deterministic replay via a local OpenAI-compatible mock server (zero API cost). Drives the real `harness` binary, Python REPL, Unix-socket host IPC, and `CodeWorkspace` to verify `h.code` calls execute cleanly and pass ground truth in both arms.
  - **Tier B (live A/B)**: runs `N >= 3` trials (`--runs 3`) per case and reports ground-truth pass rates, median/min/max spread for tool calls, LLM calls, prompt tokens, wall time, code-intelligence invocation counts ("did the work even run?"), and active limiters.

## Running

```sh
# Deterministic mock-server replay eval (zero API cost)
python3 evals/code/run.py --harness ./target/release/harness --mock-server

# Live A/B eval (requires OPENAI_API_KEY / configured endpoint)
python3 evals/code/run.py --harness ./target/release/harness --runs 3 --index-scip
```
