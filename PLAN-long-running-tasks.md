# Plan: Long-Running Tasks, Auto-Compaction, Unlimited Turns

## Current state

- `max_turns` (default `100`, `src/config.rs:120`) caps the tool loop in `src/agent/turn.rs:272`; `max_goal_iterations` (default `30`, `src/config.rs:145`) caps `run_goal` in `src/agent/mod.rs:479`.
- `max_tokens` (`src/config.rs:159`, `src/agent/mod.rs:175`) is already `Option<u64>` (`None` by default).
- Compaction already exists: proactive, reactive (400-error retry), and fallback trim (`src/agent/compaction.rs`).
- `bash` and `execute_code` timeouts are clamped to `MAX_TIMEOUT_SECS`; timed-out children are killed by process group, and single outputs exceeding `max_output_bytes` already spill to `$TMPDIR/harness-logs` (`src/tool/mod.rs:30`, `src/tool/subprocess.rs`, `src/tool/python.rs`).

---

## 1. Long-running tasks (background jobs)

Keep the two-tool rule — extend `bash`, do not add a third LLM tool.

- **Schema extension (`src/tool/mod.rs`)**:
  - Add `background: bool` (`#[serde(default)]`) and optional `job_timeout_secs: Option<u64>` (with a high ceiling, distinct from `MAX_TIMEOUT_SECS`) to `BashArgs` and `bash_tool_definition()`.
- **Job registry & cross-process state (`src/tool/jobs.rs`)**:
  - Model state with enums: `JobId(u64)` and `JobState { Running { pid: u32 }, Done { exit_code: Option<i32> }, TimedOut, Killed }` (matching `ToolOutput.exit_code` in `src/tool/mod.rs:95` so signal-terminated exits need no extra variant).
  - Spawn detached tasks via `tokio::spawn` with their own process group (`process_group(0)`), writing combined/streamed output to `$TMPDIR/harness-logs/jobs/<session-or-pid>/job-<id>.log` (reusing `spill_log_dir()` and `MAX_SPILL_BYTES` so target git repositories stay clean).
  - Persist atomic JSON job metadata alongside each log file and export `HARNESS_JOBS_DIR` to child `bash` processes (`src/tool/subprocess.rs:275`) so `harness jobs` CLI subcommands in separate OS child processes can inspect live state.
  - Return immediately from `bash`: `job=<id> pid=<pid> started, output -> <path>`.
- **Inspection & control (`SubCommand::Jobs` in `src/config.rs` / `src/main.rs`, `/jobs` in TUI)**:
  - `harness jobs list` — list jobs and states from `HARNESS_JOBS_DIR` (verifying `Running` PIDs with `kill -0`).
  - `harness jobs log <id> [--tail N]` — read output using `truncate_output` / `sanitize_terminal_output`.
  - `harness jobs wait <id> [--timeout N]` — block up to `MAX_TIMEOUT_SECS` until job exit so the agent can wait in a single tool call without burning turns.
  - `harness jobs kill <id>` and TUI `/jobs [list|kill <id>]` — terminate the job's process group (`-pgid`).
- **`LoopDetector` compatibility (`src/agent/loop_detector.rs`)**:
  - Prefer `harness jobs wait <id>` in prompt guidance. Only relax repeat counts for `harness jobs list|log` when the job's log byte offset strictly advances; if a job stalls with zero log growth, repeated identical polls still trip the doom-loop guardrail.
- **Guardrails (`src/agent/turn.rs`, `src/guardrails/plan_mode.rs`)**:
  - Block `background: true` in Plan Mode (`self.mode.is_plan()`); allowlist read-only `harness jobs list` and `harness jobs log` in `plan_mode.rs`.
  - Label `[background]` and display `job_timeout_secs` in `RequestApproval` prompts (`--confirm` / high-risk commands).
- **Lifecycle, TUI & headless integration**:
  - Implement synchronous process-group cleanup (`kill -KILL -{pgid}`, matching `PythonWorker::drop` in `src/tool/python.rs:24`) in `JobRegistry::drop` plus explicit shutdown on exit so neither TUI exit, headless `--goal` exit, nor panics orphan background jobs.
  - TUI (`src/tui/mod.rs`): show active job count in the footer. When `AgentEvent::JobFinished` arrives, enqueue a continuation nudge into `app.queued_messages` if `active_task.is_some()` (avoiding `Agent` mutex contention), or dispatch a turn immediately if idle.
  - Headless goal mode (`src/agent/mod.rs:569`, `src/main.rs:308`): if an iteration finishes without `<GOAL_COMPLETE>` while background jobs are `Running`, await the next job-completion event (bounded by timeout) instead of firing `build_goal_nudge_prompt` in a tight loop.

---

## 2. Unlimited turns & periodic checkpointing

- **Optional limits via `NonZeroUsize` (`src/config.rs`, `src/agent/`)**:
  - Accept numeric `0` for `--max-turns` (default `100`) and `--max-goal-iterations` (default `30`), converting via `NonZeroUsize::new` (`0` -> `None` = unlimited, matching `--compact-tokens` in `src/config.rs:151`).
  - Update `AgentEvent::GoalStarted`, `AgentEvent::GoalIteration` (`src/agent/mod.rs:132`), and `build_goal_nudge_prompt` (`src/goal.rs:62`) to format `Option<NonZeroUsize>` cleanly (e.g., `iteration 4` vs. `iteration 4/30`).
