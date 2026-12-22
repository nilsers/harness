# Review fixes: Durable Markdown-Backed Agent Task Tracking

Plan reviewed: `~/.gemini/antigravity-cli/brain/c3f17a17-a2ea-4816-b4bd-a137d2a2068b/implementation_plan.md`

Verified accurate against the codebase: ratchet budgets (30/31, 477/479, 17/17), proptest dev-dependency, all referenced symbols, prompt "THREE tools" line, `ui/mod.rs` chunk layout, evals/scip pattern.

Fix items to resolve before building:

## 1. Concurrency hole in the store

`load_if_exists` on every turn means an external edit made *between* tool calls in one turn gets clobbered by the in-memory `TaskList` on the next save.

- Decide explicitly: document "last write wins; external edits honored only between turns," or add an mtime check before save.
- Do not leave the behavior implicit.

## 2. `tasks_bar_area` vs scrollback

- Hit-test the pinned bar against the *visible* rect each frame; auto-scroll must not leave a stale rect.
- Keep click handling before `app.selection = Some(...)` (plan already orders it correctly).
- Add a test: click on bar after scroll does not start a text selection.

## 3. `base_system_prompt` duplication risk

Rebuilding `system_prompt` from `base_system_prompt` in both `Agent::new` and `with_mcp_manager` is fragile; every future prompt path must remember to update it.

- Instead: one `fn build_system_prompt(&self) -> String` used everywhere.
- `set_tasks_enabled` just calls it. No stored duplicate string.

## 4. `tasks clear` / `/clear` semantics conflict

`clear_tasks()` deletes the `.md` file. If `/clear` calls it, `/clear` destroys durable state.

- Confirm intent: plan distinguishes `/new` (keep file) from `/clear` (delete file).
- Users may expect `/clear` to be transcript-only. Get an explicit decision; document it in help text.

## 5. `/tasks off` mid-session with a tasks call in flight

Disabling shrinks tool defs and prompts, but a pending `tool_call: tasks` may already exist in history.

- The supersede-collapse pass must not rewrite the *active* turn's tool_call/tool pairing.
- Add a test: disable mid-turn with a pending tasks call; pairing stays valid.

## 6. Semver and changelog hygiene

- New `--no-tasks` flag + `tasks_updated` event = MINOR bump (`feat`), per repo SemVer rules.
- Changelog entry under `[Unreleased]` must include commit ref `[#hash]` and name the proving check (`tests green`, `clippy clean`, or a specific test name).

## Observations (no action required)

- Compaction cooldown formula (`compact_tokens / 10`) should be one named constant, with the 4k-window test the plan already lists.
- Anti-loop design (tasks calls do not reset `IDLE_GOAL_ROUNDS`) matches the "did the work even run?" rule. Correct as written.
- Eval Tier B (N>=3, spread, limiter, ground-truth workspace check) satisfies the "explain the number" rule.
- Biggest risk is scope, not correctness: ~30 files in one pass. Consider a 3-PR split (store+tool -> agent/compaction -> TUI/evals), each green behind `./scripts/check.sh`.
