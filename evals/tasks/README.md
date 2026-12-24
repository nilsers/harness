# Task Tracking Eval (`evals/tasks`)

Evaluates durable Markdown-backed task tracking (`~/.harness/tasks/<session-id>.md`) across multi-step work, tight-window compaction, `--resume` continuity, failure adaptation, trivial-prompt restraint, and stall protection.

## Layout

- `evals/tasks/cases.jsonl` — eval case definitions and ground-truth predicates.
- `evals/tasks/fixture/` — isolated Rust fixture crate copied into a temp workspace per trial.
- `evals/tasks/run.py` — runner supporting:
  - **Tier A (`--mock-server`)**: deterministic replay via a local OpenAI-compatible mock server (zero API cost). Covers all six cases in `cases.jsonl`; the `failure_adaptation` script deliberately fails its first attempt (`cargo test` red) and must recover.
  - **Tier B (live A/B)**: compares `tasks` enabled vs `--no-tasks` over `N >= 3` runs per case (`--runs 3`), reporting ground-truth pass rates, spread (median + min/max), limiters, plan-reset count, repeated work, and false-`done` rate.

## Running

```sh
# Deterministic mock-server replay eval
python3 evals/tasks/run.py --harness ./target/release/harness --mock-server

# Live A/B eval (requires OPENAI_API_KEY / configured endpoint)
python3 evals/tasks/run.py --harness ./target/release/harness --runs 3
```
