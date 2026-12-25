# Code Intelligence Agent Eval (`evals/code`)

Measures whether agents **adopt** and **benefit from** harness code intelligence on multi-file navigation and refactoring tasks across four arms:

- **`unprompted`**: sends the raw user task with zero code-intelligence hints; tests spontaneous `h.code` adoption from harness's default system prompt and `execute_code` tool description alone.
- **`mcp_code_server`**: sends the raw user task with `harness-code-server` registered in the trial's isolated `$HOME/.harness/mcp.json` (`--eager-mcp` by default, or lazy `tool_search` with `--lazy-mcp`); tests MCP tool adoption (`mcp_code_intelligence_*`).
- **`code_intel`**: explicitly nudges `execute_code` with `h.code.*` (prompted upper bound).
- **`bash_baseline`**: `bash`-only (`rg`/`grep`/`cat`/`sed`) baseline.

## Layout

- `evals/code/cases.jsonl` — four tasks (`trace_checkout_flow`, `blast_radius_analysis`, `safe_refactor_with_callers`, `dynamic_dispatch_audit`) with ground-truth predicates.
- `evals/code/fixture/` — isolated multi-module Rust crate (`pricing`, `inventory`, `audit`, `dispatch`, `checkout`, `tests/integration.rs`, plus an excluded `fixtures/sample_orders.rs` configured in `.harness/scip.json`).
- `evals/code/run.py` — runner supporting:
  - **Tier A (`--mock-server`)**: deterministic replay via a local OpenAI-compatible mock server (zero API cost). Drives the real `harness` binary, Python REPL, Unix-socket host IPC, `harness-code-server` MCP server, and `CodeWorkspace`.
  - **Tier B (live)**: runs `N >= 3` trials (`--runs 3`) per case against a real model (`--model`, `--base-url`, `--mlx`, or `OPENAI_*` env vars) and reports ground-truth pass rates, `h.code` / MCP adoption rates ("did the work even run?"), median/min/max spread for tool calls, LLM calls, prompt tokens, wall time, deltas vs. `bash_baseline`, and active limiters.

## Running

```sh
# Deterministic mock-server replay across all 4 arms (zero API cost)
python3 evals/code/run.py --harness ./target/release/harness --mock-server --index-scip

# Live eval against local oMLX server
python3 evals/code/run.py --harness ./target/release/harness --mlx \
  --model Muse-Glimmer-1.5-30B-MLX-4bit --runs 3 --index-scip

# Live eval against any OpenAI-compatible endpoint
OPENAI_BASE_URL=... OPENAI_API_KEY=... OPENAI_MODEL=... \
  python3 evals/code/run.py --harness ./target/release/harness --runs 3 --index-scip
```
