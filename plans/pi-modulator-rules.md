# Cross-event expectations for harness

## Problem

`harness` has hard-coded guardrails and user lifecycle hooks (`hooks.rs`), but
no mechanism that remembers a fact from one tool result and acts on it
later. Prompt guidance in `AGENTS.md` ("run the tests before finishing") is
the first thing the model drops when it decides the work is done, and
`LoopDetector` catches repetition, not omission. The missing capability is
a stateful, cross-event expectation: after an edit, a successful
verification must happen before the turn finishes.

This plan implements only that capability. It does not adopt the broader
pi-modulator rules design: no pre-tool gating, no `refuse_call`, no
detector/action vocabulary, no persistence layer.

## Goal and scope

Implement an opt-in, advisory-only expectations subsystem in
`harness-agent`:

- A pure deterministic state machine over tool-result observations.
- `trigger` / `require` / `reminder` / `max_reminders` packs (schema
  below), loaded only via `--expectations <path>`.
- At the finish point, one unmet expectation produces one reminder as an
  ephemeral trailing message and the turn continues instead of completing.
- In-memory state only: fresh on `Agent::new`, `clear_history`, and `--resume`.
  No sidecar, no new `AgentEvent` variant, no TUI or headless changes.

Explicitly out of scope: pre-tool refusal, tool-input rewriting,
finish-time blocking, modes, cooldowns, persistence, replay fixtures,
isolated review sessions.

## Files and symbols

### New module

- `crates/harness-agent/src/rules/mod.rs` — `pub mod expectations;`
- `crates/harness-agent/src/rules/expectations.rs` — pack types, matcher,
  validated `ExpectationPack`, `Expectations` state machine, unit tests.
  No async, no I/O, no clock, no randomness.

### Existing integration points

- `crates/harness-agent/src/lib.rs` — `pub mod rules;`
- `crates/harness-agent/src/agent/mod.rs`:
  `Agent.expectations: Option<Expectations>` and
  `Agent.pending_expectation_reminder: Option<PendingReminder>`. `Agent::new`
  constructs the state machine from an already validated pack in `Config`.
- `crates/harness-agent/src/config/runtime.rs` — add
  `expectations: Option<ExpectationPack>`; retain the CLI path only in the
  binary's clap `Config`.
- `crates/harness/src/main.rs` — after CLI parsing and before starting the
  provider or agent, load and validate the explicit path. Return an error with
  the path and parse/validation reason. A requested but missing or invalid pack
  prevents startup; it never silently disables expectations.
- `crates/harness-agent/src/agent/turn.rs`:
  - `run_tool_calls`: observe every `execute_tool_call` return — the
    `failed` flag is already in scope at all four sites (MCP, builtin
    plan-mode read-only, builtin, and the `tokio::select!` paths).
  - `run_turn_inner`: at the `tool_calls.is_empty()` finish point, after
    `notify_finished_jobs`, consult `expectations.on_finish()`; on
    `Some(reminder)`, store the pending reminder and continue the loop instead
    of returning `Completed`. The `Stop` hook only fires on a real completion.
  - `build_messages_for_llm`: append, but do not drain,
    `pending_expectation_reminder` as a trailing user message, mirroring the
    `pending_ephemeral_nudge` handling. Clear it and commit its reminder count
    only after the continuation receives a successful provider response.
    Clear it without consuming budget on every aborted/error turn exit and at
    the start of a new turn. Never emit a tool message, so tool-call pairing is
    untouched.
- `crates/harness-agent/src/agent/tools.rs`: `notify_finished_jobs` observes
  background-job completion in job-ID order; job *spawn* records nothing.
- `crates/harness/src/parser.rs` — clap `--expectations <path>` and tests;
  parsing into the runtime `Config` is replaced by the explicit loader above.
- `crates/harness-agent/src/agent/tests.rs` — mock-provider integration tests.
- `plans/expectations-harness.json` — reference pack used by unit and
  integration tests.
- `README.md` — document the opt-in flag, schema, matching semantics, reminder
  cap, and lack of persistence. Add an `Added` entry to `CHANGELOG.md` under
  `[Unreleased]` with the implementation commit hash and verification evidence.

## Pack format (v1)

```json
{
  "version": 1,
  "expectations": [
    {
      "id": "verify-after-edit",
      "trigger": {
        "tool": "bash",
        "argument_contains_any": ["git apply", "sed -i", "tee ", "patch "],
        "result": "succeeded"
      },
      "require": {
        "tool": "bash",
        "argument_contains_any": ["cargo test", "./scripts/check.sh"],
        "result": "succeeded"
      },
      "reminder": "You changed files but have not verified the change. Run `cargo test` before finishing.",
      "max_reminders": 2
    }
  ]
}
```

