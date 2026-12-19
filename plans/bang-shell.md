# Bang Shell (`!` prefix)

Run input that starts with `!` as a local shell command, Claude Code style.
Output is injected into the agent's LLM context so the agent can reason about it.

## Scope

- TUI only. No new built-in LLM tool (AGENTS.md two-tool rule respected).
- Headless mode unchanged.
- Plan Mode blocks `!` at input.
- Shell commands are mutually exclusive with agent turns (single task slot).

## UX rules

- Only a leading `!` triggers shell mode. Detection: `input.trim().strip_prefix('!')`,
  then trim the remainder. Empty remainder (`!`, `!   `) → no-op.
  - `!ls` → shell. `a !b` → normal prompt.
  - `strip_prefix` on chars keeps UTF-8 boundaries safe; no manual slicing.
- On success: show command + output in transcript, inject result into agent context.
- On failure: show output in transcript, do not inject.
- Cancel (Ctrl+C) mid-shell: kill the child and its process group, no injection,
  no turn-end events.
- `!` bypasses the input queue: checked before the busy/queue branch in the
  Enter arm. Busy or Plan Mode → toast rejection, never queued.

## Design

### 1. `ActiveTask` enum (`src/tui/events/mod.rs`)

Replace `Option<JoinHandle<()>>` with:

```rust
enum ActiveTask {
    Turn { handle: JoinHandle<()> },
    Shell { handle: JoinHandle<()> },
}
```

Why: `cancel.rs` assumes any active task is an agent turn (runs
`repair_dangling_tool_calls()` and emits `AssistantMessageDone` + `TurnFinished`).
A shell task must not inherit those. Mechanical refactor of all `active_task`
references: 14 files / ~148 sites (`tui/mod.rs`, `events/*`, `commands/*`,
`pickers*`, `rename`, `completions`, tests) — not just the five originally
listed. Cancel behavior for `Turn` stays identical.

Per-variant cancellation:
- `Turn` → abort handle, then existing repair + turn-end events.
- `Shell` → abort handle only; no repair, no turn-end events. The event is
  never sent, so nothing is injected. Process-group kill happens in the
  subprocess layer (see §5), not via `kill_on_drop` alone.

While a shell runs, use a distinct `AgentStatus` (or `Executing(Builtin(Bash), cmd)`)
so the busy check, cancel prompt, and herdr/OSC "working" state stay correct.

### 2. Context injection (`src/agent/mod.rs`)

```rust
pub fn inject_user_context(&mut self, content: String) {
    self.messages.push(Message::user(content));
    self.recompute_context_tokens();
    self.refresh_snapshot();
}
```

- Plain `Message::user`, not a tool result: no `tool_call` pairing is created,
  so history stays OpenAI-valid. No need for `repair_dangling_tool_calls()`.
- `recompute_context_tokens()` (not a bare `estimate_messages_tokens` call):
  includes tool-definition tokens and clears `context_tokens_stale`.
- `refresh_snapshot()` matters: the UI reads context via `messages_snapshot()`,
  so injected content must be visible immediately, not only after the next turn.

### 3. Event: `AgentEvent::UserShellDone` (`src/agent/events.rs`)

```rust
AgentEvent::UserShellDone {
    command: String,
    output: ToolOutput,
    success: bool,
    duration_ms: u64,
}
```

One event for both outcomes — never `AgentEvent::Error` for shell failure
(the `Error` arm does not clear `active_task`; turns survive only because
`run_turn` sends `TurnFinished` afterwards).

- `success` = `!output.timed_out && output.exit_code == Some(0)`
  (cf. `turn.rs:1081`). A spawn/wait `Err` from `execute_bash_with_options`
  is the only non-`ToolOutput` case; map it to a `ToolOutput` with
  `exit_code: None, timed_out: false` and the error in `stderr`, `success: false`.
- The shell task sends this through the existing event channel; the main loop
  handles it. No direct mutation of `App`/agent state from the task.
- Handler (in `handle_agent_event`, which must take the `agent` lock or be
  followed by injection in the `tui/mod.rs` event loop): always `take()` the
  `ActiveTask` slot and return `true` so the loop persists. On success:
  push `ToolResult`, `agent.inject_user_context(...)`, set `session_dirty`.
  On failure: push `ToolResult` only (no injection, no persistence of a
  `Message` — but transcript still persists via the `true` return).
  Set `app.session_dirty = true` explicitly; `push_transcript` does not.
