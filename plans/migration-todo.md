# Migration todo — completing `plans/from-scratch-rebuild.md`

Status at creation: `3516038` (v3.0.1), clean working tree.
Verified at creation: `cargo fmt --check`, `scripts/check-rules.sh`,
`cargo clippy --all-targets -- -D warnings`, and `cargo test --workspace`
(586 passed). `deny`, `msrv`, and `semver` stages were not re-run locally.

This list is ordered by dependency. Do not skip ahead: Phase 2/3 change
the types Phases 1 and 4 depend on. Every commit keeps `./scripts/check.sh`
green and adds a `CHANGELOG.md` `[Unreleased]` entry with the commit hash
and the check that proves it. Do not delete `harness-agent` — Phase 7's
original instruction to do so was withdrawn in the plan's decisions
section (2026-12-24).

Legend: `[x]` done, evidence cited. `[ ]` remaining. `[~]` partial — the
remaining sub-items are listed underneath.

## Phase 0 — Baseline and spikes

- [x] Baseline recorded in `plans/from-scratch-rebuild.md` under "Baseline".
- [x] Feature freeze noted in `AGENTS.md`.
- [x] `rmcp` 3.17.0 spike recorded; spike tests in `crates/harness-mcp/src/spike_tests.rs`.
- [x] Session fixtures in `crates/harness-agent/tests/fixtures/` (plain, with-images, compacted).
- [x] Six workspace crates exist: `harness`, `harness-agent`, `harness-code`, `harness-mcp`, `harness-providers`, `harness-tui`.

## Phase 1 — Single source of truth (partial)

- [~] Event log / JSONL session storage / legacy import exist
  (`event_log.rs`, `session.rs`), but the second store and repair paths
  are still present:
  - [x] Remove `Session.messages` and its `from_legacy_messages` fallback
        (`session.rs:542`); keep `SessionLog::from_legacy_messages` only in
        the legacy importer path (`event_log.rs`). (Already true at
        `3516038`: `Session` has no `messages` field; the field exists only
        on `LegacySession`.)
  - [x] Delete `crates/harness-agent/src/agent/pairing.rs`
        (`repair_tool_pairing`) and `repair_dangling_tool_calls`; the loop
        must not repair pairings after the fact. Keep only
        request-side deep-JSON reframing in `llm/sanitize.rs`.
  - [ ] Rename `domain_log.rs` → `log.rs`, `LogEntry` → `Event`,
        `ToolInvocationEntry` → `ToolCall`, `ToolOutcomeStatus` → `Outcome`
        (serde field names stay stable for the legacy importer). Deferred:
        `LogEntry`/`SessionLog` are the serde wire format for persisted
        JSONL sessions and fixtures; renaming risks data loss with no
        behaviour gain. Revisit only with a migration test.
  - [x] Make the system prompt session-fixed: `rebuild_system_prompt`
        now only seeds an empty log; existing typed entries are never
        rewritten via `replace_history`.
- [x] Verify: `rg -n 'from_legacy_messages|repair_dangling|repair_tool_pairing' crates/`
      finds nothing outside the legacy importer; a session round-trips
      through JSONL; projection is a pure function of `&Session`;
      `./scripts/check.sh` green.

## Phase 2 — Provider-neutral layer (partial)

`harness-providers` has `CanonicalRequest`, `Provider`, `ProviderEvent`,
and a `MockProvider` (test module only). The live client is still
`OpenAiClient` in `harness-agent/src/llm/client.rs` behind the
`LlmClient` trait, with `ChatCompletionRequest`/`ChatCompletionResponse`
still defined in `harness-providers/src/lib.rs`.

- [x] Move `OpenAiClient` into `harness-providers` as an adapter over
      `CanonicalRequest`/`ProviderEvent`; keep SSE accumulation, timeouts,
      and the 400-poisoned-tail recovery (operate on events / truncate the
      log at the last `User` boundary, not on wire messages).
- [~] Move projection into `harness-providers`: `project_openai_messages`
      (`domain_log.rs:183`) becomes `project_openai(&Session) ->
      CanonicalRequest`; add proptest coverage that projection never
      emits an unmatched tool call.
- [x] Port `agent/tests.rs` `MockLlmClient` → `MockProvider` with scripted
      `ProviderEvent` streams; port `tui/test_support.rs` `MockLlmClient`
      the same way. All loop tests must pass against the new trait.
- [x] Delete the `LlmClient` trait, `ChatCompletionRequest`,
      `ChatCompletionResponse`, and `llm/types.rs`'s re-export shim;
      `harness-agent` must not depend on provider wire types.
- [x] Prove a second adapter needs no `harness-agent` change (stub adapter
      in tests). Then add the real Anthropic adapter (Messages API,
      `tool_use`/`tool_result` blocks, `content_block_delta` streaming).
- [~] Replace `pricing.rs` / `model_limits.rs` tables with `list_models`
      data plus a minimal local-server (MLX/oMLX) fallback; delete the
      staleness tests and `docs/model-tables.md`.
- [x] Verify: no `role: String` anywhere; `./scripts/check.sh` green.

## Phase 3 — Tool registry and policy (partial)

`Tool`, `ToolCtx`, and `ToolRegistry` exist in `registry.rs`, but
`ToolKind`/`ToolRoute` and match dispatch remain in `tool/mod.rs` and
`agent/tools.rs`, and `policy.rs` risk classification still keys off
`ToolKind`.