A matcher has `tool` (exact tool name, e.g. `bash`, `execute_code`), exactly one
of `argument_contains` or `argument_contains_any`, and `result`: `succeeded`,
`failed`, or `any`. Parse `bash` arguments with the existing `BashArgs` serde type
and match against `command`, not raw JSON. This excludes unrelated fields such
as `timeout_secs`. Parse `execute_code` arguments as `ExecuteCodeArgs` and match
against `code`. For MCP tools, use `ToolRoute::display_name()` (the wire name)
and match raw JSON arguments only when they form a valid JSON object. Treat
invalid builtin argument JSON as a failed execution; do not evaluate its
matcher substrings. Tool and argument
matching are case-insensitive on their lowercased values. Do not lowercase with
locale-sensitive rules; use Rust's Unicode `to_lowercase` and valid UTF-8
strings throughout.

Unknown versions or fields fail closed (`#[serde(deny_unknown_fields)]`).
Duplicate IDs, empty or whitespace-only IDs and reminders, empty substring
lists, empty substrings, and `max_reminders: 0` are invalid. A missing or
invalid explicitly requested pack is a startup error that names the path and
reason. `ExpectationPack::load(path)` owns I/O and error context at the binary
boundary (in a small I/O wrapper outside the pure engine module, or in the
binary); `ExpectationPack::parse(&str)` performs pure parsing and validation.
No-flag behavior and the no-I/O state machine remain unchanged.

The reference pack `plans/expectations-harness.json` covers: test /
format / lint after a `bash` edit, test after an `execute_code` write,
`cargo check` after a dependency change, and failure recovery for
`cargo test`, `cargo clippy`, `cargo check`, and `cargo fmt`.
`harness run test` satisfies test recovery, `harness run lint` satisfies
clippy recovery, and `harness run check` / `harness run verify` satisfy all
format/lint/test recovery expectations. The dependency expectation accepts
`cargo check`, `harness run verify`, or `./scripts/check.sh`; a `harness run
check` failure does not arm cargo-check recovery because that component does
not run `cargo check`.

## Determinism semantics

The engine is a pure function of the ordered observation stream. These
rules pin down the edge cases that would otherwise let two implementations
of the same pack disagree:

1. **Observation order.** Observations are processed in execution order.
   `run_tool_calls` executes calls serially in call order, so simply observe at
   each return site. A batched observation list is processed in order.
2. **Success / failure.** `succeeded` and `failed` map directly onto
   the existing `failed` flag in `agent/tools.rs` (builtin:
   `timed_out || exit_code != Some(0)`; MCP: `is_error`). Argument-parse
   failures, hook refusals, plan-mode refusals, unknown tools, declined
   approvals, and cancellation do not produce successful observations. They
   must not satisfy a `require` or arm a `result: "succeeded"` trigger.
3. **Background jobs.** Spawn records no observation. Each
   `notify_finished_jobs` poll observes newly finished jobs in ascending job ID
   order. Each completion is observed exactly once. `Done { exit_code: Some(0)
   }` is succeeded; `Done { exit_code: Some(_nonzero) }`, `Done { exit_code:
   None }`, `TimedOut`, and `Killed` are failed. A job that vanished without an
   exit code has not verified anything. A background completion may match a
   verification command only if it was spawned from `bash`; its observation
   uses `tool: "bash"` and the original command.
4. **One reminder per finish attempt.** At most one expectation is
   reminded per finish check. The reminded expectation is the
   earliest-armed one still open, in pack order on ties. Reminding one
   expectation does not consume the reminder budget of any other.
   A single observation may both satisfy an older expectation and arm
   a new one; satisfaction is evaluated before arming. When an observation
   matches an expectation's `require`, its own `trigger` is not evaluated for
   that same observation. This makes overlapping `trigger`/`require` matchers
   safe even with `result: "any"`: the matching requirement disarms the
   expectation and cannot immediately re-arm it.
5. **Arming is idempotent.** An observation that matches a trigger for
   an already-armed expectation does not reset its reminder count.
   Only a matching `require` observation disarms it. An unarmed expectation
   starts a new episode with its full reminder budget. When an armed
   expectation exhausts `max_reminders`, it becomes dormant and the current
   finish attempt completes normally. A later matching trigger starts a fresh
   episode with a fresh budget; exhaustion never disables a rule permanently.
6. **No wall clock.** Cooldowns and time-based rules are out of scope;
   state changes only on observations, finish checks, and response delivery.

## Reminder delivery