- At entry, push `TranscriptItem::User("!{command}")` so resume replays the
  command alongside its `ToolResult` and the injected `Message::user`.

### 4. Entry point (`src/tui/events/main_key.rs`, Enter arm ~line 27)

- Before the busy/queue check: `input.trim().strip_prefix('!')`, trim remainder.
  Empty remainder → no-op (return).
- Busy (any `ActiveTask` or non-`Idle` status): reject with a toast. No queueing.
- Plan Mode: reject with a toast and one `TranscriptItem::System` note,
  mirroring the agent-side `ToolBlockedInPlanMode` gate.
- Spawn via `execute_bash_with_options` (see §5), storing the handle as
  `ActiveTask::Shell`.

### 5. Execution

Reuse `execute_bash_with_options(command, workdir, BashExecOptions { ... })`
(`src/tool/subprocess.rs:36`). It already:
- clamps timeout via `timeout_secs.clamp(1, MAX_TIMEOUT_SECS)`,
- kills timed-out children (process-group kill),
- caps output at `max_output_bytes`,
- truncates at UTF-8 boundaries (`truncate_output`).

Options sourced from the agent (fields are `pub(super)`): add accessors or
lock the agent at spawn time for `default_timeout`, `budgets.max_output_bytes`,
`components.extra_path_dirs()`, and `jobs.jobs_dir()`; `chunk_tx: None`
(no live streaming of shell output).

Cancel/orphan fix: `kill_on_drop(true)` kills only the direct `bash` child,
not its process group. On `Shell` abort, run `kill_process_group` (or spawn
the shell under a process-group-aware wrapper) so grandchildren do not
survive. Acceptable fallback: document the orphan risk — do not claim the
subprocess layer kills the whole tree until this is done.

### 6. Display and persistence

- Reuse `TranscriptItem::ToolResult { kind: ToolRoute::Builtin(ToolKind::Bash), command, output, summary, duration_ms }`
  — already rendered by `src/ui/transcript_item.rs` and serialized, so resume works.
- Use `App::push_transcript` (`src/tui/state/app_impl.rs:266`) to keep
  `transcript_timestamps` in sync.
- Resume replays `User` + `ToolResult` from `transcript` and the injected
  `Message::user` from `session.messages`.
- Persistence happens through the `UserShellDone` handler returning `true`
  (cf. `TurnFinished`) plus `session_dirty = true`; `persist_session` is
  otherwise only invoked on turn completion.

### 7. Docs

- `src/ui/overlays/help.rs`: document `!` prefix.
- `README.md`: document the feature.
- `CHANGELOG.md`: `feat` entry under `[Unreleased]` with `[#hash]` (MINOR bump).

## Edge cases

| Case | Behavior |
| --- | --- |
| Empty `!` / `!   ` | No-op |
| Mid-string `!` (`a !b`) | Normal prompt |
| `!` while turn active | Toast rejection, not queued |
| `!` in Plan Mode | Toast + one System transcript note |
| Cancel mid-shell | Child + process group killed; no injection; no turn events |
| Non-ASCII / split output | Handled by existing `truncate_output` |
| Command failure (non-zero / timeout / spawn error) | Transcript only; nothing injected; slot cleared |
| `!` while shell active | Toast rejection, not queued |

## Implementation steps

Each step must pass `harness run check`:

1. Introduce `ActiveTask` enum and mechanically refactor all 14 files.
   Cancel behavior unchanged.
2. Add `Agent::inject_user_context` (via `recompute_context_tokens` +
   `refresh_snapshot`) + agent unit tests (mock `LlmClient`).
3. Add `AgentEvent::UserShellDone`, main-loop handling (slot clear, persist,
   inject on success), `!` detection before the queue branch in the Enter
   arm, spawn via `execute_bash_with_options`, and process-group kill on
   shell cancel.
4. Docs: `src/ui/overlays/help.rs`, `README.md`, `CHANGELOG.md`.
5. TUI tests with mock `LlmClient`; `ratatui::backend::TestBackend` for render.
   Include Plan Mode block, busy rejection, cancel-mid-shell (no injection,
   no turn events, no orphan), and failure (transcript only, slot cleared).

## Accepted trade-off

Shell commands are mutually exclusive with agent turns. A future second task
slot grows from the enum without rework.