- **Existing safety rails stay active**:
  - `LoopDetector` (`src/agent/loop_detector.rs`) aborts stuck repeat/cycle loops.
  - `max_tokens: Option<u64>` remains available as an optional cumulative token ceiling.
  - Auto-compaction bounds context window usage (Section 3).
- **Signal-only periodic checkpointing + lock-free snapshot (`src/agent/`, `src/tui/mod.rs`, `src/main.rs`)**:
  - Expose a lock-free shared message snapshot handle from `Agent` (e.g., `tokio::sync::watch::Receiver<Arc<[Message]>>` or `Arc<std::sync::RwLock<Arc<[Message]>>>` refreshed at checkpoint/compaction boundaries) and emit a lightweight signal `AgentEvent::Checkpoint { turn_idx: usize, context_tokens: u64 }` every `N` tool rounds (e.g., `N = 5`) from `run_turn_inner` — no `Vec<Message>` payload in the event channel and no mid-turn deadlock on `Mutex<Agent>`.
  - TUI reads the shared snapshot and persists `app.session` on `AgentEvent::Checkpoint` (preserving `app.session.transcript`).
  - Pass `session_store` and `initial_session` (already loaded for `--resume` / `-c` at `src/main.rs:183-191` and `257-260`) into `run_headless_goal` (`src/main.rs:308`) and save on `Checkpoint` and exit so crashed headless `--goal` runs resume cleanly.
- **Goal mode idle progress guard (`src/agent/mod.rs`)**:
  - Track consecutive tool-free goal iterations that emit neither `<GOAL_COMPLETE>` nor `<GOAL_BLOCKED>` while **no background jobs are `Running`**. Stop with `GoalOutcome::Blocked` after `K` consecutive idle rounds (e.g., `K = 3`) rather than relying on exact assistant text equality.

---

## 3. Auto-compaction upgrades

Current design (summarize old groups, keep `MIN_RECENT_GROUPS`, reactive 400 retry, fallback trim) is solid; fix rolling-state loss and context bloat over long runs:

- **Preserve rolling summaries across compactions (`src/agent/compaction.rs`)**:
  - Fix `shrink_messages_for_summary` (`compaction.rs:174`) and `fallback_trim_messages` (`compaction.rs:236`), which currently `drain(..drop_count)` from index `0` of non-system messages — deleting `self.messages[1]` (the previous summary + original user request/checkpoint) first whenever `full_est > hard_summary_cap`.
  - Pin the synthetic checkpoint/summary message (or store `last_summary: Option<String>` on `Agent`), update `build_compaction_request_prompt` (`compaction.rs:300`) to explicitly merge prior summary state, key decisions, modified files, and active job IDs with new progress, and cap summary budget so it cannot grow unboundedly across dozens of compactions.
- **Aged tool-output offload pass (`src/agent/compaction.rs`)**:
  - Before invoking LLM summarization, scan `role == "tool"` messages older than `MIN_RECENT_GROUPS` whose content exceeds an aging threshold (e.g., `4 KiB` — below `max_output_bytes`, so not spilled at execution time).
  - Spill their full payloads to `spill_log_dir()` (`$TMPDIR/harness-logs`) and replace `msg.content` in-place with a compact head/tail preview + file path stub.
  - Recompute `context_tokens`; if offloading drops usage below `compact_tokens`, skip the LLM summarization call entirely (and otherwise keep `full_est <= hard_summary_cap` so summarization doesn't drop history groups).
- **Accurate preflight token accounting (`src/agent/turn.rs`, `src/agent/compaction.rs`)**:
  - Include `estimate_tools_tokens(&tools)` (and `PLAN_MODE_SYSTEM_ADDENDUM` when in Plan Mode) whenever recomputing `self.context_tokens` after compaction/trim (`compaction.rs:425`, `445`) and after multi-tool batches so proactive compaction triggers before provider 400 errors.
- **Full-history tool-call invariant (`src/agent/mod.rs:404`)**:
  - Generalize `repair_dangling_tool_calls()` from checking only `self.messages.last()` to scanning the entire `self.messages` slice so every `assistant` `tool_call` ID has a matching `tool` message (inserting synthetic cancellation responses if missing and removing orphaned `tool` messages). Run at turn start, on session load, and after every compaction or fallback trim.

---

## Suggested implementation order

1. **Unlimited turns (`Option<NonZeroUsize>`) + idle goal guard + `AgentEvent::Checkpoint`** — small surface area, unblocks long TUI and headless runs safely.
2. **Rolling summary pinning + aged tool-output offload + full-history `repair_dangling_tool_calls()` + token accounting fixes** — stabilizes context quality over dozens of compactions.
3. **Background jobs (`src/tool/jobs.rs`, `SubCommand::Jobs`, TUI `/jobs` & footer, completion nudges)** — largest additive feature, builds cleanly on 1 and 2.
