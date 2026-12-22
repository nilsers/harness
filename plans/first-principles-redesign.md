# Plan: First-Principles Redesign (Context Efficiency & Simplicity)

Status: draft (revised after review)
Guiding principles:
1. **Context usage efficiency:** Every token in the prompt prefix, tool definitions, and conversation history must justify its cost, and append-only turns must preserve provider prompt caches.
2. **Simplicity:** Delete accidental complexity, dual state, and repair passes by making invalid states unrepresentable and keeping one source of truth.

---

## 1. Current Baseline & Where Complexity Accumulates

`harness` spans 66,936 lines of Rust across `crates/harness-core` and `crates/harness-tui`, plus 1,113 lines in `harness_api.py`. Several mechanisms exist to patch over early representation choices rather than solving root causes:

- **Bloated, mutable prompt & schema surface:** Every turn sends 4 built-in tool schemas ([tool/mod.rs](../crates/harness-core/src/tool/mod.rs)) plus all connected MCP tool JSON schemas ([mcp/mod.rs](../crates/harness-core/src/mcp/mod.rs)), leading to `warned_tool_schema_budget` in [turn.rs](../crates/harness-core/src/agent/turn.rs). System prompt construction ([config/prompt.rs](../crates/harness-core/src/config/prompt.rs), [agent/mod.rs](../crates/harness-core/src/agent/mod.rs)) eagerly appends `AGENTS.md`, components, `# Code Navigation` CLI docs, skills metadata, `# Task Tracking`, `## MCP Resources`, and `## MCP Prompts`, and mutates `messages[0]` on rebuild.
- **Duplicate capability surfaces:** Code intelligence is exposed through Rust APIs ([code/mod.rs](../crates/harness-core/src/code/mod.rs)), `harness code` CLI subcommands, TUI `/code` commands, and [harness_api.py](../crates/harness-core/src/tool/harness_api.py) shelling back out to `HARNESS_EXE` ([python.rs](../crates/harness-core/src/tool/python.rs)).
- **Buffer-then-compact history & overwritten token anchors:** Full tool outputs enter `agent.messages` first and are only stripped later by `aged_tool_offload_pass`, LLM summarization, `shrink_messages_for_summary`, `fallback_trim_messages`, and `compaction_cooldown_until` ([compaction.rs](../crates/harness-core/src/agent/compaction.rs), [turn.rs](../crates/harness-core/src/agent/turn.rs)). `ProgressTracker` injects synthetic `Message::user(REMINDER_TEXT)` turns mid-loop. Although [turn.rs](../crates/harness-core/src/agent/turn.rs) already consumes `response.usage` (with an estimation fallback when `usage` is `None`) and [client.rs](../crates/harness-core/src/llm/client.rs) sets `stream_options.include_usage: true`, `recompute_context_tokens`, `recount_context_tokens` ([pairing.rs](../crates/harness-core/src/agent/pairing.rs)), and [compaction.rs](../crates/harness-core/src/agent/compaction.rs) overwrite that anchor with `2.5` / `5.5` char-ratio heuristics.
- **Shared-lock concurrency & blunt cancellation:** The TUI threads `Arc<Mutex<Agent<C>>>` across **13 TUI files** (8 in `tui/events/`, 4 in `tui/commands/`, plus `tui/tests.rs`), works around lock contention with `SharedExecutionMode` ([mode.rs](../crates/harness-core/src/agent/mode.rs)) and `snapshot: Arc<RwLock<Arc<Vec<Message>>>>` ([agent/mod.rs](../crates/harness-core/src/agent/mod.rs)), and cancels via `JoinHandle::abort()` ([cancel.rs](../crates/harness-tui/src/tui/events/cancel.rs)). Aborting mid-`.await` forces `PythonWorker::drop` to run `kill -KILL` and requires `repair_dangling_tool_calls()` ([pairing.rs](../crates/harness-core/src/agent/pairing.rs)) across 6 files to patch broken OpenAI JSON.
- **Parallel persistence & wire-shaped core state:** [Session](../crates/harness-core/src/session.rs) stores both OpenAI wire `messages` and UI `transcript`. Tasks live in `~/.harness/tasks/<session-id>.md` with `FileStamp` checks, and undo history runs external `git` repos in `~/.harness/snapshots/` ([snapshots.rs](../crates/harness-core/src/snapshots.rs)). Wire quirks (`reframe_deep_tool_json`, `strip_images`) sit in core agent loops.
- **Incomplete core/UI split:** `harness-core` still carries `theme.rs`, `osc.rs`, `icons.rs`, `herdr/`, and `upgrade.rs`, while `harness-tui` enforces a `UI_TUI_BUDGET=31` coupling ratchet ([scripts/check-rules.sh](../scripts/check-rules.sh)).

---

## 2. Target Architecture

### 2.1 Composable Execution Plane with Gated Consolidation

Split the tool consolidation into two risk-bounded steps rather than assuming all built-in tools should become Python functions immediately:

- **Host RPC bridge (unconditional win):** Expose `h.code.*` and lazy `h.mcp.search(...)` / `h.mcp.call(...)` over a small, versioned local IPC pipe between Python and the Rust host, replacing `HARNESS_EXE` subprocess spawns and removing per-MCP-tool JSON schemas from the default prompt. Keep intermediate test runs (`h.run_tests`), search hits, and file slices in Python memory; emit only distilled summaries into LLM context.
- **Built-in schema consolidation (eval-gated):** Keep `bash` and `execute_code`. Only fold `skill` and `tasks` schemas into `h.skills.*` / `h.tasks.*` if A/B evals on both frontier and local (`--mlx`) models show no call-reliability regression; weaker models rely on JSON-schema grounding, so keep typed schemas if they regress.
- **Keep `harness_api.py` bounded:** Move heavy filtering/code-intel formatting into the Rust host RPC side so Python stays a thin, testable façade rather than growing past its current 1,113 lines.

### 2.2 Immutable Prompt Prefix & Lazy Discovery

Split context assembly into a prefix-cache-friendly pipeline:

- **Immutable prefix:** Keep core behavioral rules, environment metadata (`OS`, `ARCH`, `workdir`), and active tool schemas static across the session; never mutate `messages[0]` mid-session so provider prompt caches stay hot.
- **Pull-based context:** Replace eager `## MCP Resources`, `## MCP Prompts`, full `## Available skills`, and `.harness/components.json` prompt dumps with compact discovery calls (`h.mcp.search`, `h.skills.find`, `h.components`).
- **Deduplicate instructions:** State each tool's contract once (in the tool schema or the system prompt, never both).

### 2.3 Offload-at-Return, Cache-Preserving Batch Masking & Usage-Anchored Accounting

Shrink conversation growth **without** breaking append-only prompt caching on every turn:

- **Offload at return time (cache-safe):** Any tool output above an inline cap (e.g., 2–4 KiB) spills to disk or stays in a Python variable *before* entering history; the appended tool message records only a compact summary and handle (`exit_code`, line count, spill path / variable name). Because history stays append-only, prefix caches stay valid across rounds.
- **Batch masking only at compaction boundaries:** Do **not** rewrite `messages[0..n]` on every turn, because retroactive edits invalidate provider prefix caches. Perform zero-LLM-cost observation masking (replacing aged tool payloads with one-line tombstones) only when hitting a compaction threshold (or continuously only when prompt caching is disabled/unsupported, e.g., uncached local endpoints). Fall back to LLM summarization only when masked history still exceeds budget.
- **No synthetic user turns:** Render progress nudges and active task state in a trailing ephemeral context slot at request time rather than pushing `Message::user(REMINDER_TEXT)` into history.
- **Usage-anchored token tracking with explicit fallback:** Preserve the `usage.prompt_tokens + completion_tokens` anchor from [turn.rs](../crates/harness-core/src/agent/turn.rs) across session restore, tool-pairing, and compaction instead of overwriting it via `recompute_context_tokens` / `recount_context_tokens`. When a provider omits `usage` (e.g., non-streaming or local servers without `include_usage` support), stay in estimate-only delta mode until `usage` is observed.

### 2.4 Typed Domain Log & Cached Provider Projections

Land the canonical data model *before* rewriting concurrency:

- Store **one append-only typed event log** per session (`UserTurn`, `AssistantTurn`, `ToolInvocation { call, outcome: Succeeded | Failed | Cancelled | Declined }`, `Compaction`, `TaskState`).
- **Cached projection per adapter:** Maintain a cached projected `Vec<Message>` per provider adapter (`OpenAI ChatCompletions`, `Responses`, `Anthropic`, `MLX`), updated incrementally on log append and rebuilt only on compaction/model switch—avoiding $O(n)$ re-projection per turn without creating an independent second source of truth.
- Confine wire workarounds (`reframe_deep_tool_json`, `strip_images`, tool-ID formatting) to provider adapters.
- **Legacy session compatibility:** Keep a read-only loader/upgrader for existing [Session](../crates/harness-core/src/session.rs) JSON files (`messages` + `transcript`) so `--continue` and `--resume` work on historical sessions.
- Replace separate `FileStamp`-locked task files and shadow `SnapshotStore` git repos with unified log events and lightweight workspace-diff/worktree checkpoints.

### 2.5 Single-Owner Actor & Cooperative Cancellation

Once the domain log owns session state, convert execution to an actor:

- Run the core runtime as a single-owner actor consuming a `Command` channel (`Submit`, `Cancel`, `Approve`, `SetMode`, `SwitchModel`) and emitting `Event` messages + immutable view snapshots.
- Cancel turns with a `CancellationToken` + `tokio::select!`. Child processes and Python workers terminate deterministically at explicit cancellation arms without `Drop` shell-outs.
- Migrate all 13 TUI files off `&Arc<Mutex<Agent<C>>>` onto command/event handles, and delete `SharedExecutionMode`, `snapshot: Arc<RwLock<...>>`, and `repair_dangling_tool_calls()`.

### 2.6 Strict Crate Boundaries

Finish the separation begun in `v1.22.0`:

- `harness-code`: Tree-sitter + SCIP engine (library + optional CLI).
- `harness-runtime`: pure actor engine, event log, provider adapters, IPC tool broker, MCP client (zero terminal, OSC, theme, icon, or CLI dependencies).
- `harness-cli`: CLI argument parsing, headless `--goal` runner, self-upgrade.
- `harness-tui`: unidirectional state reducer rendering runtime snapshots (`ui` takes immutable view props, dropping `UI_TUI_BUDGET` to 0).

---

## 3. What Stays Unchanged

- **Tree-sitter + optional SCIP code intelligence** ([code/mod.rs](../crates/harness-core/src/code/mod.rs)): fast structural defaults with compiler-accurate escalation.
- **Stateful Python REPL** ([python.rs](../crates/harness-core/src/tool/python.rs)): primary driver of context efficiency for multi-step analysis.
- **Spill-to-disk logs** ([tool/mod.rs](../crates/harness-core/src/tool/mod.rs)): preserves full diagnostics outside the context window.
- **Automated rule checks & eval gates** ([scripts/check.sh](../scripts/check.sh), [scripts/check-rules.sh](../scripts/check-rules.sh)).

---

## 4. Baseline Metrics & Target Predicates (Stage 0)

Before changing runtime behavior, record baseline telemetry over [evals/tasks](../evals/tasks) and [evals/scip](../evals/scip) (plus representative multi-turn TUI/headless traces with debug logging enabled; explain run count `N >= 3`, spread, and limiter per `AGENTS.md`):

- **Prefix + schema tokens per turn:** baseline bytes/tokens of `system_prompt` + `tools[]` → target `<= 50%` of baseline when MCP servers are attached.
- **Prompt-cache hit ratio:** baseline `cached_tokens / prompt_tokens` across multi-round turns → target no regression (stays append-only until compaction).
- **Median `usage.prompt_tokens` & compactions per session:** record baseline across eval suite → target `>= 30%` reduction in median prompt tokens and fewer compactions per session.
- **Task & tool-call pass rate:** baseline pass rate on frontier + local (`--mlx`) evals → target zero regression.

---

## 5. Incremental Migration Sequence & Kill Criteria

Each stage lands green behind `./scripts/check.sh` and eval gates:

| Stage | Scope | Verification & Kill Criterion |
| --- | --- | --- |
| **0. Baseline telemetry** | Measure prefix/schema tokens, `prompt_tokens`, `cached_tokens`, compaction count, and eval pass rates. | Baseline recorded with `N >= 3`, spread, and limiter. **Stop** if telemetry cannot isolate prefix vs. history cost. |
| **1. Usage anchor + offload-at-return + boundary masking** | Preserve API `Usage` anchor across restore/repair/compaction (keep `usage: None` fallback); spill/summarize oversized tool outputs at return time; mask aged outputs only at compaction boundaries; stop injecting synthetic `Message::user` nudges. | Eval prompt tokens & compactions drop without breaking `cached_tokens`. **Kill/rollback** if cache hit rate drops or spill truncation loses diagnostics needed to pass evals. |
| **2. Host IPC bridge + lazy MCP discovery** | Expose `h.code.*` and lazy `h.mcp.search`/`call` over local IPC; drop `HARNESS_EXE` spawns and default MCP tool schemas; keep `tasks`/`skill` schemas behind an eval flag. | Prefix+schema tokens drop; `evals/scip` and MCP integration tests pass. **Kill/rollback** if IPC latency/flakiness exceeds subprocess baseline or `--mlx` MCP task completion regresses. |
| **3. Immutable prefix + eval-gated `tasks`/`skill` consolidation** | Freeze `messages[0]`, trim redundant `BASE_PROMPT_BODY`, move skills/resources/prompts/components to pull-based lookup; test consolidating `tasks`/`skill` into Python. | Frontier and `--mlx` evals pass without regression. **Kill/rollback** schema removal for `tasks`/`skill` if weaker models show lower tool-call accuracy; keep typed schemas in that case. |
| **4. Typed domain log + cached projection + legacy reader** | Replace `Session.messages` + `Session.transcript` with typed event log + per-adapter cached wire projection + read-only legacy `Session` loader; retire `SnapshotStore` external git repos. | `--continue`/`--resume` on old sessions passes; wire equivalence tests green. **Kill/rollback** if legacy session replay diverges on tool pairing or undo semantics. |
| **5. Actor loop + `CancellationToken` (13-file TUI migration)** | Replace `Arc<Mutex<Agent>>`, `SharedExecutionMode`, `RwLock` snapshot, and `JoinHandle::abort()` with command/event actor + `CancellationToken`; delete `repair_dangling_tool_calls()`. | Cancellation, approval, and picker tests pass across all 13 TUI files without zombie Python/bash processes. **Kill/rollback** if UI responsiveness or approval modal round-trips regress. |
| **6. Crate cleanup** | Split `harness-code` and `harness-runtime`; move `theme`, `osc`, `icons`, `herdr`, and `upgrade` out of core; drop `UI_TUI_BUDGET` to `0`. | `./scripts/check.sh` (including `check-rules.sh`, `cargo-deny`, `semver-checks`) passes. **Stop** if public `harness-core` SemVer surface breaks unintentionally before major bump. |