The reminder is an advisory message only. It is injected as an
ephemeral trailing user message by `build_messages_for_llm` (the
`pending_ephemeral_nudge` pattern), not persisted in history, not emitted as an
`AgentEvent`, and never counted as a tool response. `PendingReminder` contains
the expectation ID, armed episode, message, and whether its continuation
received a successful provider response. Delivery commits only that episode's
count; a concurrent observation may disarm the expectation, but must not move
the pending count to a later episode. A pending reminder is neither selected again nor
counted again by `on_finish`. The next successfully collected provider response commits one use of that
expectation's budget and clears the pending state before handling the returned
assistant message. The response need not contain tool calls. `Ok` after stream
collection, including provider-error events surfaced as `Err`, defines success;
start-of-stream alone does not. Cancellation, provider
errors, and other aborted exits clear the pending state without committing the
count. This also prevents a reminder from one turn leaking into the next.

Exhausting `max_reminders` completes the current turn normally; a later trigger
can arm the expectation again. Reminder continuations consume ordinary
`max_turns` rounds, so the existing round limit remains an independent bound on
the feature. Reaching that limit is an abort, not a successful verification or
completion. The feature never creates an unbounded reminder loop.

`require` observations are honored even when their expectation is dormant or
pending. Background completions observed immediately before the finish check
can therefore satisfy an expectation before a reminder is selected.

The existing `--verify` command in goal mode calls `execute_bash_with_options`
directly after `run_turn_inner`. It is not a tool-result observation and cannot
satisfy an expectation in v1. Document this boundary; do not claim that
`--verify` clears expectations without adding an explicit observation path.

## Implementation steps

1. Define pack types and the pure `Expectations` state machine in
   `rules/expectations.rs` with unit tests for arming, satisfaction,
   failure recovery, overlapping matchers, batch ordering, background-job
   outcomes, and reminder caps. Test exhaustion → new trigger → reminder and
   the full reference pack's `harness run test` / `check` / `verify` mappings.
2. Add `--expectations <path>` to clap and `Option<ExpectationPack>` to runtime
   `Config`. Load and validate the path before `Agent::new`; missing files,
   malformed JSON, duplicate IDs, unknown versions/fields, and invalid matcher
   combinations fail startup with actionable errors.
3. Wire observation into the four `execute_tool_call` return sites in
   `run_tool_calls` and into `notify_finished_jobs`. Parse builtin arguments at
   their existing typed boundaries and use `ToolRoute::display_name()` for MCP tools.
4. Add the finish check in `run_turn_inner` and the reminder commit in
   `run_turn_inner` after a successful continuation. Route all turn outcomes
   through one exit point that clears pending reminders without committing an
   undelivered count; also reset them on history/session reset.
5. Add mock-provider integration tests: edit → finish attempt → second
   request contains the reminder → `harness run test` → finish; failing-test
   variant where the reminder repeats; background-job completion satisfying an
   expectation; cancellation and provider failure after `on_finish` leaving no
   pending reminder or consumed budget in the next turn; no-flag behavior
   unchanged. Add binary-level tests proving invalid packs fail before agent
   startup in both interactive and `--goal` modes.
6. Document the feature in `README.md` and add the required `CHANGELOG.md`
   `[Unreleased]` entry after the implementation commit is known.

## Edge cases and error handling

Malformed packs, duplicate IDs, unknown versions or fields, failed triggers
(no arming), `require` observations that arrive before their trigger, batched
calls, cancellation, timeouts, non-ASCII boundaries, invalid tool argument
JSON, refused tools, and `JobState::Done { exit_code: None }`. Every tool call
still receives exactly one matching tool response — reminders never enter the
tool-message stream. State and pending reminders reset on `clear_history` and
`--resume`; pending reminders also clear on cancellation and provider failure
without consuming reminder budget.

## Verification

After implementation, run focused `rules::expectations` and agent
tests, headless goal tests, `./scripts/check.sh`, and the reference
pack against a mock-provider script. Determinism is proven by replaying
recorded observation sequences through the pure state machine in unit
tests, not by live runs. Offline replay proves engine behavior, not task
quality. Do not claim that the feature reduces model mistakes without separate
task-quality measurements; integration tests demonstrate delivery and state
transitions only.

## Decisions (resolved)

1. Explicit `--expectations <path>` only; no automatic project-pack
   loading.
2. Advisory-only: reminders, never refusals or finish-time blocking. The
   feature never creates an unbounded reminder loop.
3. In-memory state; `clear_history` and `--resume` start fresh.
4. Deterministic, pure state machine first; no persistence, evals, or
   paid holdout studies.
5. Reminder budgets reset when a new trigger arms a dormant expectation.
6. An observation satisfying an expectation cannot simultaneously re-arm that
   same expectation.
7. A reminder consumes budget only when its continuation receives a provider
   response; it is cleared on cancellation/error and at turn boundaries.
8. An invalid explicitly requested pack aborts startup; it is never ignored.
9. Builtin matchers inspect the typed `command` or `code` field; MCP matchers
   inspect `ToolRoute::display_name()` and valid raw JSON object arguments.
