# Review: First-Principles Redesign Plan

Reviewed against the codebase on the draft of `plans/first-principles-redesign.md`.

## Fact-check (claims vs. code)

The plan's baseline is accurate:

- `Arc<Mutex<Agent<C>>>` held across 5 TUI files (`completions.rs`, `agent.rs`, `pickers.rs`, `pickers_keys.rs`, `events/mod.rs`).
- `SharedExecutionMode` + `snapshot: Arc<RwLock<Arc<Vec<Message>>>>` in `agent/mod.rs` / `agent/mode.rs`.
- Char-ratio token heuristics `DENSE_CHARS_PER_TOKEN = 2.5` / `PROSE_CHARS_PER_TOKEN = 5.5` in `compaction.rs`.
- `repair_dangling_tool_calls` referenced in 6 files.
- 1,113-line `harness_api.py` shelling out via `HARNESS_EXE`.
- `harness-core` still holds `theme.rs`, `osc.rs`, `icons.rs`, `herdr/`, `upgrade.rs`.

One correction: Rust is ~67k lines (`find crates -name '*.rs' | xargs wc -l` = 66,936), not ~74k. The plan likely counts Python/scripts.

## What's right

- Root causes are named correctly: buffer-then-compact, dual state, repair passes, duplicated capability surfaces.
- Target shapes (single actor, typed log, append-only history, provider adapters) are the correct end state.
- Migration is staged behind `check.sh`.

## Where it's weak

### 1. No measurement (biggest gap)

The plan never states the current cost: median prompt tokens per session, share of prefix vs. tool schemas vs. history, compaction frequency, cost of abort-repair cycles. The project's own rule says "explain the number" — this plan has none. Before stage 1, add instrumentation and target predicates, e.g.:

- median `usage.prompt_tokens` per turn in the eval suite: X → target 0.6X
- compactions per session: N → 0
- schema+prompt prefix bytes: X → target

Without this, "context efficiency" is untestable and every stage is opinion.

### 2. §2.3 fights §2.2 — retroactive masking breaks the prompt cache

Immutable-prefix caching only works with append-only history. "Replace tool payloads older than 2–3 steps with tombstones" rewrites `messages[0..n]` every turn — the provider cache dies on every edit. Only offload-at-return-time (before the payload ever enters history) preserves the cache. Drop retroactive masking, or accept it costs cache. The plan presents both as free wins; they conflict.

### 3. §2.1 moves complexity, it doesn't delete it

`harness_api.py` is already 1,113 lines. Replacing four typed tool schemas with `h.tasks.*`, `h.mcp.call`, etc. grows that file and creates a new failure domain: one IPC bug now breaks every capability instead of one tool. Also, the model loses schema-grounded tool-use training for `tasks`/`skill` — opaque Python calls are measurably less reliable on weaker models (local MLX models are in scope here). The direction has real precedent (code-mode MCP), but it needs an eval gate comparing call reliability before/after. No such gate is in the plan.

### 4. Stage ordering causes rework

Stage 4 (actor loop) reshapes the agent internals; stage 5 (typed event log) re-encodes the same state a third way. You'd refactor the agent twice. Stages 4 and 5 are co-dependent — design the event log first, then build the actor around it. As ordered, stages 1 and 3 also touch message management that stage 5 replaces wholesale.

### 5. §2.5 ignores migration and projection cost

- No story for existing sessions on disk (`messages` + `transcript` format). Resume and `--goal` from old sessions break silently.
- Projecting wire requests from an append-only log is O(n) per turn unless the projection is cached. That cache is dual state again — the very smell the plan attacks. Say explicitly: "projected wire state cached per provider adapter, invalidated on append."

### 6. Stage 1 under-specifies the failure mode

Usage-anchored tokens assume providers stream `usage`. Not all do (OpenAI needs `stream_options.include_usage`; some local servers omit it entirely). The plan needs the fallback stated: estimate-only mode when usage is absent. `turn.rs:396` already consumes `usage`, so plumbing exists — but the fallback contract is missing.

### 7. §2.4 understates the diff

Five TUI files hold `Arc<Mutex<Agent<C>>>` and pass it through event handlers, pickers, and completions. Converting to command/event channels is likely the single largest diff in the plan, landing after two stages that touch the same code. Not a blocker, but the sequencing and size estimate should reflect it.

### 8. Missing: risk register and kill criteria

Six stages, each irreversible in kind. No statement of "if eval shows X regression, stop/rollback." Add one line per stage.

## Bottom line

Diagnosis: correct. Direction: mostly right. The plan is a strong intuition dump that isn't yet an engineering plan. Before executing:

1. Add baseline metrics and target predicates (#1).
2. Resolve the cache-vs-masking conflict (#2).
3. Add eval gates for the code-mode consolidation (#3).
4. Swap stages 4/5 so the event log lands before the actor (#4).

Those four changes are cheap now and expensive to retrofit mid-migration.
