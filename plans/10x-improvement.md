# How to 10x improve this harness

> Verified against `64442cc` (v3.7.0) on 2026-12-27. File/line references below were checked against that commit.

## Short answer

This harness is already unusually hardened: ~86k lines of Rust across `crates/**/*.rs`, ~696 tests, TLA+ specs (CI job `specs` in `.github/workflows/ci.yml`), layered compaction (offload → mask → summarize), doom-loop detection, and a projection cache. More guardrails will not make it 10x better. The 10x levers are **throughput (parallel tool calls), reliability under rate limits (provider retries), and cost (cache-aware accounting)**. All are measurable, all live in the agent loop, and none require new built-in tools.

## 1. Parallelize safe tool calls — biggest wall-clock win

**Evidence.** `run_tool_calls` (`crates/harness-agent/src/agent/turn.rs:616`) executes calls in a strict `while` loop, and `execute_tool_call` (`crates/harness-agent/src/agent/tools.rs:638`) takes `&mut Agent`, so nothing can run concurrently today. A round with three independent `rg`/`git status`/MCP-read calls pays the sum of their latencies instead of the max.

**Change.**

- Extract a bash/MCP executor that takes an owned context (`Arc<McpManager>`, workdir, budgets, extra PATH dirs, jobs dir, cancel token) instead of `&mut Agent`. Keep `execute_code` (stateful `PythonSession`), `tasks`, `skill`, and background bash jobs sequential.
- Classify each call before executing: bash read-only via the existing `classify_bash_plan_mode` (`crates/harness-agent/src/guardrails/plan_mode.rs:5`), MCP via per-tool `readOnlyHint` (see §4). Run consecutive safe calls with bounded concurrency (4–8), then push results **in original call order**, so tool-call pairing, `observe_tool_expectation`, and `LoopDetector` order stay deterministic.
- Run a sequential pre-pass before any execution starts: resolve the route, run `check_pre_tool_hooks`, apply the Plan Mode decision, and resolve approvals. Only calls that pass all four join a parallel batch.
- **Attribute UI events to a call.** `AgentEvent::ToolOutputChunk(String)` (`crates/harness-agent/src/agent/events.rs:33`), `Executing`, and `ToolResult` carry no call id, so concurrent bash output would interleave in the TUI. Add the tool-call id to these events (TUI renders per call), or buffer chunks per call and emit them when the call finishes. This is the one required TUI change.
- **Contain MCP timeouts.** On timeout, `execute_mcp_tool_call` calls `agent.mcp.kill_server_for` (`tools.rs:221`), which kills the whole server and fails sibling in-flight calls on it. Limit parallel batches to one in-flight call per MCP server, or defer the kill until the server's other calls finish.

**Proof.** Mock-provider test emitting three slow **read-only** bash calls (for example `rg` over a large generated fixture, or a read-only component). Do not use `sleep`: it is not in the Plan Mode allowlist (`plan_mode.rs:191-197`), so it classifies as unsafe and stays sequential. Assert wall time ≈ max(call), not sum(calls), over N ≥ 3 runs with spread. Add the same latency case to the `evals/tasks` mock-server tier (`evals/tasks/run.py --mock-server`).

## 2. Retry transient provider failures

**Evidence.** `provider_stream_with_cancel` (`crates/harness-providers/src/openai_compatible.rs:203`) returns `ProviderError::Request(format!("API error ({status}): {body}"))` immediately on any non-2xx response (`openai_compatible.rs:262-283`). `ProviderError` has only `Request(String)` and `InvalidEvent(String)` (`crates/harness-providers/src/lib.rs:751`), so status and `Retry-After` are discarded. `run_llm_round` (`turn.rs:339`) recovers only from context overflow (`turn.rs:451`), vision-unsupported errors, and 400s (by dropping the tail). A 429 or 502 aborts the whole turn.

**Change.** Add `ProviderError::Http { status, retry_after, body }`. Retry the initial POST only (before the first byte, so nothing partial was emitted), up to 4 attempts with exponential backoff, jitter, and `Retry-After` honored (capped). Keep cancellation responsive during backoff sleeps (`wait_until_cancelled`). Apply the same helper to the non-stream `chat_completion` (`openai_compatible.rs:604`) used for compaction and titles. Keep pure `is_retryable_status`/`next_delay` functions for unit tests; add a raw `TcpListener` integration test serving 429 then 200 (no new mock-server dependency).

> **Compatibility constraint.** The agent matches provider errors by text: `is_bad_request_error` (`crates/harness-agent/src/agent/mod.rs:468`) looks for `"API error (400"`, and `is_context_length_error` (`crates/harness-agent/src/agent/compaction.rs:177`) matches body markers. The `Http` variant's `Display` must render exactly `API error ({status}): {body}` (prefixed by the existing `provider request failed: `), or 400/overflow recovery silently breaks. Add a test pinning that string.

## 3. Cache tool definitions instead of refetching every round

**Evidence.** `refresh_tool_definitions` (`crates/harness-agent/src/agent/mod.rs:383`) runs once at turn start (`turn.rs:118`) and **twice per tool round** (`turn.rs:297` before `run_tool_calls`, `turn.rs:344` in `run_llm_round`), so 1 + 2N times per turn. With `eager_mcp`, each call goes through `McpManager::tool_definitions()` (`crates/harness-mcp/src/lib.rs:325`), which runs `refresh_stale_servers`, then locks and clones every live server's tool list (`crates/harness-mcp/src/client/lifecycle.rs:933`) and takes the index read lock once per tool.