- [~] Port `bash` (with `tool/jobs/`), `execute_code` (persistent Python,
      IPC host), `skill`, and `tasks` onto `Tool`; add `risk(&self, args)`
      to the trait.
- [ ] Delete `ToolKind`, `ToolRoute`, `tool_definitions_for`, the match
      dispatch in `agent/tools.rs`, and the `ToolRoute` serde compat shim
      (`tool/mod.rs:99-137`). Policy decides from `Tool::risk` only.
- [ ] Add `tool_search` to the registry (needed by Phase 4; MCP tools are
      called by wire name through the registry).
- [ ] Verify: no `ToolKind`/`ToolRoute` references remain; `bash`,
      `execute_code`, `skill`, `tasks` behave identically through the
      registry; `./scripts/check.sh` green.

## Phase 4 — MCP on `rmcp` (not done)

`rmcp` 3.17.0 is a dependency, but the client is still hand-rolled:
`client/lifecycle.rs` (1,575 lines), `stdio.rs` (349), `http.rs` (289),
`oauth/flow.rs` (659), plus `lib.rs` (783) and `inventory.rs` (720).
Plan exit criterion: `harness-mcp` under 1,500 lines, no hand-rolled
JSON-RPC framing.

- [ ] Implement the `harness-mcp` client on `rmcp`: connect (stdio +
      Streamable HTTP), `list_tools`, search, describe, call with
      per-server timeout, name sanitization, inventory/summary.
- [ ] Port config merging, trust store, and the credential store
      (`0600` files under `~/.harness/`); keep the
      `~/.harness/mcp.json` + `.harness/mcp.json` merge order and file
      format.
- [ ] Delete `stdio.rs`, `http.rs`, `client/`, `oauth/` flow/discovery
      code, and protocol code in `lib.rs`; replace
      `crates/harness-mcp/src/bin/rmcp-spike-server.rs` with a real
      fixture server used by integration tests.
- [x] Delete `mcp_resources_context` / `mcp_prompts_context` assembly
      (`agent/mod.rs:64-65, 232-259`); resources/prompts are surfaced
      through `tool_search` and `/mcp` inventory only. Keep elicitation,
      routed through `AgentEvent::RequestElicitation`.
- [ ] Delete `docs/mcp-gaps.md`, `docs/mcp-plan.md`, `docs/mcp-review.md` (deferred with transport switch)
      (SDK-implemented or obsolete).
- [ ] Verify: fixture-server integration test passes (list, search, call,
      error, timeout); `harness-mcp` non-test LOC under 1,500;
      `./scripts/check.sh` green.

## Phase 5 — Code intelligence as an MCP server (mostly done)

- [x] `[[bin]] harness-code-server` exists and exposes the query
      operations via `rmcp`; `.harness/mcp.json` entry documented.
- [ ] Verify: no `harness code` CLI subcommand, no TUI `/code` command, no
      `HARNESS_NO_CODE_INTEL` / `--scip-*` / `HARNESS_SCIP_*` flags, no
      `# Code Navigation` prompt block; library tests untouched and green.

## Phase 6 — Frontends (mostly done, by corrected design)

The literal `reduce(state, event) -> (state, effects)` target was
withdrawn (2026-12-24): `UiState` owns `AgentHandle`, MCP managers, and
one-shot reply senders. The implemented boundary is a pure
`reduce_key(&UiState, KeyEvent, busy) -> KeyEffect` classifier
(`crates/harness-tui/src/tui/events/reducer.rs`) plus explicit effect
application in the async loop, read-only rendering, and the
`state -> tui` import budget held at 0.

- [x] `reduce_key` / `KeyEffect` classifier and read-only rendering exist.
- [ ] Audit: headless `--goal` in `crates/harness/` is a printer over
      `AgentEvent` and drives the same actor as the TUI; no `App` type
      remains; `./scripts/check.sh` green.

## Phase 7 — Cleanup and release (not done)

v3.0.1 already shipped via `./scripts/release.sh`; this is a follow-up
cleanup, not a re-release. Do not bump versions until the items below
land.

- [ ] Fix stale docs: `AGENTS.md` still says "two crates" and puts the
      binary in `crates/harness-tui/src/main.rs` (it is
      `crates/harness/src/main.rs`); `plans/from-scratch-rebuild.md`
      header still says v3.0.0 release is pending; remove the five
      duplicated "projection tests" entries in its decisions section.
- [ ] Make tests hermetic: baseline showed `check.sh` failing from ambient
      `OPENAI_BASE_URL` / `OPENAI_MODEL` (MLX tests); isolate env in the
      affected tests so `env -i` / ambient-env runs pass.
- [ ] Reduce the unwrap/expect ratchet (493/502 at creation) before the
      next feature; do not raise the budget.
- [ ] Run the full feature checklist (plan §4) against a real provider
      and a local MLX endpoint; record results in the plan.
- [ ] Run the stages not verified locally at creation: `deny`, `msrv`,
      `semver` (`./scripts/check.sh` tolerates missing `cargo-deny`).
- [ ] Add `CHANGELOG.md` `[Unreleased]` entries per phase with commit
      hashes and proof checks; release only after Phases 1–4 land.
