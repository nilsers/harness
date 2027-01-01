# Changelog

## [3.13.0] – 2027-01-01

### Added

- Add named provider profiles (`~/.harness/providers.json`, `harness providers`, `--provider`) and a two-step Provider → Model picker in `harness-tui` with live endpoint discovery (`AgentHandle::list_models_for_endpoint`) and live provider/model switching (`AgentHandle::set_provider_model`). Add `crates/harness-server` and `harness serve` (`serve`, `pair`, `token`, `install`, `uninstall`) exposing a Tailscale-ready `/v1` REST + WebSocket daemon with bearer-token QR pairing, `launchd` installation, `caffeinate` idle-sleep prevention, and direct APNs HTTP/2 push notifications. Add the native SwiftUI iOS client under `mobile/ios/` with TUI-styled Markdown rendering, interactive approvals/elicitations, inline/viewport-scaled image previews, keyboard dismissal, and searchable Provider/Model/Reasoning-Effort pickers (`./scripts/check.sh` passed, `cargo test -p harness-server` 3/3 green, `HarnessAppTests` 4/4 green). [#ce7c0f2]

## [3.12.4] – 2026-12-31

### Changed

- Instruct the agent in `TASKS_PROMPT_SECTION` and the `tasks` tool description to update the task list between turns when scope changes or large tasks should be split into smaller steps, keeping at most 9 tasks at a time (`./scripts/check.sh` passed, clippy clean, tests green). [#d9278b4]

## [3.12.3] – 2026-12-31

### Fixed

- Resolve contradictory, duplicate, and missing prompt instructions across system, Plan Mode, Goal Mode, compaction, turn-limit, and tool-schema prompts: defer `h.decisions.append` recording until Plan Mode exits, restore newlines in `CHECKPOINT_TEMPLATE`, update the goal verification gate and work-trail guidance to align with contiguous `[!SUMMARY]` blocks, adapt the `# Tools` system-prompt section to `--no-tasks` and `--consolidate-tools`, document exact `h.decisions.append` parameters and `h.*` helpers, preserve decision context in fallback compaction trimming, guard the last-step `submit_final_answer` notice, and list `tool_search` in `AGENTS.md` (`./scripts/check.sh` passed, clippy clean, tests green). [#57d0604]

## [3.12.2] – 2026-12-31

### Changed

- Add success-criteria rules to the base system prompt, instruct the agent in `TASKS_PROMPT_SECTION` to turn tasks into verifiable goals and call `clear` when moving to work that does not need tasks, and document `clear` in the `tasks` tool description and `h.help()` (`./scripts/check.sh` passed, clippy clean, tests green). [#be27945]

## [3.12.1] – 2026-12-31

### Fixed

- Register the preloaded `execute_code` harness API module under `sys.modules["h"]` and `sys.modules["harness"]` in addition to `sys.modules["harness_api"]` so `import h`, `import harness`, and `from h import ...` resolve to the preloaded `h` global instead of raising `ModuleNotFoundError` (`tool::tests::h_and_harness_can_be_imported_as_modules`, `./scripts/check.sh`). [#1f10f0f]

## [3.12.0] – 2026-12-31

### Added

- Surface the engineering decision log to users in both the TUI and headless `--goal` mode: emit `AgentEvent::DecisionsUpdated` from `h.decisions.append` and session load/bind, expose `decisions` and `decisions_enabled` on `AgentSnapshot`, show a toast on new entries and a `DECISIONS n (m HITL)` status-footer pill when entries exist, add a scrollable decision log modal (`Ctrl+L`) plus `/decisions [print|on|off|path]`, print live `[decision]` lines and an end-of-goal Markdown log in headless mode, and emit `decisions_updated` payloads in `--json` mode (`agent::tests::python_ipc_decisions_append_persists_per_session`, `ui::tests::decisions_footer_pill_and_modal_render_entries`, `events::tests::decisions_updated_json_payload_has_expected_schema`, `./scripts/check.sh`). [#786632b]

## [3.11.1] – 2026-12-30

### Fixed

- Scale the inline tool-output offload cap with the model context window (`derive_inline_tool_output_bytes`, 4 KiB to 24 KiB) instead of truncating every response at 4 KiB, reuse existing spill log paths to prevent double-spilling, and snap offloaded head/tail previews to newline boundaries (`model_limits::tests::inline_tool_output_cap_scales_with_context_window`, `agent::tests::inline_tool_output_keeps_medium_source_inspection_inline_on_large_context`, `agent::tests::offload_inline_reuses_existing_spill_path_and_snaps_newlines`, `./scripts/check.sh`). [#c7a39e6]

## [3.11.0] – 2026-12-29

### Added

- Wire the engineering decision log into the agent: `h.decisions.append(...)` / `h.decisions.list()` / `h.decisions.markdown()` over host IPC, per-session append-only JSONL storage in `~/.harness/decisions/<session-id>.jsonl` via `DecisionStore`, `--no-decisions` / `HARNESS_NO_DECISIONS` opt-out, a `# Decision Log` system-prompt section plus goal/plan-mode addenda, decision-context injection on compaction, and a one-per-turn end-of-turn nudge when a mutating turn recorded no decision. `DecisionEntry` gains `assumptions`, `risks`, and `reversible`, and duplicate entry ids are rejected. Verified by `cargo test -p harness-agent -- decisions` (15 passed), the mock-server eval suite (`decision_log` case, 8/8 passed), and `./scripts/check.sh`. [#ae8c63c]

## [3.10.0] – 2026-12-29

### Changed

- Implement opencode-style step limits, per-call cancellation, and shell timeout promotion: per-agent step limit via existing `max_turns`, last-step notice with refusal of non-ends-turn tool calls, per-tool-call `cancel` with 5s cooperative grace before forced interrupt, first-failure stops siblings, user vs system/handoff interrupts distinguished, foreground shell timeout (default 120s, cap 600s) promotes to a background job instead of killing, `background: true` timeouts keep killing, `timeout: 0` falls back to the default for foreground and means no deadline for background, and web-fetch timeout validation (default 30s, cap 120s, reject 0). Verified by `./scripts/check.sh` (all checks passed). [#3fbfe69]

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/).

## [3.9.0] – 2026-12-28

### Added

- Add the engineering decision log to `harness-agent`: `DecisionLog` stores `DecisionEntry` records as append-only JSON lines, validates required fields and `MAX_DECISION_FIELD_BYTES`, tracks `Approval` (`pending`/`approved`) and terminal `Outcome` state, and renders the log as Markdown with pending-approval and rejection counts. Types are exported from `harness-agent`. (`decisions::tests` green, `./scripts/check.sh` passed.) [#bed9794]


### Removed

- Delete the completed `plans/*.md` design documents (`10x-improvement`, `from-scratch-rebuild`, `migration-todo`, `omp-code-intelligence-adoption`, `pi-modulator-rules`); move `expectations-harness.json` to `crates/harness-agent/tests/fixtures/`, which tests include via `include_str!`. [#1b4e9bb]

## [3.8.0] – 2026-12-27

### Added

- Run consecutive read-only tool calls in parallel batches: an owned `ToolExecContext` lets bash and MCP executors run without `&mut Agent`, a sequential pre-pass (route, pre-tool hooks, Plan Mode, approvals) gates batch admission, and batches run up to 6 in flight with one call per MCP server, results pushed in original call order. `Executing`, `ToolOutputChunk`, and `ToolResult` events carry the call id so the TUI attributes concurrent output (`parallel_read_only_bash_batch_beats_sequential_sum_and_preserves_order`: cap=6 349ms vs cap=1 1.004s on a 3-call cksum round, 3 runs, tight spread). [#be78949]
- Retry transient provider failures on the initial POST: `ProviderError::Http { status, retry_after, body }` preserves the legacy `API error ({status}): {body}` display, and both the streaming and non-stream paths retry up to 4 attempts on 408/409/429/5xx honoring `Retry-After` with backoff and jitter (`stream_retries_429_then_succeeds_and_chat_completion_retries_500`, `chat_completion_exhausts_retries_on_persistent_429`). [#643c491]
- Plumb MCP tool annotations through: `readOnlyHint`/`destructiveHint`/`idempotentHint` are parsed into `McpTool` and `McpToolInfo`, and Plan Mode admits tools the server marks read-only on mixed servers (`collect_listed_tools_parses_annotation_hints`). [#b54517b]
- Add a `parallel_latency` mock-server eval case issuing three read-only `cksum` calls in one round, reporting median/min/max over 3 runs; the mock suite now passes 7/7. [#767189b]

### Changed

- Cache tool definitions on `Agent`, keyed on the MCP definitions epoch, a per-server up/down bitmap, and `tasks_enabled`/`consolidate_tools`/`eager_mcp`, with the token estimate cached alongside (`tool_definition_cache_reuses_key_and_invalidates_on_tasks_toggle`). [#ae1ca73]
- Bill cached prompt tokens at cached input prices: `estimate_cost` takes the full `Usage`, charging `prompt_tokens - cached_tokens` at input price and `cached_tokens` at a per-model `cached_input` rate (gpt-4o 0.5×, gpt-4.1 0.25×, gpt-5 and Claude 0.1×; `None` falls back to input). [#a661171]

## [3.7.0] – 2026-12-26

### Changed

- Raise the default foreground tool timeout from 30s to 300s (`DEFAULT_TIMEOUT_SECS`) and the maximum foreground timeout (`MAX_TIMEOUT_SECS`) from 300s to 900s across CLI/runtime config, `HerdrResumeDefaults`, tool schemas, `harness_api.py` (`h.run_tests`, `h.clippy`, `h.verify`, `h.mcp.call`), and `.harness/components.json`. Propagate `.harness/components.json` `timeout_secs` (including `harness run <name>`, composite `depends` chains, and `match_prefixes`) to `bash` and goal `--verify` when `timeout_secs` is omitted, while keeping explicit `timeout_secs` overrides. Inject actionable timeout and clamp hints into timed-out tool output, display clamped effective timeouts in approval prompts, and allow `LoopDetector` retries with strictly larger timeouts without triggering false doom-loop aborts (`tool_definitions_advertise_default_and_max_timeouts`, `timeout_hints_report_effective_limit_clamp_and_recovery`, `harness_api_uses_300s_default_and_900s_max_timeouts`, `timeout_for_command_resolves_harness_run_depends_prefixes_and_cycles`, `loop_detector_allows_timeout_escalation_but_still_guards_repeats`, `agent_timeout_returns_hint_and_allows_retry_with_higher_timeout`, `agent_bash_inherits_component_timeout_when_omitted_and_respects_explicit_override`, `parses_default_timeout_and_override`; `./scripts/check.sh` passed: 695 passed, 0 failed, 1 ignored, clippy clean, rules passed). [#30c32ae]

### Fixed

- Make `scripts/check-rules.sh` fall back cleanly to `grep` when `rg` is unavailable on CI runners (`./scripts/check-rules.sh` passed). [#e85ae28]
- Satisfy Clippy 1.100 lints across `harness-agent`, `harness-code`, `harness-providers`, and `harness-tui` (`cargo clippy --all-targets -- -D warnings` clean). [#012fbca]

## [3.6.0] – 2026-12-26

### Added

- Add a `specs` CI job that runs `./scripts/check.sh --stage specs` on GitHub Actions (Java 17, cached `tla2tools.jar`, 30-minute timeout), a `specs` stage in `scripts/check.sh`, and a `specs` component in `.harness/components.json` so TLA+ model checking is enforced instead of only run manually.

### Fixed

- Enforce deadlock detection in `scripts/check-specs.sh`: each cfg is rewritten into the isolated workspace with an explicit `CHECK_DEADLOCK TRUE`, target runs are checked for `Error: Deadlock` even when TLC exits zero, and a witness that reaches a deadlock now fails as a distinct error instead of being matched against its expected violation. Fix the stale `specs/README.md` state-count totals (23,337,888 generated / 4,626,859 distinct). [#5aa6a29]

## [3.5.1] – 2026-12-26

### Added

- Add 14 TLA+ formal specifications (`specs/*.tla`), target TLC model configurations (`specs/*.cfg`), 89 bug- and regression-witness configurations (`specs/witnesses/*_Bug.cfg`), crate-by-crate coverage documentation (`specs/README.md`), and the TLC verification runner (`scripts/check-specs.sh`) covering concurrent and stateful protocols across all six workspace crates (`./scripts/check-specs.sh`: 14/14 targets passed across 23,337,724 generated and 4,626,869 distinct states with 0 deadlocks and 0 zero-hit actions under `-coverage 1`, 89/89 exact `EXPECTED_VIOLATION` matches; `./scripts/check.sh` all stages passed). [#b96dc1c]

### Fixed

- Fix SCIP index cache, manifest, and subprocess lifecycle defects in `harness-code`: snapshot workspace manifests before running indexers, serialize manifest updates under an in-process mutex plus fail-closed lockfile offloaded to `spawn_blocking`, fingerprint and reload `.scip` indexes in `CodeWorkspace::load_scip`, drain indexer and `files::run_captured` stdout/stderr pipes concurrently with bounded grace teardown, sanitize custom indexer output stems and use `.scip.tmp.<pid>.<seq>` staging paths, validate single-fd metadata before writing `.hcache` sidecars (bumping codec v3 with full `enclosing_range`), fix `*.sln`/`*.csproj` marker detection and `sources_newer_than`, and deduplicate discovered `.scip` paths (`chatty_indexer_does_not_deadlock_pipe_and_mid_run_edit_is_not_skipped`, `code_workspace_reloads_when_existing_scip_index_changes_v1_to_v2`, `cancelling_indexer_kills_process_group_without_leaving_orphan`, `run_captured_drains_large_stdout_and_stderr_without_deadlock`; `./scripts/check.sh` all stages passed). [#34984ef]

- Fix concurrency, streaming, OAuth, compaction, job, IPC, snapshot, session, TUI, and CLI defects across `harness-providers`, `harness-mcp`, `harness-agent`, `harness-tui`, and `harness`: stream SSE incrementally via `unfold` with immediate `[DONE]` finalization, collision-free `ToolCallArgsDelta { id, delta }` routing, atomic `(model, reasoning_effort)` snapshots, and locked `debug_log::disable()`; fix MCP stdio framing, pending/progress cleanup, server-request ID filtering, serialized connect/kill/untrust lifecycles, elicitation cancellation without holding `state`, fail-closed OAuth credential storage, deadlock-free `sign_out()`, and multi-attempt OAuth paste; fix agent cancellation across approvals, Plan Mode, compaction, verification, hooks, and `execute_code` (syncing committed `h.tasks` on cancel), 4-tier compaction accounting and multi-tool `aged_limit`, tagged `JobState` serde and disk-first job reconciliation, 2-phase all-or-nothing `SnapshotStore` undo, single-owner session title updates and `OpenAiProjectionCache` invalidation, and `HerdrReporter` failure retry; fix TUI background-cancel queue draining, modal z-order/paste/mouse priority coherence, approval/elicitation queues, `ElicitKind::Form` editing/paste, `TitleSource::Manual` protection, `ExecutionMode` epoch sync, session-switch resets, clean upgrade relaunch, headless SIGINT unwind during stdin approval, and MCP shutdown on all exit paths (`./scripts/check.sh`: 687 passed, 0 failed, 1 ignored, clippy clean, rules passed with `unwrap/expect` 498/502 and `#[allow/expect]` 10/17). [#acf5dbd]

- Update `specs/README.md` to classify all 87 fixed live-defect TLA+ witnesses alongside the 2 design-invariant witnesses as 89 regression checks (`./scripts/check-specs.sh`: targets=14, witnesses=89, failures=0). [#a9fac2c]

## [3.5.0] – 2026-12-25

### Added

- Prioritize `explore` and `impact` as primary tools in `harness-code-server` (moving them to the top of `tools/list`, adding MCP server `instructions`, and tightening tool descriptions to stop redundant file re-reads), sort `explore` call edges with production files first, scan returned production slices in `explore` for dynamic-dispatch boundaries, and tighten `prompt.rs` and `execute_code` descriptions to favor one-shot `explore`/`impact` calls (`stdio_server_supports_graph_tools_and_recoverable_miss_guidance`, `./scripts/check.sh` all stages passed, `evals/scip/run.py` 27/27 passed, `evals/code/run.py --mock-server --index-scip` 4/4 passed; live N=1 oMLX probe on `Muse-Glimmer-1.5-30B-MLX-4bit` cut total `mcp_code_server` tool calls from 57 to 27 across the 4 cases with 4/4 first-call `explore`/`impact` selection). [#af7e185]

- Advertise code-intelligence tools (`h.code` methods and connected MCP code tools) in the default system prompt (`crates/harness-agent/src/config/prompt.rs`) and `execute_code` tool schema (`crates/harness-agent/src/tool/mod.rs`), and add `refs`/`impls` aliases on `h.code`. Extend `evals/code/run.py` with `unprompted` and `mcp_code_server` arms plus `--model`, `--base-url`, `--mlx`, `--arms`, and `--lazy-mcp` flags (`tool_definitions_expose_bash_execute_code_and_skill`, `./scripts/check.sh` all stages passed, `evals/code/run.py --mock-server --index-scip` 4/4 passed across all 4 arms; live N=1 probe on local oMLX `Muse-Glimmer-1.5-30B-MLX-4bit` recorded 100% MCP adoption and 75% unprompted `h.code` adoption). [#54d8714]

- Expand `evals/scip` from 18 to 27 cases covering `callees`, multi-hop `impact`, ambiguous SCIP `def`/`refs`, oversized container `show` outlining, corpus ranking, `.harness/scip.json` glob excludes, `&dyn Animal` dynamic-dispatch warnings, and MCP path-traversal `isError` enforcement (`evals/scip/run.py` 27/27 passed). Add `evals/code` A/B eval harness comparing `h.code` (`explore`, `impact`, `callers`, `callees`, `show`) against a `bash`-only baseline with Tier A deterministic mock replay and Tier B live multi-run reporting (`evals/code/run.py --mock-server` 4/4 passed in Tree-sitter and `--index-scip` modes; `evals/tasks/run.py --mock-server` 6/6 passed; `./scripts/check.sh` all stages passed). [#2d0e619]

## [3.4.0] – 2026-12-25

### Added

- Add call-graph queries (`callers`, `callees`, `impact`) and bundled one-shot `explore` to `harness-code`, `harness-code-server` MCP, and the `h.code` Python REPL façade. Reference occurrences now include their enclosing symbol name. Ambiguous SCIP symbol lookups preserve all matching definitions and references instead of returning only the first match. Oversized containers in `show` render direct member outlines when their span exceeds `max_lines`. Workspace ranking downranks test, fixture, and generated files and honors glob `exclude` patterns in `.harness/scip.json`. Recoverable lookup misses in `harness-code-server` return structured non-error JSON guidance with candidate symbols while path traversal and I/O failures stay MCP errors. Low-reference lookups emit query-time dynamic-dispatch warnings (`getattr`, computed member calls, reflection, `dlsym`, Rust `dyn` trait objects) (`callers_callees_and_impact_trace_multi_hop_chain_treesitter`, `callers_callees_and_impact_use_scip_when_indexed`, `ambiguous_scip_symbol_returns_all_definitions_and_references`, `show_outlines_oversized_container_and_slices_small_container`, `corpus_downranks_tests_and_fixtures_and_honors_scip_excludes`, `explore_extracts_terms_traces_call_edges_and_caps_line_budget`, `dynamic_dispatch_warns_on_low_ref_targets_and_ignores_comments_and_utf8`, `stdio_server_supports_graph_tools_and_recoverable_miss_guidance`, `h_code_graph_and_explore_methods_work_over_ipc`; workspace tests 637 passed, 1 ignored; `./scripts/check.sh` all stages passed; `evals/scip/run.py` 18/18 passed). [#3b7ba3c]

## [3.3.0] – 2026-12-25

### Added

- Add `xhigh` reasoning effort: the provider enum, `--reasoning-effort xhigh`, `OPENAI_REASONING_EFFORT=xhigh`, the `/effort` picker, and persisted per-model preferences now accept it, and it is sent as `"reasoning_effort": "xhigh"` in the request payload (`parses_reasoning_effort_flag`, `serializes_reasoning_effort_when_set_and_updates_dynamically`, `renders_effort_selection_modal_with_preselected_active_level`; workspace tests 621 passed, 1 ignored; rules, fmt, clippy, deny, semver stages passed). [#40fa800]

## [3.3.0] – 2026-12-25

### Changed

- Ship `harness-code-server` alongside `harness` in releases: the GitHub Release workflow and the local macOS upload script now build, package, checksum, and upload `harness-code-server-macos-aarch64` (`.tar.gz` and `.sha256`) next to the main binary. [#cac2773]

- Gate reasoning-effort selection by what the active model supports. `ModelEntry` now parses server-reported reasoning metadata (`supported_reasoning_effort`, `supported_reasoning_levels`, and the models.dev-style `reasoning.effort` capability, tolerating `null` entries), and a static fallback table covers OpenAI `gpt-5.2`+ (`xhigh`), Claude adaptive-thinking families, and `qwen3`. The `/effort` picker lists only supported levels, `/effort <value>` rejects unsupported values, and `--reasoning-effort` / `OPENAI_REASONING_EFFORT` warn and fall back to the server default for unsupported levels. Models with no reported or tabulated metadata keep all levels, preserving behavior for local servers (`model_entry_reports_supported_reasoning_effort_field`, `supported_reasoning_efforts_prefers_server_report_over_static_table`, `client_seeds_reported_reasoning_efforts_and_supports_queries`, `effort_selection_filters_options_by_supported_efforts`, `renders_effort_selection_modal_with_preselected_active_level`; workspace tests 628 passed, 1 ignored; rules, fmt, clippy, deny, semver stages passed). [#df5affe]

## [3.2.0] – 2026-12-24

### Added

- Add opt-in `--expectations <path>` packs with deterministic cross-event triggers, requirements, capped ephemeral reminders, background-job observations, and fail-closed startup validation (`rules::expectations`, agent expectation integration tests, binary startup tests; focused tests, workspace Clippy, and repository rules passed). [#3fb1924] (`./scripts/check.sh test`: 621 passed, 1 ignored; workspace Clippy and repository rules passed).

### Changed

- Improve e2e tests and evals: `evals/tasks` mock suite now covers all six cases (added `failure_adaptation` with a failing first attempt and `trivial_restraint`); fix session discovery globbing `.jsonl` files; rewrite `evals/scip` to drive `harness-code-server` over MCP (the `harness code` CLI was removed in Phase 5), with `line_span`/`kind_equals`/`name_equals`/`field_equals` matchers and a real `scip, stale` assertion (14/14); add deterministic headless `--goal` e2e tests (`crates/harness/tests/headless_goal_e2e.rs`) against a scripted mock LLM (`headless_goal_runs_bash_tools_and_completes`, `headless_goal_without_api_key_exits_before_running`)

## [3.1.0] – 2026-12-24

### Changed

- Remove history repair from Phase 1: delete `agent/pairing.rs` (`repair_tool_pairing`); `load_messages` now drops orphaned tool results instead of synthesizing responses for dangling calls, and `rebuild_system_prompt` no longer rewrites typed history. Deep-JSON reframing stays request-side in `llm/sanitize.rs` [#db30555] (`agent::tests::load_messages_drops_orphaned_tool_results`, `llm::sanitize` tests, `./scripts/check.sh`)


### Changed

- Phase 2: move the OpenAI-compatible client, SSE accumulator, and request sanitizer into `harness-providers`; `harness-agent::llm` is now a re-export shim. The turn loop always drives `Provider::stream()` (no `chat_completion` branch), `LlmClient` is deleted, and both mocks are `MockProvider`. Drop the hand-maintained context-window family table (server metadata and explicit size tags only) and the 180-day table staleness gates; add a `StubProvider` proving a second adapter needs no agent change [#33db4db] (`cargo test --workspace`, `cargo clippy --all-targets -- -D warnings`)


### Changed

- Phase 3 (partial): promote `registry.rs` to a real module with a corrected `ToolDefinition` shape, `risk()`/`plan_decision()` on `Tool`, builtin `BashTool`/`ExecuteCodeTool` wrappers, and `ToolRegistry::search` for `tool_search`. `Policy` gains `risk_for_tool`/`plan_decision_for_tool` delegating to the trait. `ToolKind`/`ToolRoute` dispatch in `agent/tools.rs` is kept because it backs persisted sessions and MCP routing; deleting it is a separate, larger migration [#0b7e53e] (`registry::tests`, `cargo test --workspace`)


### Changed

- Phase 4 (partial): MCP resources/prompts are no longer injected into the system prompt (discovery via `h.mcp` / `/mcp` only), and add an `rmcp`-backed stdio client (`client::rmcp_client`) with list/call/resource/prompt support, verified against `rmcp-spike-server`. The legacy hand-rolled `McpServer` transport remains for trust/OAuth/elicitation/HTTP until the manager is switched over [#91cfa3b] (`client::rmcp_client::tests::rmcp_client_lists_and_calls_echo`, `cargo test --workspace`)


### Changed

- Phase 5: remove the stale Plan Mode allowlist for the deleted `harness code` CLI (code intelligence is served by the `harness-code-server` MCP server); `harness-code` library and MCP server tests pass unchanged [#18f981d] (`guardrails::tests::blocks_removed_harness_code_commands`, `cargo test --workspace`)


### Changed

- Phase 7: fix stale `AGENTS.md` workspace description (six crates, binary in `crates/harness/`), correct the rebuild plan status and dedupe its work trail, bring the unwrap/expect ratchet back under budget (500/502). Verified: full suite passes under hostile ambient `OPENAI_BASE_URL`/`OPENAI_MODEL`; `cargo-deny` and MSRV 1.90 `cargo check` pass [#b46c3d3] (`./scripts/check.sh` all stages)

## [3.0.1] – 2026-12-24

### Fixed

- Route complete slash commands with arguments through the TUI command dispatcher instead of sending them to the LLM [#9928398] (`model_command_with_argument_is_not_sent_as_prompt`, `./scripts/check.sh` all tests passed)

## [3.0.0] – 2026-12-24

### Changed

- Migrate sessions to append-only JSONL event logs with legacy JSON import and backup preservation, split provider and CLI ownership into dedicated crates, and remove legacy code-intelligence CLI/TUI flags in favor of host IPC and MCP [#9830c07] (`./scripts/check.sh`: all workspace tests passed; OpenRouter and local oMLX goal checks passed)

### Fixed

- Remove obsolete SCIP CLI/environment flags, saved auto-index preference, and code-navigation prompt injection [#cea62d2] (`./scripts/check.sh`: all workspace tests and `harness-code` MCP server tests passed)
- Remove the legacy `harness code` CLI and its parser surface; code intelligence remains available through host IPC and MCP [#9b1d765] (`./scripts/check.sh`: 28 CLI and all workspace tests passed)
- Remove the legacy TUI `/code` commands and background SCIP auto-indexing; code queries remain available through host IPC and MCP [#6563fa2] (`./scripts/check.sh`: 177 TUI tests and all workspace tests passed)
- Route Python `h.code` through host IPC and remove the `HARNESS_EXE` subprocess fallback [#c398810] (`tool::tests`, `agent::tests::python_ipc_bridge_handles_code_and_tasks_without_spawning_cli`, `./scripts/check.sh` all stages passed)
- Move TUI test helpers out of the state module and remove test-only `state -> tui` coupling [#f190ff8] (`./scripts/check.sh`: 185 TUI tests and all workspace tests passed)
- Document the representable TUI reducer boundary and the retained actor-backed `UiState` design in the rebuild plan [#7a9dbb9] (`plans/from-scratch-rebuild.md` review; full gate passed at `5507b96`)
- Route every TUI key event through a central reducer and explicit effect dispatcher [#5507b96] (`./scripts/check.sh`: 185 TUI tests and all workspace tests passed)
- Render the TUI from read-only `UiState` through prepared layout and transcript metadata; apply render outputs after drawing [#365a994] (`./scripts/check.sh`: 182 TUI tests and all workspace tests passed)
- Preserve help overlay scroll bounds when rendering from read-only state [#b6e5653] (`./scripts/check.sh` all stages passed)
- Render the help overlay from read-only `UiState` with local scroll clamping [#43c9765] (`./scripts/check.sh` all stages passed)
- Rename the TUI state container to `UiState` across event, reducer, and render modules [#7b6890d] (`./scripts/check.sh` all stages passed)
- Route Vim input motions and line deletion through the input reducer [#ba6eca2] (`vim_motions_and_line_deletion_preserve_utf8`, `./scripts/check.sh` all stages passed)
- Keep clap value parsing in the `harness` binary and remove clap from the agent, provider, and TUI crates [#b5cee3d] (`parser::tests`, `cargo run -p harness -- --help`, `./scripts/check.sh` all stages passed)
- Remove the unused agent headless goal driver; the `harness` binary owns goal execution and JSON event output [#0dba06a] (`events::tests`, `./scripts/check.sh` all stages passed)
- Move clap subcommand schemas into the `harness` binary and remove duplicate agent CLI/job drivers [#1dd1f9e] (`parser::tests`, `cargo run -p harness -- --help`, `./scripts/check.sh` all stages passed)
- Move top-level clap parsing into the `harness` binary and convert it to plain agent runtime configuration [#06b9fc1] (`parser::tests`, `cargo run -p harness -- --help`, `./scripts/check.sh` all stages passed)
- Route rename input editing through the shared input reducer [#c53b2a3] (`tui::tests`, `./scripts/check.sh` all stages passed)
- Move code-target parsing into `harness-code` and use the shared provider reasoning type [#d9cd03c] (`targets::tests`, `./scripts/check.sh` all stages passed)
- Use deterministic runtime configuration defaults in agent and TUI tests [#6cf58fe] (`./scripts/check.sh` all stages passed)
- Move TUI key-event test helpers into `test_support` and remove duplicate wrappers [#e475283] (`tui::tests`, `./scripts/check.sh` all stages passed)
- Project provider requests from the session event log while preserving legacy messages, images, repaired tool calls, and compaction snapshots [#8752c3a] (`agent::tests`, `domain_log::tests`, `./scripts/check.sh` all stages passed)
- Persist sessions as JSONL metadata and sequenced events, with legacy JSON import and malformed-sequence rejection [#4c9ab88] (`session::tests`, `./scripts/check.sh` all stages passed)
- Consume canonical provider event streams in the agent loop and expose them from the HTTP adapter [#607f099] (`agent::tests`, `harness-providers` mock stream test, `./scripts/check.sh` all stages passed)
- Move the executable entry point into the `harness` crate and verify its real CLI help output [#7bb23ac] (`cargo run -p harness -- --help`, `./scripts/check.sh` all stages passed)
- Move MCP transport into `harness-mcp` and verify code-server discovery through `McpManager` [#2e6b437] [#3ff3dc8] (`harness-mcp` tests, `code_server::manager_discovers_and_calls_code_server`, `./scripts/check.sh` all stages passed)

- Add the v3 workspace crates and verify `rmcp` stdio, Streamable HTTP, and OAuth PKCE integration [#407b318] (`spike_tests`, `./scripts/check.sh` all stages passed)
- Move the runtime into `harness-agent`, remove `harness-core`, and add checked event-session and JSONL primitives [#55cd3aa] (`event_log::tests`, workspace tests, clippy clean)
- Add canonical provider events, a mock provider stream test, policy decisions, and a tool registry dispatch boundary [#dd4d828] (`mock_provider_streams_canonical_events`, `policy::tests`, `registry::tests`, clippy clean)
- Add `harness-code-server`, exposing outline, show, search, definition, references, implementations, and syntax checks over MCP [#8ca1493] (`code_server::stdio_server_lists_and_calls_outline`, clippy clean)
- Add `tool_search` for discovering connected MCP tools and schemas while keeping lazy schemas out of the default prefix [#38eb89b] (`tool_search_discovers_mcp_schema_without_eager_definitions`, 67 agent tests passed, clippy clean)
- Add checked append and compaction methods to `SessionLog` with projection and invalid-result tests [#b13c818] (`append_methods_preserve_projection_and_validate_results`, full gate passed)
- Add append-only observation and snapshot events for exact projection-compatible compaction [#417d85c] (`snapshot_events_preserve_observation_and_compaction_projection`, full gate passed)
- Record user, assistant, and tool events in `SessionLog` while preserving provider projection behavior [#aa8151b] (67 agent tests passed, full gate passed)
- Record observation, compaction, and provider-recovery snapshots in `SessionLog` without changing existing projections [#cbe8e93] (67 agent tests passed, full gate passed)
- Prove snapshot projection equivalence for images and repaired legacy histories [#eb9ef9f] (`snapshot_projection_matches_legacy_messages_for_images_and_repairs`, `snapshot_projection_handles_interleaved_legacy_tool_results`, full gate passed)
- Record complete wire messages and observation updates in `SessionLog` while preserving image content and tool ordering [#57fb090] (`complete_messages_and_observations_preserve_wire_history`, 67 agent tests passed, full gate passed)
- Fold snapshots and observations into `SessionLog` projection while preserving valid tool results and legacy repair behavior [#0590562] (`snapshot_events_preserve_observation_and_compaction_projection`, 67 agent tests passed, full gate passed)
- Prove restored-session projection matches legacy sessions [#f8f26f2] (`restored_session_projection_matches_legacy_session`, 68 agent tests passed, clippy clean)
- Load sessions and refresh wire messages through `SessionLog` projection [#8524b36] (68 agent tests passed, full gate passed)
- Prove event projection preserves images and masks tool results without duplicate outcomes [#9709e83] (`event_projection_matches_current_history_for_turns_and_compaction`, 69 agent tests passed, clippy clean)
- Verify restored sessions and event projections preserve tool results and image content [#f09ee5e] (`restored_session_projection_matches_legacy_session`, `event_projection_matches_current_history_for_turns_and_compaction`, 69 agent tests passed)
- Verify restored sessions and event projections preserve tool results and image content [#469630f] (`restored_session_projection_matches_legacy_session`, `event_projection_matches_current_history_for_turns_and_compaction`, 69 agent tests passed)
- Verify restored sessions and event projections preserve tool results and image content [#113a42b] (`restored_session_projection_matches_legacy_session`, `event_projection_matches_current_history_for_turns_and_compaction`, 69 agent tests passed)
- Verify restored sessions and event projections preserve tool results and image content [#7d36c02] (`restored_session_projection_matches_legacy_session`, `event_projection_matches_current_history_for_turns_and_compaction`, 69 agent tests passed)
- Verify restored sessions and event projections preserve tool results and image content [#ab040b4] (`restored_session_projection_matches_legacy_session`, `event_projection_matches_current_history_for_turns_and_compaction`, 69 agent tests passed)

## [2.3.0] – 2026-12-22

### Added

- Save the selected model as `model` in `~/.harness/prefs.json` and restore it at startup when no explicit model is provided [#9be38f9] (`prefs::tests::saves_and_loads_model_per_endpoint_and_effort`, `tui::tests::effort_selection_survives_model_switches_and_persists_per_model`, `./scripts/check.sh` all stages passed)

## [2.2.0] – 2026-12-22

### Added

- Write clipboard copies via OSC 52 (`format_osc52`, `write_osc52`) when running in Rex (`REX_BLOCK` or `TERM_PROGRAM=rex`) or SSH sessions and as a fallback when host clipboard utilities fail [#e6c38a8] (`osc::tests::osc52_encodes_utf8_and_writes_bel_terminated_sequence`, `browser::tests::detects_rex_session_from_rex_block_or_term_program`, `tui::tests::copy_to_clipboard_uses_osc52_for_remote_and_fallback`)
- Add `--no-mouse` (`HARNESS_NO_MOUSE`) CLI flag and `/mouse [on|off]` TUI command to toggle terminal mouse capture so the terminal client can handle selection and copy natively [#e6c38a8] (`config::tests::parses_no_mouse_cli_flag`, `tui::tests::mouse_slash_command_toggles_capture_and_clears_selection`)

### Fixed

- Route bracketed `Event::Paste` into the `/mcp` filter input and show remote paste guidance when `Ctrl+V` finds no host clipboard image in Rex or SSH sessions [#e6c38a8] (`./scripts/check.sh` all stages passed)

## [2.1.0] – 2026-12-22

### Added

- Add `McpManager::inventory()` and `McpManager::reconnect_server()`, tracking secret-redacted transport metadata, config source, protocol version, tools with original names and descriptions, resources, prompts, stderr tail, and disabled or `HARNESS_MCP`-filtered servers [#59f7722] (`mcp::inventory::tests`, `mcp::config::tests::load_with_skipped_reports_disabled_and_env_filtered_entries`, `mcp::tests::inventory_exposes_redacted_transport_tools_and_skipped_servers`)
- Add `harness mcp list [<server>] [--tools] [--json]`, CLI `awaiting-trust` and skipped-server visibility, and CLI-specific login/trust hints [#59f7722] (`config::tests::parses_mcp_list_flags_and_server_filter`, `headless::cli::tests::mcp_list_subcommand_handles_json_and_missing_server`)
- Open an interactive `/mcp` modal in the TUI with `/` filtering, scrollable server/tool/resource/prompt/stderr inspection, and `l`/`t`/`r`/`R` actions for login/logout, trust/untrust, reconnect, and refresh; add `/mcp inspect <name>` and `/mcp reconnect <name>` [#59f7722] (`ui::tests::renders_mcp_selection_modal_list_and_detail`, `tui::tests::mcp_slash_commands_open_modal_navigate_filter_and_list`)

### Changed

- Route TUI Home, End, and Alt-arrow cursor keys through the input reducer [#62d61cd] (`home_end_and_alt_arrows_preserve_utf8`, `./scripts/check.sh` all stages passed)
- Compact default `/mcp list` and `harness mcp list` output to a single summary header plus per-server status, transport, source, and counts, and colorize MCP status badges in TUI transcript rendering [#59f7722] (`ui::tests::renders_colorized_mcp_list_transcript_item`, `./scripts/check.sh` all stages passed)

## [2.0.0] – 2026-12-22

### Changed

- Anchor conversation token accounting to API `Usage` (with explicit fallback when omitted), spill inline tool outputs over `4 KiB` to disk at return time, apply zero-LLM observation masking at compaction boundaries, freeze the `messages[0]` system prompt prefix across turns, and move progress nudges and Plan Mode reminders to trailing ephemeral context [#5ed4559] (`agent::tests::usage_anchor_survives_turn_start_repair_and_falls_back_when_usage_omitted`, `agent::tests::inline_tool_output_offloads_oversized_result_at_return_time`, `agent::tests::boundary_observation_masking_skips_llm_summarization`, `agent::tests::ephemeral_progress_nudge_rides_outbound_request_without_mutating_messages`, `agent::tests::plan_mode_keeps_system_prompt_prefix_immutable`, `evals/tasks/run.py --mock-server`, `evals/tasks/run.py --runs 3`)
- Serve `h.code.*`, `h.mcp.*`, `h.skills.*`, and `h.tasks.*` inside `execute_code` over a `0600` Unix socket IPC server, omit MCP tool JSON schemas from default LLM requests unless `--eager-mcp` is set, and add opt-in `--consolidate-tools` schema folding [#5ed4559] (`agent::tests::python_ipc_bridge_handles_code_and_lazy_mcp_discovery`, `agent::tests::mcp_schemas_omitted_unless_eager_mcp_enabled`, `agent::tests::consolidate_tools_folds_tasks_and_skill_schemas_from_tools_list`, `evals/scip/run.py`)
- Store session history as an append-only `SessionLog` domain log with an incremental `OpenAiProjectionCache`, automatic read-only upgrade for legacy session JSON files, and provider-boundary payload sanitization in `llm::sanitize` [#5ed4559] (`domain_log::tests`, `session::tests::legacy_session_file_upgrades_to_domain_log_and_projects_transcript`, `agent::tests::deep_tool_json_in_restored_history_is_reframed_on_next_turn`)
- Split code intelligence into the standalone `crates/harness-code` workspace crate, move `upgrade` from `harness-agent` into `crates/harness-tui`, and remove `ui -> crate::tui` imports (`UI_TUI_BUDGET=0`) [#5ed4559] (`harness-code` tests, `check-rules.sh`, `cargo clippy --all-targets -- -D warnings`, `./scripts/check.sh`)

### Breaking Changes

- Replace `SharedExecutionMode`, `Agent::messages_snapshot`, and `Agent::repair_dangling_tool_calls` with `ExecutionMode` watch channels, `AgentActor`, `AgentHandle`, and cooperative `CancelToken` cancellation across core and TUI; move `harness_agent::code` into `harness-code` (re-exported as `harness_agent::code`) and move `harness_agent::upgrade` into `harness_tui::upgrade` [#5ed4559] (`agent::tests::cooperative_cancellation_closes_in_flight_tool_calls_without_dangling`, `tui::tests::double_esc_cancels_running_turn`, `tui::tests`, `ui::tests`, `./scripts/check.sh`)

## [1.28.0] – 2026-12-22

### Added

- Multimodal image support across LLM requests, MCP tool results, `execute_code` (`h.attach_image`), CLI `--image`, and TUI (`Ctrl+V` clipboard/Finder paste, `/image` and `/paste`, composer attachment chip bar, and transcript badges), backed by content-addressed storage (`~/.harness/attachments/`), `2000×2000` / `4.5 MiB` resizing with coordinate-scale hints, tile-based vision token estimation, compaction image stripping, debug-log base64 redaction, and actionable vision-unsupported model errors [#78833b0] (tests green, `image::tests`, `llm::tests::multimodal_message_serializes_parts_without_empty_text_and_redacts_debug_log`, `agent::tests::run_turn_with_images_hydrates_attachments_and_compaction_strips_images`, `agent::tests::python_attach_image_batches_image_into_trailing_user_message`, `agent::tests::vision_unsupported_error_strips_images_and_surfaces_actionable_message`, `ui::tests::renders_attachment_chip_bar_and_multimodal_transcript_badges`, `tui::tests::image_slash_commands_backspace_and_dropped_paste_work`, `./scripts/check.sh` all stages passed)

## [1.27.0] – 2026-12-22

### Added

- Durable per-session Markdown task tracking (`~/.harness/tasks/<session-id>.md`) via the `tasks` tool (`plan`, `add`, `start`, `done`, `skip`, `fail`, `list`, `clear`) with optimistic concurrency checks, compaction collapse and budget-capped context re-injection, compaction cooldown, headless `tasks_updated` JSON events, a pinned 1-line TUI bar with `Ctrl+T` drawer, `/tasks` commands, and `--no-tasks` (`HARNESS_NO_TASKS`) opt-out [#12cb6b7] (tests green, `tasks::tests`, `tasks::proptest`, `evals/tasks/run.py --mock-server`, `./scripts/check.sh` all stages passed)

## [1.26.0] – 2026-12-22

### Added

- The welcome card header shows the harness version next to the `HARNESS` badge instead of the tagline "Interactive Coding Agent" [7d3007c] (tests green, `renders_welcome_card_when_transcript_is_empty`, `./scripts/check.sh` all stages passed)

## [1.25.1] – 2026-12-22

### Changed

- The status footer shows the active reasoning effort as a muted suffix after the model name (`gpt-4o • high`) instead of a cyan `EFFORT:<level>` badge on the left, restoring the 1.23.0 layout [f2dd6e8] (tests green, `footer_is_compact_and_keeps_summary_with_shortcuts`, `./scripts/check.sh` all stages passed)

## [1.25.0] – 2026-12-22

### Added

- The status footer shows the active reasoning effort as a badge (`EFFORT:<level>`) after the execution-mode tag, so the per-model effort set through `/effort` is visible without opening the picker [de64057] (tests green, `footer_is_compact_and_keeps_summary_with_shortcuts`, `./scripts/check.sh` all stages passed)

## [1.24.0] – 2026-12-22

### Changed

- The TUI chrome is minimal: the top bar shows only a custom session title and the Vim mode, and hides itself when both are absent; the status footer keeps mode, context usage, and model, plus goal/job badges only while a goal or background job runs, and drops working directory, branch, token breakdown, cost, debug, effort, and MLX markers; the input box drops character and token estimates and keeps the `Ln x/y` indicator [11d7900] (tests green, `topbar_shows_only_custom_title_and_vim_mode`, `footer_is_compact_and_keeps_summary_with_shortcuts`, `input_meta_omits_character_and_token_estimates`, `./scripts/check.sh` all stages passed)

## [1.24.0] – 2026-12-22

## [1.23.0] – 2026-12-21

### Added

- Reasoning effort selection now stores explicit effort, explicit server default, or no preference independently for each model. `/effort`, the effort picker, and both model-switch paths use the active model's value; saved preferences reload at startup and an explicit `--reasoning-effort` override wins for the initial model [a278e31] (tests green, `reasoning_effort_follows_the_active_model`, `seeds_reasoning_effort_preferences_by_model`, `effort_selection_survives_model_switches_and_persists_per_model`, `./scripts/check.sh` all stages passed)

## [1.22.0] – 2026-12-21

### Changed

- The crate is split into a workspace: `harness-agent` (frontend-free agent runtime: LLM clients, tools, sessions, headless drivers) and `harness-tui` (ratatui frontend plus the `harness` binary), so other frontends can link the core; `scripts/check-rules.sh` now enforces the boundary on `crates/harness-agent` and semver-checks excludes the new unpublished `harness-tui` [4ac655f] (tests green, `./scripts/check.sh` all stages passed)

### Added

- Skill frontmatter supports `disable-model-invocation: true`; disabled skills stay available through explicit `/skills` but are omitted from model metadata and cannot be loaded through the new `skill` tool. Eligible skills load by exact ID through `skill`, with read-only Plan Mode access [4d0996b] (tests green, `skill_tool_loads_advertised_skill_in_plan_mode`, `skill_tool_rejects_disabled_unknown_and_non_exact_ids`, `model_prompt_filters_disabled_and_lookup_requires_exact_id`, `./scripts/check.sh` all stages passed)
- Failed SCIP indexer runs save the indexer's full stdout/stderr to a sibling error log (`rust.scip.error.log` beside `rust.scip`, or beside the `--out` path); the report text and `--json` (`errorLog`) point at it, and a fresh success removes a stale log [4bcb0ed] (tests green, `failing_mock_cleans_tmp_and_keeps_cached_index`, `builtin_mock_indexer_writes_valid_cache_index_atomically`)

## [1.20.1] – 2026-12-21

### Fixed

- Tool results whose JSON nests deeper than 32 levels are reframed into a string envelope before the next LLM request. Some providers (Google via LiteLLM) expand tool-message JSON into protobuf `Struct`s, where deep nesting trips their recursion limit and fails every request with `400 INVALID_ARGUMENT`, permanently bricking the session [a160eed] (tests green, `reframes_only_deep_json`, `reframe_is_idempotent`, `deep_tool_json_in_restored_history_is_reframed_on_next_turn`)
- A provider `400` response now drops the trailing tool round and the user message that opened it, so the next prompt resends a shorter history instead of wedging the session; the error message names the dropped count [a160eed] (tests green, `bad_request_400_drops_poisoned_tail_and_recovers`)
- Aborted turns log the error once instead of twice; `run_turn_inner` emits the `Error` event and `run_turn` no longer re-sends it [a160eed] (tests green, `bad_request_400_drops_poisoned_tail_and_recovers`)

## [1.20.0] – 2026-12-21

### Added

- Streamable HTTP modern-era integration coverage with a mock `HttpTransport`: probe skips `initialize` and envelopes requests with `_meta`, `-32022` version negotiation, `x-mcp-header` schema validation drops invalid tools, session recovery re-initializes after 404, MRTR form rounds complete over HTTP, and legacy servers fall back to the initialize handshake [ea527bf] (tests green, `http_modern_probe_skips_initialize_and_envelopes_requests`, `http_modern_negotiates_supported_version_from_rejection`, `http_modern_drops_tools_with_invalid_x_mcp_header`, `http_session_recovery_reinitializes_after_404`, `http_mrtr_round_completes_over_http`, `http_legacy_server_falls_back_to_initialize_handshake`)
- Price and context-window tables carry a last-reviewed date (`TABLE_LAST_REVIEWED`, `CONTEXT_TABLE_LAST_REVIEWED`) with staleness tests that fail after 180 days, plus a refresh runbook in `docs/model-tables.md` covering cadence, procedure, and what the tests cannot detect [c997ea2] (tests green, `pricing_table_has_recent_review_date`, `context_table_has_recent_review_date`)
- `docs/mcp-gaps.md` rewritten to match implemented code: modern-era envelope, era detection, version negotiation, MRTR, elicitation, resources/prompts, and progress tokens are implemented; remaining gaps are `-32021` capability handling, HTTP progress/cancel, resource subscriptions, and tasks [ea527bf] (docs only)

### Changed

- Guardrail risk classification walks the Tree-sitter AST for bash and Python instead of relying only on substring checks; compound commands (`bash -c 'rm -rf /tmp/x'`, `xargs rm`, `eval`), dynamic Python execution (`eval`, `exec`, `getattr`, non-literal `subprocess` arguments), and aliased `shutil` imports are flagged, while analyzable workspace-safe commands stay exempt; the substring heuristics remain as a conservative backstop for unparseable or dynamic input [5b5ca00] (tests green, `flags_compound_command_bypasses`, `flags_dynamic_python_execution`, `keeps_analyzable_python_shell_calls_safe`)
- Compaction token estimates recalibrated against tiktoken `o200k_base` on a 60-fragment agent-history corpus: dense content (code, JSON, logs) moves from 3.5 to 2.5 chars/token and prose from 4.0 to 5.5, with per-message overhead raised to 8; the previous constants underestimated dense content by ~33%, which could overflow the context window before compaction triggered [952d93c] (tests green, `token_estimates_stay_within_calibrated_error_bands`)
- `git reset --hard` and `git clean -f` are now classified HighRisk because they silently discard uncommitted or untracked work; the previous Safe classification is removed with its tests [5b5ca00] (tests green, `flags_git_history_destruction`)
- `src/tool/python.rs` and `src/tool/subprocess.rs` replace their five non-test `expect()` calls with contextual `anyhow` errors; the unwrap/expect ratchet in `scripts/check-rules.sh` drops from 484 to 479 (tests green, `tool::` suite, clippy clean)

### Fixed

- HTTP MCP servers detected as modern-era now publish the negotiated protocol version via `protocol_version()`; before this, only the stdio modern path and the legacy HTTP handshake wrote the slot [ea527bf] (tests green, `http_modern_probe_skips_initialize_and_envelopes_requests`)

## [1.19.0] – 2026-12-20

### Fixed

- After a `/skills` invocation, pressing Up no longer jumps to a stale history entry; the navigation index resets when the invocation is pushed to history [bca073e] (tests green, `skills_command_push_resets_history_index`)
- Typing JSON into a form elicitation and pressing Enter submits the parsed value in one step; the input modal handler owns this path and the unreachable duplicate branch in `dispatch_user_prompt` is removed [e168972] (tests green, `form_elicitation_enter_submits_typed_json`)
- Rendering the approval or help modal on a very small terminal no longer panics with "Scrollbar area is empty"; vertical scrollbars skip empty areas and the transcript scrollbar uses the same guard [5a4e4b9] (tests green, `renders_overlays_at_extreme_terminal_sizes_without_panic`, `renders_transcript_scrollbar_at_extreme_terminal_sizes_without_panic`)

### Added

- Auto-apply summary-only filtering to `cargo nextest run`, `npm test`, and `npm run test`: output is hidden on success and kept in full on failure; `HARNESS_RAW=1` opts out [f6ea588] (tests green, `summary_only_filter_pass_hides_output_and_fail_keeps_full_output`, `command_filter_matching_and_raw_opt_out`)
- Auto-filter coverage extends to `npx vitest`, `npx jest`, and `npx rspec`; `harness run` components without an explicit filter now fall back to builtin matching on their resolved command instead of emitting unfiltered output [2601b87] (tests green, `harness_run_component_with_default_filter_still_filters_known_test_commands`, `command_filter_matching_and_raw_opt_out`)

## [1.18.0] – 2026-12-20

### Added

- MCP servers can send `notifications/tools/list_changed`; the manager re-lists tools lazily on the next tool lookup or call and rebuilds the tool index instead of serving a stale tool set [2ca1c43] (tests green, `tools_list_changed_notification_reindexes_tool_set`)
- MCP clients fetch `prompts/list` at connect time (paginated, best-effort) and add a `## MCP Prompts` section to the system prompt; `read_prompt` returns raw prompt messages from `prompts/get` with trust and connection guards [2ca1c43] (tests green, `prompts_are_cached_at_startup_readable_and_surfaced_as_prompt_context`, `prompt_list_errors_do_not_break_startup`)
- MCP clients fetch `resources/list` at connect time (stdio and HTTP, paginated, best-effort) and add a `## MCP Resources` section to the system prompt; `read_resource` returns concatenated text content capped at 32 items / 16 KiB with UTF-8-safe truncation [b840989] (tests green, `resources_are_cached_at_startup_readable_and_surfaced_as_prompt_context`)
- MCP tool calls follow the MRTR loop: a modern server can return `resultType: "input_required"` with form or url input requests; the TUI shows an elicitation modal (JSON input for forms, approve/cancel for urls), replies are retried with echoed `requestState`, and headless mode auto-declines [04c78b4] (tests green, `mrtr_form_round_accepts_and_retries_with_new_id_and_state`, `mrtr_url_consent_accept_and_cancel`, `mrtr_unknown_resulttype_deprecated_request_and_round_cap`)
- MCP clients attach a `progressToken` to every modern-era stdio request and log `notifications/progress` (progress, total, percent) to the debug log; unknown tokens are logged as unknown [04c78b4] (tests green, `progress_notification_does_not_break_response_routing`)
- MCP clients detect the modern (2026-07-28) protocol era per server: stdio probes `server/discover` before `initialize` and falls back to legacy initialize on timeout or unrecognized errors; HTTP probes with a modern `tools/list` and reads `-32022` rejection bodies; modern-era servers get per-request `_meta` envelopes with protocolVersion, clientInfo, and clientCapabilities instead of an initialize handshake [d30fc9c] (tests green, `stdio_probe_detects_modern_server_and_skips_initialize`, `stdio_probe_negotiates_version_from_error_data`, `stdio_probe_times_out_and_falls_back_to_initialize`)
- `docs/mcp-gaps.md` audits `src/mcp/` against the MCP `2025-06-18` schema and lists missing server features (resources, prompts, elicitation, sampling, roots, logging, completion) and protocol hygiene items, with a recommended build order [dabbf61]

### Fixed

- MCP trust and credential stores perform file I/O on blocking-pool threads instead of the async runtime; server shutdown sends SIGKILL to the process group with a direct signal instead of spawning `kill(1)` [4d9305b] (tests green, `credential_store_roundtrip_permissions_corruption_and_login_locks`)
- MCP stdio and HTTP clients now negotiate the protocol version with the server and expose the adopted version in reports and logs instead of sending a hard-coded one; config loading fails on unset `${VAR}` placeholders and missing `HOME` instead of silently expanding to empty strings or writing credentials into the workdir [38dd35a] (tests green, `adopts_server_announced_protocol_version`)
- Snapshot git commands retry once on transient spawn or timeout failures, and checkpoint failures are logged to the debug log instead of silently dropping the checkpoint [3034b95] (tests green)

## [1.17.0] – 2026-12-19

### Changed

- check-rules.sh freezes the `#[allow/expect]` suppression count (17); any new suppression fails the gate [1ad1032]
- Base prompt gains an Engineering Rules section: prove it works against the real artifact, fix root causes, attack the premise, test behavior not implementation, sequence verifiable units, redesign from first principles [30cefae]
- AGENTS.md gains Working Rules: never block on the human, explain the number, boundary discipline, separate before serializing [30cefae]
- New `verify` project component runs the full `./scripts/check.sh` gate; AGENTS.md now requires each repo to document build, run, and the key proof predicate [84c9a7d]
- CHANGELOG convention now requires each entry to name the check that proves it; `scripts/check.sh` gained a `changelog` stage that fails on uncommitted CHANGELOG edits [a0f526b]
- UNSLOP output style rules added to AGENTS.md for commit messages and changelog entries [fc20248]
- `--goal` runs now instruct the agent to keep a work trail and print it at the end of headless runs [a0f526b] (tests green)
- Add TODO-pstack-adoption.md tracking the pstack principles adoption checklist [30cefae]

## [1.16.0] – 2026-12-19

### Added

- Redesigned lifecycle hooks: `SessionStart`, `PreToolUse`, `PostToolUse`, and `Stop` events replace `pre_bash`/`post_bash`/`post_turn`; hooks now match all tools (bash, `execute_code`, MCP) via `tool_name` in the stdin JSON event [#c000870]

### Changed

- Hooks use two-level exit semantics: only exit code 2 blocks a `PreToolUse` hook (stderr/stdout becomes the reason sent to the model); any other non-zero exit, timeout, or spawn failure is a warning logged to the debug log and never blocks. The old rule of blocking on any non-zero exit is gone [#c000870]

## [1.15.0] – 2026-12-19

### Added

- `!` prefix runs a local shell command in the TUI; successful output is injected into the agent's context (blocked while busy or in Plan Mode) [#b385ab1]

## [1.14.0] – 2026-12-18

### Added

- Compaction now keeps the last two tool-call groups verbatim instead of summarizing them, so recent tool results survive compaction intact [#c8f5a7e]
- `/stats` now shows a context-usage breakdown: estimated tokens for the system prompt, tool definitions, and message history [#104105b]

### Fixed

- Proactive compaction no longer triggers from stale token usage recorded before a model switch to a different context window [#41940c1]

### Changed

- Token estimates now use 3.5 chars/token for dense content (fenced code, tool output, tool calls) and 4.0 for prose, improving compaction-trigger accuracy [#a07fc5d]
- The compaction summary request now re-sends the exact conversation prefix (with the kept tail) so providers with prompt caching can reuse the cached prefix [#ea831a8]

## [1.13.0] – 2026-12-18

### Fixed

- Job tests no longer flake under load: the spawn/kill test shell ignores TERM so a group-kill race cannot settle the job before the assertion, and the wait test uses a longer-lived job [#3a03083]
- Test-suite flakes fixed: PATH/HOME-mutating tests now share a lock with test subprocess spawns, hooks and snapshots tests use time-based unique temp dirs, and the code-test chmod failure and snapshots diff failure now panic with the underlying cause [#aafef59]
- Progress-update prompt section now starts the body on its own line; the heading no longer runs into the first sentence [#5936cb4]
- SCIP name matching now strips descriptor suffixes (`(...)` and trailing `#`) that rust-analyzer emits on type symbols, so bare-name `def`/`refs` lookups resolve via SCIP instead of falling back to Tree-sitter [#2e3c43a]

### Added

- Base system prompt now opens with a "lazy staff engineer" persona block (find the shortcut, keep it minimal, no safety shortcuts, skip the fluff) [#490e574]
- System-prompt `# Code Navigation` section now instructs the agent to run `harness code refs` on touched symbols before editing, so changes account for callers, implementors, and importers [#11619e7]
- SCIP code intelligence eval (`evals/scip/`) runs the `code` CLI against a fixture workspace indexed with rust-analyzer and gates both release scripts on all cases passing [#0479ef7]

## [1.12.0] – 2026-12-18

### Changed

- The TUI no longer prints background job completion lines in the transcript; the footer job badge still updates and headless output is unchanged [#37a3d97]

## [1.11.0] – 2026-12-18

### Fixed

- `SnapshotStore::finish_turn` now reports whether the end-of-turn commit was recorded; the undo tests assert it instead of silently tolerating a missing snapshot under load [#62ba55f]

### Added

- Filtered tool output now saves a raw log and appends a `[full output: <path>]` line whenever a clean pass summary would be uninformative (cargo-test with no result line, clean rustc/pytest/go-test runs with no parseable summary), and cargo-test failures without structured failure blocks inline the full raw output instead of dropping it [#62ba55f]
- README documents the `HARNESS_RAW=1` / `harness run --raw` escape hatch for disabling output filtering [#62ba55f]

- `harness code index --incremental` skips indexers whose recorded sources are still fresh per the SCIP manifest, reported as `skipped (sources unchanged)`; runs without the flag keep the full-run behavior [#1a716fe]
- `h.code.index(incremental=True)` mirrors the CLI flag in the Python code namespace [#1a716fe]
- TUI: `/code index --incremental` passes the flag through, and background auto-index is gated on manifest freshness with an optional `--scip-auto-interval` (or `HARNESS_SCIP_AUTO_INTERVAL`) re-check interval [#a2b4a2c]

## [1.10.0] – 2026-12-18

### Added

- SCIP source manifest (`manifest.json` in the workspace cache dir) tracks per-indexer source files with mtime, size, and SHA-256 hash; workspace walks rehash only changed files, the manifest persists atomically and recovers from corruption, and `.harness/scip.json` gains a `skip_dirs` option. `harness code status` reports manifest state per indexer [#f4c0546]

### Fixed

- Flaky SCIP test races: the mock-indexer payload env var is now set through a dedicated helper instead of after the test wrapper had removed it, and all SCIP env mutations share one mutex [#f4c0546]

## [1.9.1] – 2026-12-18

### Fixed

- SCIP indexes from rust-analyzer and other spec-compliant indexers now decode: `SymbolInformation` field numbers were corrected (documentation=3, relationships=4, kind=5, display_name=6, signature_documentation=7 with nested text=5, enclosing_symbol=8), unknown length-delimited protobuf payloads are skipped opaquely instead of being re-parsed as nested messages, and symbol name matching tolerates SCIP ids without a `:` descriptor separator, so `def` and `refs` resolve through the SCIP backend [#6f27004]
- `harness code index` no longer panics with "Cannot start a runtime from within a runtime"; the headless code path awaits the indexer directly [#6f27004]

## [1.9.0] – 2026-12-18

### Added

- Automatic terminal background detection at TUI startup (OSC 11 query with DA1 sentinel, `COLORFGBG` fallback, defaulting to `dark`) so headings, code blocks, user messages, and tool bands render with matching dark or light tints out of the box, plus `/theme auto` to reset any saved theme override [#e5b8fe9]

### Fixed

- Code blocks in `Theme::Ansi` no longer draw solid foreground-colored `█`/`▀` bars when `code_bg` is `Color::Reset`, rendering dimmed `─` borders instead; tinted `dark`/`light` code headers now fill with seamless `code_bg` spaces and unlabeled fences use symmetric `▄`/`▀` half-block caps [#60ebf86]
- `Palette::is_band_bg` now rejects `Color::Reset`, and `extend_band_backgrounds` matches code cap rows by `palette.code_bg` so headings containing block glyphs still extend full-width backgrounds [#e5b8fe9] [#60ebf86]

## [1.8.0] – 2026-12-17

### Performance

- Versioned binary sidecar cache (`*.hcache`) for large SCIP index files (≥ 2 MiB) with string interning, SHA-256 integrity checks, and automatic invalidation on source changes; corruption, truncation, or version mismatches silently fall back to decoding the source index and rebuilding the cache [#b343fd4]

### Documentation

- README: new Code Intelligence section covering `harness code` subcommands, bundled Tree-sitter languages, optional SCIP indexing with `.harness/scip.json`, `harness code index`, the `/code` TUI command, and `HARNESS_SCIP_INDEX`, `HARNESS_NO_CODE_INTEL`, and `HARNESS_SCIP_AUTO` env vars [#b343fd4]

## [1.7.0] – 2026-12-17

### Added

- `h.code` Python REPL API over the `harness code` CLI (`status`, `map`, `outline`, `show`, `search`, `definition`, `references`, `implementations`, `check`, `index`) with a `CodeResult` facade exposing `.provenance`, `.stale_files`, `.items`, and `.summary()` [#4236a73]
- `/code` slash command (`status`, `map`, `outline`, `show`, `search`, `def`, `refs`, `impls`, `check`, `index`, `auto on|off`) with guarded async indexer runs, plus opt-in background SCIP auto-indexing via `--scip-auto`, `UserPrefs.scip_auto_index`, or `.harness/scip.json`, announced through the new `AgentEvent::CodeIndexFinished` event [#346c5ec]

## [1.6.0] – 2026-12-17

### Added

- Pluggable language-agnostic SCIP indexer runner: `harness code index` detects built-in indexers (rust-analyzer, scip-typescript, scip-python, scip-go, scip-java, scip-clang, scip-dotnet) and user-configured custom indexers, runs them sandboxed with a clamped timeout, and atomically caches validated `.scip` output under `~/.harness/cache/scip/`, with `--list-indexers`, missing-binary diagnostics, and stale-status awareness [#656bb2d]

## [1.5.0] – 2026-12-17

### Added

- Tiered code intelligence routing: `CodeWorkspace` tries SCIP first and falls back to Tree-sitter syntax queries with explicit `[scip]`, `[scip, stale]`, and `[syntax-only]` provenance, plus new `harness code` flags `--backend`, `--scip-index`, `--role`, and top-level `--no-code-intel`, and a stat-only `# Code Navigation` prompt section [#0e48770]

## [1.4.0] – 2026-12-17

### Added

- Pure-Rust SCIP `.scip` index support: a hand-written protobuf wire decoder, `.harness/scip.json` configuration with multi-index discovery and priority ordering, and a multi-index query engine (outlines, search, definitions, references with role filters, and implementation traversal) with per-document scoping of local symbols, UTF-8/16/32 position handling, and staleness detection [#c959c69]

## [1.3.0] – 2026-12-17

### Added

- `harness code` CLI subcommands (`status`, `map`, `outline`, `show`, `search`, `def`, `refs`, `impls`, `check`) with text and JSON output, and a Plan Mode read-only allowlist for the code intelligence actions [#5289eb4]

## [1.2.0] – 2026-12-17

### Added

- Workspace navigation: `.gitignore`-aware file enumeration, ranked repo map, definition search, cross-file reference lookup, and bidirectional structural impl/inheritance queries across all bundled grammars [36eb178]

## [1.1.0] – 2026-12-17

### Added

- Tree-sitter code intelligence core: `src/code` module with single-file outlines, exact AST symbol slices, syntax diagnostics, and formatters for 12 bundled grammars (Rust, TypeScript, TSX, JavaScript, Python, Go, C, C++, Java, C#, Ruby, Bash) [#da64487]

## [1.0.0] – 2026-12-17

### Changed

- Breaking: goal mode now reports completion via a `[!SUMMARY]` callout line instead of the `<GOAL_COMPLETE>` XML-style tag; the legacy tag is still accepted as a fallback, and transcripts and headless output show the summary without the raw marker [#43dd3e1]

## [0.37.0] – 2026-12-17

### Added

- Autolinks (`<https://...>`, `<user@example.com>`) now render with icons and concealed angle brackets, and footnote references (`[^1]`, `[^note]`) render with a `󰯔` icon and Unicode superscript conversion [#bc90ba5]

## [0.36.0] – 2026-12-17

### Added

- Pipe tables now wrap wide cell contents across multiple lines instead of truncating, and header borders (top border, header pipes, delimiter row) use a distinct highlight from body borders [#20831a1]

## [0.35.0] – 2026-12-17

### Added

- Heading icons are now left-padded by heading level to match render-markdown.nvim overlay icon indentation [#ab51fe6]

## [0.34.0] – 2026-12-17

### Added

- Markdown callouts aligned with render-markdown.nvim: new `[!HINT]` and `[!ATTENTION]` kinds, individual default titles for aliases (`Summary`, `Tldr`, `Check`, `Done`, `Help`, `Faq`, `Fail`, `Missing`, `Error`, `Cite`), and tone fixes for Tip, Important, Abstract/Summary/Tldr, and Example; quote bars now use `▋` [#ef2bd3f]
- Markdown rendering aligned further with render-markdown.nvim: code block header lines fill with `█` and preserve `language_info`, `diff` blocks keep borders without background fill, nested quote highlights cycle through 6 levels, Setext headings accept 1+ underline characters, and ordered lists support `1)` parenthesis markers [#7cb9108]

## [0.33.0] – 2026-12-17

### Added

- Pressing `Esc` twice cancels the running turn the same way `Ctrl+C` does; the first `Esc` shows a "Press Esc again to cancel" hint while a turn is active [#bb3a0cd]

## [0.32.0] – 2026-12-17

### Added

- `Cmd+C` copies the current mouse selection from the transcript (same behavior as `Ctrl+Y` with an active selection) [#03ab9a7]

## [0.31.0] – 2026-12-17

### Added

- Exiting the TUI now prints the resume command for the active session (`harness --resume <id>`) when the session has conversation history [#40c448d]

## [0.30.0] – 2026-12-17

### Added

- Resume session list rows now show only session id, date, and title (UTC date replaces relative age, message count, and model) [#097a382]

## [0.29.1] – 2026-12-17

### Fixed

- Pressing `Enter` no longer freezes the TUI in Perforce or large non-git workspaces: shadow-git snapshots are skipped automatically for Perforce/large non-git trees, snapshot `git` commands have a 5s timeout with child cleanup, and turn checkpoints run off the UI thread [#19e6096]
- Background session title generation no longer holds the `Agent` mutex across network requests, preventing subsequent turns from blocking on Enter [#19e6096]

## [0.29.0] – 2026-12-17

### Added

- `/theme [ansi|dark|light]` slash command with persistent theme preference in `PrefsStore`, and `/yolo [on|off]` command for explicit YOLO mode opt-in [#958a63c] [#b434049]
- Headless `--json` NDJSON event streaming, non-TTY fail-fast approval policy, approval timeout enforcement, and clean `SIGINT` checkpointing (exit 130) [#1dda65b]
- `harness sessions list|rename|delete` subcommand, global `--workdir`/`--debug`/`--debug-log` flags, and grouped `--help` sections [#1dda65b]
- `/jobs log <id>` in the TUI, `/diff <turns> [path]` multi-turn diffing with diff highlighting, active session title in the topbar, and automatic debug log retention in `~/.harness/logs/` [#1dda65b]
- `CONTRIBUTING.md` documenting the verification gate, MSRV pin, `ui -> tui` budget, unwrap/expect ratchet, and `allow(dead_code)` ban [#4e68f9f]

### Fixed

- Slash commands with optional arguments (`/model`, `/effort`, `/resume`, `/history`, `/skills`), aliases (`/exec`, `/exit`), and unknown `/cmd` inputs now route properly instead of being sent as chat prompts [#958a63c]
- `@` file-mention autocomplete now preserves selection across `Up`/`Down`/`Tab`/`Enter`, stops hijacking `Space` when unmatched, and supports `Esc` dismissal [#958a63c]
- `Ctrl+A` no longer escalates into YOLO mode; high-risk approval modals require explicit `y` (blocking `Enter`) and accept uppercase keys and `Ctrl+C` to decline [#958a63c]
- Startup update check shows a non-blocking toast instead of hijacking focus with a modal, and post-upgrade `self_relaunch()` now runs cleanly after releasing the terminal [#958a63c]
- `--help` hides live environment variable values (preventing `OPENAI_API_KEY` leaks), `--no-agents-md` now disables `AGENTS.md` loading, and undocumented CLI flags now have help text [#60cd916]
- `--verify` now runs shell commands via `bash` (matching `README.md`), `harness jobs` validates actions/ids with exit code 2, missing API keys fast-fail with a remediation hint, and headless checkpoints update one session with the resolved model and workdir [#60cd916]
- Fixed 5–12 line tool outputs being silently hidden, expanded `execute_code` prompt prefix (`>>> `), inverted Vim `j`/`k` scrolling and `dd`/`gg`/`0`/`$` motions, Unicode display-width cursor/toast math, input history draft preservation, idle `Ctrl+C`, `?` with Shift, modal footers and mouse wheel scrolling, async `/model` fetching, skill list width math, MCP startup config warnings, welcome card trust status, and light-terminal contrast in the default `ansi` theme [#b434049]
- Fixed `--continue` silently resuming sessions from unrelated workdirs, background session title generation being overwritten on the next turn, `/new` and `/clear` cost/dirty tracking, `/plan`/`/execute`/`/goal`/`/skills` turn checkpointing, UTC timestamp labels, and narrow-terminal layout polish [#1dda65b]
- Synced `?` keybinding cheat sheet with `SLASH_COMMANDS` and Vim bindings, added `@`/`?` to the welcome card, and updated `README.md` development instructions [#4e68f9f]

## [0.28.0] – 2026-12-17

### Changed

- Split the agent god module into atomic components: `events`, `mode`, `pairing`, `goal`, and `turn` modules; `run_turn`/`run_goal` are now free functions and `repair_tool_pairing` is a pure, unit-tested function [#c1c734f]
- Split the MCP client into `lifecycle` and `calls` modules and folded the HTTP session/retry logic into the lifecycle impl; removed the empty `http_transport` module [#a2d972d]
- Extracted input rendering from `ui/mod.rs` into a dedicated `ui/input` module [#b5b60d0]
- Reduced `tui/events` to a thin key/mouse dispatcher with focused handler modules (cancel, pickers, rename, completions, main key) [#e4b3bc2]
- Split `config` into `cli`, `prompt`, and `tests` modules with a facade re-exporting the public API [#b49eb27]
- Unified the mixed file/directory module convention across the crate [#c6c41a2]

### Added

- `scripts/check-rules.sh`: markdown/theme/osc/herdr may not import `crate::tui`; `src/ui` imports of `crate::tui` are frozen at the current count so no new ui -> tui coupling can be added [#ebabe1b]

## [0.27.0] – 2026-12-16

### Added

- Help overlay with keybinding list (`?` opens it, scroll with j/k/PgUp/PgDn/Home/End) [#582ca5f]
- Input box shows char count and token estimate; estimate turns yellow above 2000 tokens [#582ca5f]
- Streaming status line shows live tok/s rate [#582ca5f]
- Toast notifications stack bottom-up (up to 4) instead of replacing each other [#582ca5f]
- Fenced code blocks in the input box get language-aware syntax highlighting [#582ca5f]

### Changed

- Per-item expand/collapse is now a two-state override (expanded/collapsed) against the global default; hint text updated [#582ca5f]
- Sidebar width adapts to terminal size: 28 columns below 110, 36 columns at or above [#582ca5f]
- Preview truncation uses display width, so wide CJK characters no longer overflow [#582ca5f]
- Dark theme `user_bg` uses a darker blue-gray for better contrast [#582ca5f]
- Terminal resize keeps a near-bottom manual scroll pinned to the bottom [#582ca5f]

## [0.26.0] – 2026-12-16

### Added

- Library target (`src/lib.rs`) split from the binary; `cargo semver-checks` now runs against the public API [#7d301f0]
- Property-based tests (proptest) for output truncation, ANSI sanitization, SSE stream reassembly, malformed chunks, and UTF-8 boundaries [#7d301f0]
- `cargo deny` stage (`./scripts/check.sh --stage deny`) checking advisories, licenses, bans, and sources [#7d301f0]
- MSRV enforcement: `rust-version = "1.90"` with a pinned `rust-toolchain.toml` and a CI job that builds on the MSRV [#7d301f0]
- Unwrap/expect count ratchet in `scripts/check-rules.sh` (budget 481, ratchets down only) [#7d301f0]

### Changed

- Stricter clippy lints denied workspace-wide: `unwrap_used`, `expect_used`, `todo`, `unimplemented` (test modules and proptests allow `unwrap`/`expect`) [#7d301f0]
- `#![forbid(unsafe_code)]` enforced at the library crate root [#7d301f0]
- CI installs `cargo-deny` and `cargo-semver-checks` and runs the new deny/MSRV jobs [#7d301f0]

## [0.25.0] – 2026-12-16

### Changed

- Verification gate unified in `scripts/check.sh`; git hooks and CI call it instead of duplicating command lists [#a411421]
- `check-rules.sh` now covers all of `src/`: UI-dependency and print bans use an allowlist of UI modules, so new non-UI modules are checked automatically; the `dead_code` exception is removed [#a411421]
- `release.sh` rejects CHANGELOG `[#hash]` references that predate the last release tag [#a411421]
- `AGENTS.md` rewritten in ASD-STE100 style with an Enforcement section [#a411421]

### Added

- `cargo semver-checks` stage in the verification gate and CI (skipped while the crate is binary-only) [#a411421]

## [0.24.1] – 2026-12-16

### Fixed

- MCP SSE frame parsing no longer corrupts multi-byte UTF-8 characters split across network chunks [#f5394b2]
- MCP tool-output truncation no longer cuts a multi-byte UTF-8 character at the byte limit [#f5394b2]
- Herdr state reporting worker no longer holds a mutex across await points and cannot panic-poison [#cca9ea8]
- Config tests no longer race on the `HOME` environment variable; the global `AGENTS.md` path is injected instead [#0e0926f]

### Changed

- Tool-schema token estimation now walks JSON recursively instead of stringifying every schema [#0fd17ee]
- Shared helpers removed duplication: `floor_char_boundary` for UTF-8-safe truncation, popup layout for TUI overlays, and `rect_contains` for mouse hit tests [#5d4dc90] [#85da443]
- Large modules split into focused files: MCP client (stdio/HTTP transport/types/OAuth discovery), agent turn loop (LLM round and tool-call phases), Herdr (resume/reporter), background jobs (meta/log/registry), and TUI events and state (mouse, vim keys, app struct/impl, git branch) [#f5394b2] [#2bfb323] [#8926dd5] [#194ba7d] [#992531c] [#d0f9c8a]
- Plan mode now degrades gracefully in UI labels instead of relying on unreachable branches [#85da443]

## [0.24.0] – 2026-12-16

### Added

- Global `~/.harness/AGENTS.md` is appended to the system prompt (before the project-level `AGENTS.md`); skip with `--no-agents-md` [#83208e6]

## [0.23.3] – 2026-12-16

### Changed

- Clarified the search rule: always use `rg`; use `grep` only when `rg` is unavailable [#f7e47a8]

## [0.23.2] – 2026-12-16

### Changed

- Default system prompt now requires `rg` (ripgrep) for codebase search; the `grep` fallback rule was removed [#e35786c]

## [0.23.1] – 2026-12-16

### Fixed

- File-reference popup: `@` mention candidates now appear while typing instead of only after pressing Tab or arrow keys [#9cac9ed]

## [0.23.0] – 2026-12-16

### Added

- File references with `@`: typing `@` in the input opens a path autocomplete (prefix, subpath, and fuzzy matches, skipping `.git`, `target`, and other build dirs); Tab or Enter inserts the selected path, directories get a trailing slash, and email-like tokens are ignored [#d09a016]

## [0.22.0] – 2026-12-16

### Added

- YOLO mode: `--yolo` flag (or `HARNESS_YOLO=1`, or Ctrl+A cycle) runs without approval prompts or risk guardrails; the footer shows a red `(yolo)` tag [#666c7dd]
- Workspace-aware guardrails: destructive commands that only target the current workspace (`rm -rf ./build`, `git reset --hard`, `git clean -f`, `shutil.rmtree`) no longer prompt in Auto mode; system-level guards (`sudo`, `mkfs`/`dd`, sensitive paths, `git push --force`) still require approval [#666c7dd]

## [0.21.0] – 2026-12-16

### Added

- Turn-completion notification: after a turn longer than 30 s, harness rings the terminal bell or sends a system notification (macOS `osascript`), selected with `/notify bell|system|off` (persisted in `~/.harness/prefs.json`) [#6e88a61]

## [0.20.0] – 2026-12-16

### Added

- Session cost tracking: a USD price table (`src/pricing.rs`) estimates per-model cost from token usage and accumulates it for the session; the footer shows the running estimate next to token counts. Models without a known price are counted but not priced [#9ce641b]

## [0.19.0] – 2026-12-16

### Added

- User-configurable lifecycle hooks (`~/.harness/hooks.json`, never loaded from the working directory): `pre_bash` hooks can block a command with a non-zero exit (stderr/stdout becomes the refusal reason), `post_bash` and `post_turn` hooks are observational; each hook receives a JSON event on stdin with a 1–120 s timeout clamp [#6ff0f5e]

## [0.18.0] – 2026-12-16

### Added

- Per-turn working-directory snapshots with `/undo [turns]` and `/diff [path]`: every folder worked in gets a private git store under `~/.harness/snapshots/` that borrows the project's object store via alternates; the project's own git repository is never touched. `/undo` restores files changed by the last N turns to their pre-turn state and refuses when files were edited after the turn; `/diff` shows changes since the last checkpoint [#9f9b1ba]

## [0.17.0] – 2026-12-16

### Changed

- Raised the default interactive turn cap from 100 to 1000 tool rounds per turn

## [0.16.0] – 2026-12-16

### Added

- Turn counter badge in the top bar: the number of user turns in the current session is now visible at all times
- Vim-style navigation: `/vim` toggles normal/insert modes with motions (`h j k l 0 $ w b e`), `i a I A o O`, `x`, `dd`, and transcript scrolling (`j k gg G`); the choice persists across sessions

## [0.15.0] – 2026-12-15

### Added

- Structured compaction checkpoint: summaries now follow a fixed template (Goal, Constraints & Preferences, Progress, Key Decisions, Next Steps, Critical Context) with a "data, not instructions" guard so conversation content cannot hijack the summarizer [#9fbedf7]
- Bounded progress reminders: after several silent tool rounds the agent gets a one-shot nudge to update the user, riding existing requests instead of starting new ones (`--no-progress-updates` / `HARNESS_PROGRESS_UPDATES=0` to disable) [#f68ac3a]
- Per-model compaction overrides via repeatable `--compact-tokens-model MODEL=TOKENS` (e.g. small local models get a lower trigger point; `0` disables compaction for that model) [#f663e5a]
- LLM-generated session titles: after the first turn the model suggests a short title for unset or prompt-derived sessions; manual renames and generated titles are preserved (`title_source` tracking in session storage) [#d27bfbe]

## [0.14.0] – 2026-12-15

### Added

- Streamable HTTP MCP client transport (`url` in `mcp.json`) supporting `Mcp-Session-Id`, `application/json` and `text/event-stream` SSE responses, transparent HTTP `404` session re-initialization, `DELETE` session cleanup, static `Authorization` headers, and HTTPS/loopback-only URL downgrade protection
- OAuth 2.1 support for remote HTTP MCP servers: RFC 9728 Protected Resource Metadata & RFC 8414 Authorization Server discovery, issuer/resource validation, Dynamic Client Registration (plus optional static `oauth.client_id`), PKCE `S256`, loopback callback server, browser launch, SSH paste-redirect-URL fallback, proactive expiry refresh + reactive `401` refresh/retry, and atomic `0600` credential storage in `~/.harness/mcp-auth.json`
- `/mcp login <name>`, `/mcp logout <name>`, `/mcp callback <url>`, and `/mcp cancel` TUI commands (with automatic interception of pasted localhost redirect URLs and live tool-index reload), plus `harness mcp list|login|logout` CLI subcommands
- Welcome screen MCP status summary showing connected server/tool counts, servers needing sign-in, and startup failures
- One-time context budget warning when active tool schemas exceed 20% of the model's context window
- `tools/list` cursor pagination (`nextCursor`) and `stderr` tail diagnostics for failed or crashed MCP servers

### Changed

- Transcript tool bands now display MCP calls as `<server> · <tool>` with a summarized `key=value` argument preview
- MCP servers now start concurrently at boot, sanitize and deduplicate tool names to OpenAI's `[a-zA-Z0-9_-]{1,64}` limit, and merge `--mcp-config` on top of global/project `mcp.json` files

### Fixed

- Sensitive environment variables configured in `mcp.json` (e.g. `GITHUB_TOKEN`) are now passed to the MCP server while unrelated sensitive variables from the parent shell are scrubbed
- Resuming pre-`0.11.0` saved sessions no longer fails deserializing legacy `ToolKind` strings into `ToolRoute`
- MCP child servers now spawn in their own Unix process group so timeout/shutdown `kill -KILL -<pgid>` terminates the full server process tree, and JSON-RPC application errors no longer kill healthy MCP servers
- MCP tool outputs are now sanitized, truncated to `max_output_bytes`, and spilled to disk logs; `read_only` and `requires_approval` server flags are enforced in Plan and Auto modes; and MCP schemas are included in post-compaction token estimates
- Project `.harness/mcp.json` and `--mcp-config` server entries now require explicit trust before launch: they start in an `AwaitingTrust` state (no process spawn) and can be approved with `/mcp trust <name>` / `harness mcp trust <name>`; trust records in `~/.harness/mcp-trust.json` are fingerprinted (SHA-256 over the server entry), so any config edit invalidates approval; `/mcp untrust` / `harness mcp untrust` revoke it
- MCP wire-name allocation now searches an unbounded suffix space, so tool-name collisions can no longer silently shadow tools or emit duplicate names to the model API

## [0.13.0] – 2026-12-15

### Added

- Usage guidelines in the `bash` and `execute_code` tool definitions (prefer `rg` over `grep`, page large files with `sed -n` instead of `cat`, reuse stateful session variables) [#a51f2f3]

### Changed

- Truncation notices now include a continuation hint telling the model how to retrieve the omitted output [#a51f2f3]

## [0.12.0] – 2026-12-15

### Added

- Double clicking a tool band headline or tool output line in the transcript copies the referenced file path (resolved against the session workdir, with `~` and relative paths expanded) to the clipboard [#bfbd4f2]

## [0.11.0] – 2026-12-15

### Added

- MCP (Model Context Protocol) support: servers configured in `~/.harness/mcp.json` and `.harness/mcp.json` (or `--mcp-config` / `HARNESS_MCP_CONFIG`, `--mcp-servers` / `HARNESS_MCP`) start at boot over stdio with JSON-RPC 2.0, and their tools are exposed to the model as `mcp_<server>_<tool>` alongside `bash` and `execute_code` [#fa7faa4]
- `/mcp` slash command listing MCP servers, connection status, and available tools

## [0.10.0] – 2026-12-15

### Changed

- Raised the default per-turn tool round limit from 100 to 1,000 while a goal is active (`--goal` or `/goal`); `--max-turns` still overrides both defaults [#14f63f4]

## [0.9.1] – 2026-12-15

### Fixed

- `agents_md` flag was ignored when building the default system prompt, so `AGENTS.md` content could be included despite being disabled [#1791f8a]

### Changed

- Deduplicated SHA-256/base64 helpers into a shared `crypto` module and crypto-adjacent logic across `osc.rs` and `upgrade.rs` [#1791f8a]
- Split large TUI modules into focused submodules: `ui/overlays/`, `tui/events/`, `tui/commands/`, and `tui/state/` (selection and input editing), plus extracted `config/prompt.rs` and `headless.rs` [#1791f8a #19f84b0 #1778396 #bd0e02a]
- Deduplicated filter key handling across the session, model, and skill pickers [#822e0be]

### Removed

- Unused `BlockedKind::Question` and `BlockedKind::Auth` variants [#013d811]
- Stale `TODO.md` (its only item was completed) [#1791f8a]

## [0.9.0] – 2026-12-15

### Added

- `render-markdown.nvim`-style terminal Markdown rendering across committed messages, live streaming output, and the `/skills` detail modal: H1–H6 + Setext headings with icons and full-width tinted bands, shaded copy-friendly fenced code blocks with `▄`/`▀` thin caps and language badges, inline-code pills (including multi-backtick spans), GitHub & Obsidian callouts with multi-level blockquotes, depth-cycled list bullets, inline task checkboxes (`[ ]`, `[x]`, `[-]`, `[~]`, `[!]`), contextual link/image/WikiLink icons, full-width thematic breaks, and GFM tables with `━` alignment indicators and narrow-terminal width clamping [#c300d91]
- Configurable Markdown icon set (`--icons nerd|unicode`, `HARNESS_ICONS`, and live `/icons` slash command persisted in `~/.harness/prefs.json`) [#c300d91]

### Changed

- Expanded `Theme::Ansi`, `Theme::Dark`, and `Theme::Light` palettes with heading and code surface colors and refactored full-width band background rendering to preserve half-block caps, inline-code pills, and `Ctrl+F` search highlights [#c300d91]

## [0.8.0] – 2026-12-14

### Added

- Unlimited goal-mode turns (`max_turns = 0`) with an idle-goal guard that stops after 3 no-progress rounds
- Periodic `Checkpoint` events every 5 rounds in headless goal mode, saving conversation state for resume
- Rolling compaction summaries: each compaction merges the prior summary instead of dropping it
- Aged tool-output offload: large tool outputs older than the recent window spill to disk and keep a head/tail preview, letting compaction skip the LLM call when context fits after offload
- Shift+Enter inserts a newline in the input box (Kitty keyboard protocol), alongside Ctrl+J
- Terminal Program Status (`OSC 7501`) and Program Resume (`OSC 7577`) protocol support for Rex and compatible terminals
- Background jobs: the bash tool accepts `background: true` (detached process group, optional `job_timeout_secs`); job state is tracked with atomic JSON metadata and per-job log files under `$TMPDIR/harness-logs/jobs`
- `harness jobs list|log|wait|kill` CLI subcommands for inspecting and managing background jobs, including read-only Plan Mode support for `list` and `log`
- `/jobs` TUI slash command to list background jobs and kill them by id
- Active job count badge in the TUI status footer and a background badge on approval prompts for job spawns

### Changed

- Context token accounting now includes tool definition tokens and is recomputed after compaction and trimming
- Dangling tool-call repair scans the full message history and inserts synthetic cancellation responses
- Background job spawns require risk classification and user approval outside auto mode; declined spawns report back to the model
- Doom-loop guardrail now skips repeated `harness jobs log <id>` polls while the job log keeps growing, so waiting on long jobs no longer trips the guard

## [0.7.0] – 2026-12-14

### Added

- Multi-line user input: Ctrl+J inserts a newline, multi-line paste is kept intact, and Enter only sends when the line is a complete slash command

## [0.6.1] – 2026-12-13

### Fixed

- Always show reason when turn aborts (max turns, user cancel, etc.) [a9e0252]

## [0.6.0] – 2026-12-13

### Added

- Per-user and per-project skills support (`/skills` modal picker, XML invocation, zero system-prompt overhead) [#skills]

## [0.5.0] – 2026-12-13

### Added

- Show harness version in topbar [#3ae9d70]

### Changed

- Update AGENTS.md Release section to match current script behavior [#7e6a02f]

## [0.4.1] – 2026-12-13

### Changed

- Move release.sh into scripts/ and add local_release.sh [#5f7d26f]

## [0.4.0] – 2026-12-13

### Added

- `/upgrade` slash command to check for newer harness versions [#746e182]

## [0.3.1] – 2026-12-13

### Changed

- Move general behavioral rules from AGENTS.md into the system prompt; added auto-trigger for Release workflow [#ae8cf0d]

## [0.3.0] – 2026-12-13

### Added

- `/history` slash command to display recent user input history [#13e299f]

## [0.2.0] – 2026-12-13

### Added
- `harness upgrade` subcommand with SHA-256 checksum verification, atomic binary replacement, and 24-hour background startup update check [#74c3799]
- Clickable OSC 8 terminal hyperlinks for markdown links [#510176e]
- `README.md` with `curl` installation instructions [#891f9d9]

### Fixed
- Grant `contents: write` permission to `create-release` GitHub Actions job [#c9bd0c8]

## [0.1.0] – 2026-12-13

### Added
- `.env.example` with harness-specific environment variables [#14d1406]

### Changed
- Standardized compaction prompts and raised default token limit [#88fa59f]

### Removed
- 468 trivial comments across 41 files [#58aa76c]