**Change.** Cache the definitions on `Agent`. The cache key must cover every input of `all_tool_definitions` (`agent/mod.rs:368`):

- an MCP definitions epoch bumped in `rebuild_index` (covers `refresh_stale_servers`, login/logout, trust/untrust, reconnect);
- each server's up/down state: `alive.store(false)` in `lifecycle.rs` happens without `rebuild_index`, and `tool_definitions()` filters on `is_up()`, so an epoch-only key would keep advertising a dead server's tools (bump the epoch on every `alive` transition, or include an up-state bitmap);
- `tasks_enabled` (`/tasks off`), `consolidate_tools`, and `eager_mcp`.

`refresh_tool_definitions` returns the cached clone when the key is unchanged.

Caching definitions alone does **not** stop `estimate_tools_tokens` recomputation: it runs over `current_tool_definitions` in six other places (`agent/mod.rs:691, 772, 794, 845`; `compaction.rs:894, 923`). Store the token estimate next to the cached definitions and reuse it there if that churn matters.

## 4. Plumb MCP annotations through (enables §1, improves Plan Mode)

**Evidence.** Production MCP connections parse `tools/list` in `collect_listed_tools` (`crates/harness-mcp/src/client/protocol.rs:103`, called from five sites in `lifecycle.rs`), which keeps only name/description/inputSchema. `McpTool` (`crates/harness-mcp/src/types.rs:77`) has no annotation fields. `McpToolInfo.read_only` (`crates/harness-mcp/src/lib.rs:78`) is copied from the **server-level** config flag in `rebuild_index` (`lib.rs:238`), so Plan Mode (`turn.rs:684-757`) blocks every tool on a server unless the whole server is marked `read_only`.

The `rmcp`-backed `RmcpStdioClient` (`crates/harness-mcp/src/client/rmcp_client.rs:34`) also drops annotations, but its own doc comment says it is a spike exercised only against the `rmcp-spike-server` fixture. Update it for parity; it is not the production fix.

**Change.** Parse `annotations.readOnlyHint`, `destructiveHint`, and `idempotentHint` in `collect_listed_tools`. Add `read_only_hint`, `destructive_hint`, `idempotent_hint` to `McpTool` and `McpToolInfo`. Use `readOnlyHint` only to enable parallelism and to admit tools in Plan Mode; rmcp documents annotations as hints (`rmcp-3.17.0/src/model/tool.rs:44-54`), so never use them to skip approval for destructive actions. Server `requires_approval` stays the approval gate. Plan Mode then allows tools the server marks read-only on mixed servers.

## 5. Charge cached prompt tokens at cached prices

**Evidence.** `Usage::cached_tokens()` (`crates/harness-providers/src/lib.rs:432`, parsed from `prompt_tokens_details.cached_tokens`) exists, but `estimate_cost` (`crates/harness-agent/src/pricing.rs:161`, sole caller `turn.rs:537`) bills all `prompt_tokens` at the full input price. `session_cost` therefore overstates whenever the prefix cache hits, which is most rounds given the stable system prompt and tool schemas.

**Change.** Add an optional `cached_input` price per model in `pricing.rs`, filled only from provider pricing pages; `None` falls back to the input price (local models). Discounts differ per model family, so do not apply one multiplier: as recalled, OpenAI gpt-4o ≈ 0.5× input, gpt-4.1 ≈ 0.25×, gpt-5 ≈ 0.1×, and Claude cache reads ≈ 0.1×. Re-check each against the current pricing page before committing. Claude cache **writes** cost more than input (≈ 1.25×); OpenAI-compatible usage does not report writes separately, so leave them at input price and note the limitation. Pass the full `Usage` into `estimate_cost`, bill `prompt_tokens - cached_tokens` at input price and `cached_tokens` at `cached_input`. This is an accuracy fix, not a new feature.

## What not to do

- **No subagent tool.** It would capture some of §1's benefit at much higher complexity, and the AGENTS.md built-in-tool guardrail requires asking first.
- **No compaction tuning yet.** The 80% trigger (`derive_compact_tokens`, `crates/harness-agent/src/model_limits.rs:139`) plus offload/mask/summarize layers is sound; change it only with eval data.
- **No TUI work beyond per-call event attribution** (§1). The bottleneck is the agent loop, not rendering.

## Sequence

1. **Measurement first (parallel):** mock-server latency/cost eval with scripted multi-call rounds of read-only commands. `./scripts/check.sh` runs neither evals nor specs by default (specs run in the separate CI `specs` job). Keep evals as a nightly tier, not a gate.
2. **Small wins:** §2 retries, §3 definition cache, §5 pricing. Each ships independently.
3. **Big win:** §4 annotations, then §1 parallel safe batches, including call-id events and MCP-timeout containment, proven by the new latency eval.

Realistic claim: 2–4x wall-clock on read-heavy rounds and near-zero rate-limit aborts, not a uniform 10x on hard tasks. Confirm with the latency eval (run count, spread, limiter) before quoting a number.
