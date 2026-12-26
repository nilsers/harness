# Harness TLA+ Formal Specifications

This directory contains 14 TLA+ specifications (`specs/*.tla`), their target TLC model configurations (`specs/*.cfg`), and 89 witness configurations (`specs/witnesses/*_Bug.cfg`) covering every suitable concurrent, stateful, and multi-actor protocol across all six crates of `harness`.

## Running the Model Checker

Run all 14 target specifications and all 89 witness checks with TLC:

```sh
./scripts/check-specs.sh --download
```

Or use an existing `tla2tools.jar` (or `tlc` on `PATH`):

```sh
TLA2TOOLS_JAR=/path/to/tla2tools.jar ./scripts/check-specs.sh
./scripts/check-specs.sh --targets-only
./scripts/check-specs.sh --witnesses-only
```

`scripts/check-specs.sh` enforces four gates:
1. **Isolated workspace execution:** Copies specs into `mktemp -d`, rewrites each cfg into the workspace with an explicit `CHECK_DEADLOCK TRUE`, passes `-cleanup -noGenerateSpecTE -metadir`, then asserts zero `specs/*_TTrace_*` files exist so the working tree stays clean.
2. **Sound target verification:** Runs every `specs/*.cfg` (`BugMode = "None"`) with explicit `CHECK_DEADLOCK TRUE` (never relying on TLC's default or the `-deadlock` flag) and asserts zero invariant, liveness, or deadlock violations.
3. **Action non-vacuity (`-coverage 1`):** Fails any target spec if any top-level `Next` action has 0 hits under `BugMode = "None"`.
4. **Exact witness matching:** Every `specs/witnesses/*_Bug.cfg` must declare `\* EXPECTED_VIOLATION: <Invariant|Temporal property> <Name>`. The runner fails if `TypeOK` is violated, if TLC reaches a deadlock, or if TLC violates a different property than declared.

## Specification Inventory & TLC Verification Results

Verified with `tla2tools.jar` (TLC 2026.12.24.201134) on OpenJDK 26 (`-workers auto`, N=1 deterministic exhaustive BFS per config; 0 states left on queue; total wall time 3m31s, dominated by `McpServerLifecycle` at 17.5M generated states):

| Spec | Modeled Crates / Modules | States Generated | Distinct States | Depth | Safety Invariants | Temporal Properties | Witnesses |
|---|---|---:|---:|---:|---:|---:|---:|
| [AgentTurnLifecycle.tla](AgentTurnLifecycle.tla) | `harness-agent` (`actor`, `turn`, `tools`, `loop_detector` abort wiring, `domain_log`, `rules/expectations`, `hooks` cancel boundary) | 859,708 | 214,140 | 39 | 5 | 1 | 6 |
| [ContextCompaction.tla](ContextCompaction.tla) | `harness-agent` (`compaction`, `turn`, `mod`) | 1,444 | 1,032 | 20 | 8 | 1 | 6 |
| [GoalLoopAndJobs.tla](GoalLoopAndJobs.tla) | `harness-agent` (`goal`, `tool/jobs/*`, `tools`), `harness` (`goal.rs`, `main.rs` exit paths) | 78,963 | 31,398 | 21 | 5 | 2 | 9 |
| [HerdrReporter.tla](HerdrReporter.tla) | `harness-agent` (`herdr/reporter.rs`) | 2,000 | 912 | 14 | 3 | 2 | 3 |
| [McpHttpOAuth.tla](McpHttpOAuth.tla) | `harness-mcp` (`lifecycle`, `oauth/{flow,store}`), `harness-tui` (`mcp_commands`, `misc_cmds`, `events/*`), `harness` (`cli.rs` login) | 4,439,633 | 603,232 | 27 | 10 | 2 | 8 |
| [McpServerLifecycle.tla](McpServerLifecycle.tla) | `harness-mcp` (`lifecycle`, `calls`, `lib`, `oauth/store`) | 17,500,363 | 3,642,901 | 42 | 8 | 3 | 9 |
| [McpStdioTransport.tla](McpStdioTransport.tla) | `harness-mcp` (`stdio`, `lifecycle`) | 118 | 56 | 9 | 3 | 1 | 6 |
| [ProviderStream.tla](ProviderStream.tla) | `harness-providers` (`lib`, `openai_compatible`), `harness-agent` (`turn` stream consumer) | 440 | 199 | 10 | 4 | 1 | 4 |
| [PythonWorkerIpc.tla](PythonWorkerIpc.tla) | `harness-agent` (`tool/python`, `tool/ipc`, `agent/ipc_host`, `agent/tools`, `agent/turn` tasks, `tasks/mod`) | 78,256 | 15,466 | 21 | 5 | 1 | 5 |
| [ScipIndexCache.tla](ScipIndexCache.tla) | `harness-code` (`scip/{indexer,manifest,cache,config}`, `lib`, `bin/harness-code-server`), `harness-agent` (`ipc_host` `CodeWorkspace`) | 41,217 | 9,360 | 21 | 6 | 2 | 7 |
| [SessionPersistence.tla](SessionPersistence.tla) | `harness-agent` (`session`, `domain_log` `OpenAiProjectionCache`), `harness-tui` (`events/{mod,rename}`, `state/ui_impl`) | 1,212 | 404 | 14 | 4 | 1 | 5 |
| [SnapshotStore.tla](SnapshotStore.tla) | `harness-agent` (`snapshots`, `actor`), `harness-tui` (`events/{mod,agent}`, `commands/{agent_cmds,session_cmds}`) | 268,297 | 94,880 | 28 | 4 | 1 | 7 |
| [SubprocessLifecycle.tla](SubprocessLifecycle.tla) | `harness-agent` (`tool/subprocess`, `agent/tools`, `agent/goal` & `components/runner` drop flags), `harness-code` (`process`, `files::run_captured`) | 74 | 35 | 8 | 3 | 1 | 4 |
| [TuiEventLoop.tla](TuiEventLoop.tla) | `harness-tui` (`tui/{mod,events/*,commands/*}`, `ui/mod` z-order, `state/ui_impl`, `upgrade`) | 66,163 | 13,644 | 19 | 8 | 2 | 10 |
| **Total** | **All 6 workspace crates** | **23,337,888** | **4,626,859** | — | **76** | **21** | **89** |

## Crate-by-Crate Coverage Matrix

### Modeled Subsystems
- **`crates/harness-agent`**:
  - Single-owner `AgentHandle` command queue (`RunTurn`/`Compact`/`ClearHistory`), OpenAI tool-call pairing, cancel unwind across streaming/approval/Plan Mode/compact, out-of-band `ExecutionMode` `watch` updates, and 2-rule `Expectations` FSM (`AgentTurnLifecycle`). Note: `LoopDetector` threshold/cycle arithmetic is verified in Rust unit tests while its abort-and-drain wiring is modeled in `AgentTurnLifecycle`.
  - Multi-round 4-tier context compaction, multi-tool `(AsstCall, Tool+)` grouping, `aged_limit` boundary, `context_tokens_stale`, `compaction_cooldown_until`, and runtime context-limit ratchet (`ContextCompaction`).
  - Background `JobRegistry` + disk `JobMeta` + monitor/kill/refresh races + `run_goal_with_images` loop (`GoalLoopAndJobs`).
  - Persistent Python REPL framing, multi-connection `HostIpcServer`, cancel-drop cleanup of `host_active_events` & `host_tasks_sync`, and dual-path `TaskStore` OCC (`PythonWorkerIpc`).
  - Sandboxed subprocess process-group teardown, dual-pipe (`stdout` + `stderr`) drain, `fwd_task` termination, and pipe-buffer deadlock avoidance (`SubprocessLifecycle`).
  - Shadow-git `SnapshotStore` async checkpoint/finish/undo concurrency, multi-turn conflict checks, and all-or-nothing rollback (`SnapshotStore`).
  - `SessionStore` concurrent `persist_session` / async title-gen / manual rename / delete RMW, unique temp staging, legacy `.json` cleanup, and `OpenAiProjectionCache` invalidation (`SessionPersistence`).
  - Async `HerdrReporter` `watch::channel` coalescing, single-flight worker, monotonic `SeqGenerator`, and abort-before-release (`HerdrReporter`). Note: liveness assumes the best-effort 1s `release-agent` CLI call succeeds under fairness.
- **`crates/harness-providers`**:
  - `Provider::stream` event contract, interleaved multi-tool `ToolCallArgsDelta` correlation, `StopReason` consistency, `CancelToken` promptness, and `OpenAiClient` `(model, reasoning_effort)` RwLock snapshot atomicity (`ProviderStream`).
- **`crates/harness-mcp`**:
  - `McpServer` concurrent connect/reconnect/kill serialization, `TrustStore` gating, PID-reuse safety, `self.state` lock discipline across MRTR elicitation, drop-then-relock generation checks, and `McpManager::ToolIndex` concurrent rebuilds (`McpServerLifecycle`).
  - HTTP 404 session recovery (`http_handshake`), `-32020` header recovery, multi-server `CredentialStore` persistence, proactive/reactive rotating OAuth 2.1 refresh, `sign_out` exclusion, and 4-way interactive OAuth sign-in (`McpHttpOAuth`).
  - Stdio NDJSON two-step write framing, `PendingMap` & `ProgressTokens` cleanup on reply/error/cancel, shared `read_loop` frame routing, and post-EOF wake (`McpStdioTransport`).
- **`crates/harness-code`**:
  - Incremental SCIP indexing, source manifest TOCTOU, multi-indexer manifest RMW, indexer pipe deadlock, cancel orphan teardown, PID-only temp collisions, 3-point sidecar `.hcache` TOCTOU, and `CodeWorkspace` reload (`ScipIndexCache`).
  - `process.rs` process-group teardown and `files.rs::run_captured` wait-before-drain pipe deadlock (`SubprocessLifecycle`).
- **`crates/harness-tui`**:
  - Event loop, generation-attributed `ActiveTask` completion, `queued_messages` draining on `TurnFinished` and Background cancel, multi-modal z-order vs. key-target priority coherence, `oneshot::Sender` preservation, `ElicitKind::Form` reachability, session-switch reset, `TitleSource::Manual` precedence, `ExecutionMode` epoch sync, and clean `self_relaunch` (`TuiEventLoop`).
  - `PendingMcpAuth` generation tracking & OAuth redirect-URL containment (`McpHttpOAuth`); `persist_session` vs. `maybe_generate_session_title` RMW (`SessionPersistence`); `SnapshotStore` triggers (`SnapshotStore`).
- **`crates/harness`**:
  - Headless `--goal` runner, interactive stdin approval vs. SIGINT, `goal_rx` vs. `actor.snapshot()` ordering, and MCP shutdown on all exit paths including `exit(2)` (`GoalLoopAndJobs`).
  - CLI `harness mcp login` single-shot paste interaction (`McpHttpOAuth`).

### Explicitly Excluded Modules (Not Suitable for TLA+)
These modules are pure deterministic computations, parsers, UI layout, unused prototypes, or static registries better verified via Rust types, `proptest`, and `ratatui::backend::TestBackend`:
- **`harness-agent`**: `config/*`, `theme.rs`, `icons.rs`, `pricing.rs`, `model_limits.rs`, `guardrails/*`, `policy.rs`, `plan.rs`, `goal.rs` (prompt builders & signal parser), `skills/*`, `components/{mod,filters,runner}.rs` (immutable registry & sequential DFS runner; `runner.rs` sets `kill_process_group_on_drop: true`, covered in `SubprocessLifecycle`), `hooks.rs` (sequential startup-configured subprocess hooks; cancel boundary noted in `AgentTurnLifecycle` and subprocess pipe/pgroup teardown covered in `SubprocessLifecycle`), `event_log.rs` (unused `EventSession` prototype not wired into production `Agent`; OpenAI tool-call pairing invariant is verified in `AgentTurnLifecycle`), `osc.rs` (synchronous escape deduplicator), `herdr/resume.rs`, `agent/progress.rs` (3-field counter), `agent/mode.rs`, `image.rs` (lock-free content-addressed SHA-256 blob store with unique `pid.seq` temp paths), `prefs.rs`, `registry.rs`.
- **`harness-providers`**: `sse.rs` (deterministic SSE fold; covered by `sse_proptest.rs`), `sanitize.rs`, `debug_log.rs`, `stub.rs`.
- **`harness-mcp`**: `config.rs`, `types.rs`, `inventory.rs`, `client/metadata.rs`, `client/protocol.rs`, `http.rs` (stateless wrapper & deterministic `SseFrameParser`), `oauth/discovery.rs`, `client/rmcp_client.rs` (unwired Phase 4 spike delegating to `rmcp`).
- **`harness-code`**: `treesitter/*` (stateless AST walks & `OnceLock` query table), `scip/{proto,model,query_helpers,query_workspace}.rs`, `scip/cache.rs` codec field serialization (e.g. `enclosing_range.end_line` round-trip belongs in a Rust codec round-trip test; concurrency TOCTOU/temp staging are modeled in `ScipIndexCache`), `files.rs` pure path-normalization helpers (`run_captured` is modeled in `SubprocessLifecycle`), `explore.rs`, `corpus.rs`, `dynamic_dispatch.rs`, `format.rs`, `model.rs`, `targets.rs`, `crypto.rs`, `browser.rs`.
- **`harness-tui`**: `ui/*` (pure frame rendering & prefix-sum cache; overlay z-order interaction with key dispatch is modeled in `TuiEventLoop`), `markdown/*`, `state/{reducer,input,gutter,git,url,selection}.rs`, `tui/events/{completions,mouse,vim}.rs`, `mention.rs`, `slash_commands.rs`, `theme.rs`, `tui/clipboard.rs`.
- **`harness`**: `parser.rs`, `jobs.rs`, `events.rs`, linear CLI argument dispatch in `main.rs` and `cli.rs`.

## Witness Catalog (89 Regression Witnesses)

Every witness config in `specs/witnesses/` declares an `EXPECTED_VIOLATION` header verified by `scripts/check-specs.sh`. All 87 previously live defects have been fixed in the Rust implementation with accompanying unit/integration tests; all 89 witnesses now act as regression guards protecting the verified Rust behavior and target specifications.

### Fixed-Defect Regression Witnesses (87)
- **`AgentTurnLifecycle` (6):**
  - `BgApproval_Bug` (`turn.rs:905-938`) -> `CancelEventuallyUnwinds`
  - `PlanExecCancel_Bug` (`turn.rs:689-709, 978-1002`) -> `CancelEventuallyUnwinds`
  - `CompactCancel_Bug` (`actor.rs:220-231`, `agent_cmds.rs:305-322`) -> `CancelEventuallyUnwinds`
  - `StaleSnapshot_Bug` (`turn.rs:1443` vs `actor.rs:184`) -> `FreshSnapshotOnFinish`
  - `StalePendingExp_Bug` (`rules/expectations.rs:212-235`) -> `ExpectationsSafety`
  - `ApproveAllPlan_Bug` (`turn.rs:1254`) -> `PlanModeBlocksMutation`
- **`ContextCompaction` (6):**
  - `Tier1Skipped_Bug` (`compaction.rs:804, 839`, `turn.rs:429`) -> `OverflowMutationNeverAborts`
  - `CacheAligned_Bug` (`compaction.rs:541-548`) -> `SummaryInputValid`
  - `CacheAlignedBloat_Bug` (`compaction.rs:534-553`) -> `ShrunkSummaryStrictlySmaller`
  - `DupSystem_Bug` (`compaction.rs:250-254, 885`) -> `HistoryAlwaysValid`
  - `AgedLimit_Bug` (`compaction.rs:555-568, 593-605`) -> `AgedLimitCoversOldTools`
  - `StaleTokens_Bug` (`agent/mod.rs:588`, `compaction.rs:724`) -> `NoStaleProactiveSuppression`
- **`GoalLoopAndJobs` (9):**
  - `StaleRegistry_Bug` (`tool/jobs/registry.rs:151`, `agent/tools.rs:584-585`) -> `DiskExit0NotClobbered`
  - `StaleNotifySpam_Bug` (`tool/jobs/registry.rs:151`, `agent/tools.rs:584-585`) -> `NotifyAtMostOnce`
  - `StaleLivelock_Bug` (`tool/jobs/registry.rs:151`, `agent/goal.rs:221`) -> `GoalEventuallyTerminates`
  - `KilledSerde_Bug` (`tool/jobs/meta.rs:16-21`) -> `ExternalKillPreserved`
  - `KillMonitorRace_Bug` (`tool/jobs/job_log.rs:88-99`, `registry.rs:126-148`) -> `ExternalKillPreserved`
  - `RefreshRace_Bug` (`tool/jobs/meta.rs:106-113`) -> `DiskExit0NotClobbered`
  - `StdinSigint_Bug` (`crates/harness/src/goal.rs:258-276`) -> `SigintEventuallyInterrupts`
  - `VerifyCancel_Bug` (`agent/goal.rs:171-196`) -> `SigintEventuallyInterrupts`
  - `HeadlessExit_Bug` (`crates/harness/src/goal.rs:475`, `main.rs:356, 395`) -> `HeadlessExitClean`
- **`HerdrReporter` (1):**
  - `DedupFail_Bug` (`herdr/reporter.rs:105-108`) -> `WorkingEventuallyDeliveredOrSuperseded`
- **`McpHttpOAuth` (8):**
  - `SignOutResurrection_Bug` (`lifecycle.rs:648-664, 1450-1541`) -> `NoCredentialResurrection`
  - `CorruptReadWipe_Bug` (`oauth/store.rs:251-285, 379-407`) -> `SaveNeverWipesOtherServer`
  - `SentNone_Bug` (`lifecycle.rs:1515`) -> `NoDoubleRefreshConsume`
  - `Handshake404_Bug` (`lifecycle.rs:1080, 1157`) -> `FailedHandshakePreservesRecovery`
  - `NoOpHeader_Bug` (`lifecycle.rs:1169-1182`) -> `HeaderRecoveryEffective`
  - `PasteTypo_Bug` (`oauth/flow.rs:391-407`, `cli.rs:133-143`) -> `PasteTypoDoesNotAbortLoopback`
  - `LoginGenRace_Bug` (`misc_cmds.rs:382-396`, `events/agent.rs:255-268`) -> `ActiveLoginNotWiped`
  - `RedirectLeak_Bug` (`main_key.rs:101-106`, `events/mod.rs:64-77`) -> `OAuthSecretContained`
- **`McpServerLifecycle` (9):**
  - `ZombieUp_Bug` (`lifecycle.rs:325-333`, `stdio.rs:155-163`) -> `StateHealthCoherence`
  - `UntrustUp_Bug` (`harness-mcp/src/lib.rs:288-291`) -> `UntrustedNeverActive`
  - `HeadlessKill_Bug` (`calls.rs:220, 259-269`) -> `HeadlessNeverKillsHealthyServer`
  - `PidReuse_Bug` (`lifecycle.rs:429-433, 883-887`) -> `NeverKillReapedPid`
  - `ConcurrentConnect_Bug` (`lifecycle.rs:289-374, 429`) -> `AtMostOneChild`
  - `KillResurrect_Bug` (`lifecycle.rs:889-915`) -> `NoResurrectionAfterKill`
  - `ElicitBlocksKill_Bug` (`calls.rs:132, 166-226`, `lifecycle.rs:895`) -> `KillEventuallyCompletes`
  - `DropRelockClobber_Bug` (`calls.rs:244-266`) -> `StaleCallNeverClobbersNewerConn`
  - `ToolIndexLostUpdate_Bug` (`harness-mcp/src/lib.rs:215-245`) -> `ToolIndexMonotonic`
- **`McpStdioTransport` (6):**
  - `MapLeak_Bug` (`stdio.rs:125-133, 317-333`) -> `NoMapLeakWhenIdle`
  - `ProgressLeak_Bug` (`stdio.rs:295-310`) -> `NoMapLeakWhenIdle`
  - `CancelLeak_Bug` (`stdio.rs:265-336`) -> `NoMapLeakWhenIdle`
  - `FramingCorrupt_Bug` (`stdio.rs:295-310`) -> `FramingAlwaysValid`
  - `PostEofHang_Bug` (`stdio.rs:155-175, 288-333`) -> `PostEofWakesPromptly`
  - `ServerReqCollision_Bug` (`stdio.rs:111-133`) -> `NoServerReqMisroute`
- **`ProviderStream` (4):**
  - `InterleavedArgs_Bug` (`harness-providers/src/lib.rs:737`, `turn.rs:384-388`) -> `ArgsDeltaRoutedToMatchingCall`
  - `BufferedCancel_Bug` (`openai_compatible.rs:163-196, 337-343`) -> `CancelInterruptsStreamPromptly`
  - `StopReason_Bug` (`openai_compatible.rs:195`, `lib.rs:841`) -> `StopReasonMatchesToolCalls`
  - `SplitLock_Bug` (`openai_compatible.rs:231-259, 361-370`) -> `AtomicModelEffortSnapshot`
- **`PythonWorkerIpc` (5):**
  - `ParseDesync_Bug` (`tool/python.rs:365-366`) -> `FramingLockstep`
  - `OrphanMcp_Bug` (`tool/ipc.rs:70-96`, `ipc_host.rs:413-422`) -> `NoOrphanMcpExecution`
  - `CancelDropLeak_Bug` (`turn.rs:1063-1074`, `tools.rs:274-303`) -> `ActiveEventsScoped`
  - `UncheckedClear_Bug` (`turn.rs:1182`, `ipc_host.rs:584`) -> `NoLostExternalTaskEdit`
  - `SaveCheckedToctou_Bug` (`tasks/mod.rs:703-729`) -> `NoLostExternalTaskEdit`
- **`ScipIndexCache` (7):**
  - `ManifestToctou_Bug` (`scip/indexer.rs:429-495`) -> `ManifestNeverAheadOfScip`
  - `ManifestLostUpdate_Bug` (`scip/indexer.rs:548-624`, `manifest.rs:105`) -> `NoManifestLostUpdate`
  - `StickyCache_Bug` (`harness-code/src/lib.rs:45, 74-90`) -> `ServerEventuallySeesFreshIndex`
  - `PipeDeadlock_Bug` (`scip/indexer.rs:300-333`) -> `IndexerEventuallyCompletes`
  - `OrphanCancel_Bug` (`scip/indexer.rs:300-310`) -> `NoOrphanIndexerAfterCancel`
  - `TmpCollision_Bug` (`indexer.rs:289`, `manifest.rs:105`, `cache.rs:600`) -> `NoTmpFileCollision`
  - `SidecarToctou_Bug` (`scip/cache.rs:591, 658, 664`) -> `SidecarHeaderMatchesPayload`
- **`SessionPersistence` (5):**
  - `TitleClobberTurn2_Bug` (`events/mod.rs:663-693`) -> `NoLostTurnOnDisk`
  - `FixedTmp_Bug` (`session.rs:270`) -> `NoTmpFileCollision`
  - `LegacyZombie_Bug` (`session.rs:273-311, 412-423`) -> `DeleteLeavesNoLegacyZombie`
  - `ManualRename_Bug` (`events/rename.rs:35`) -> `ManualTitleNeverClobbered`
  - `CacheStale_Bug` (`domain_log.rs:407-415`) -> `ProjectionCacheEventuallyFresh`
- **`SnapshotStore` (7):**
  - `PartialRestore_Bug` (`snapshots.rs:424-462`) -> `ConflictIsAllOrNothing`
  - `MultiTurn_Bug` (`snapshots.rs:429-434`) -> `UserEditsNeverClobbered`
  - `MissDeletion_Bug` (`snapshots.rs:435-438`) -> `UserEditsNeverClobbered`
  - `CompactDesync_Bug` (`actor.rs:226`, `agent_cmds.rs:437`, `events/agent.rs:295`) -> `IndexAlignedWhenIdle`
  - `CheckpointAfterEdit_Bug` (`events/mod.rs:112`) -> `CheckpointPrecedesEdits`
  - `RmwLostUpdate_Bug` (`snapshots.rs:159-175`, `events/agent.rs:294`, `session_cmds.rs:199`) -> `IndexAlignedWhenIdle`
  - `FailedCkptDesync_Bug` (`snapshots.rs:306-340`) -> `IndexAlignedWhenIdle`
- **`SubprocessLifecycle` (4):**
  - `DetachedPipe_Bug` (`tool/subprocess.rs:375-384`, `agent/tools.rs:268`) -> `SubprocessAlwaysTerminates`
  - `DisarmLeak_Bug` (`tool/subprocess.rs:361, 370`) -> `NoOrphanGrandchildOnDisarm`
  - `CancelLeak_Bug` (`tool/subprocess.rs:344-354`, `agent/tools.rs:253`) -> `NoLeakedTasksOnCancel`
  - `PipeDeadlock_Bug` (`harness-code/src/files.rs:285-327`) -> `SubprocessAlwaysTerminates`
- **`TuiEventLoop` (10):**
  - `StrandedQueue_Bug` (`events/cancel.rs:59-77`) -> `QueueNeverStranded`
  - `ZombieModal_Bug` (`events/agent.rs:290-307`) -> `NoZombieModalWhenIdle`
  - `StaleDoneHijack_Bug` (`events/cancel.rs:59-77`, `events/agent.rs:400-433`) -> `NoStaleDoneHijack`
  - `FormUnreachable_Bug` (`events/modals.rs:120`, `tui/mod.rs:347`) -> `FormElicitationAcceptable`
  - `ManualTitle_Bug` (`events/rename.rs:35`) -> `ManualTitleProtected`
  - `ModeDivergence_Bug` (`events/agent.rs:163-171`) -> `ModeCoherentWhenSettled`
  - `ModalInversion_Bug` (`ui/mod.rs:328-378`, `reducer.rs:51-77`) -> `ModalPriorityCoherent`
  - `OneshotOverwrite_Bug` (`events/agent.rs:51-81`) -> `NoSilentOneshotDrop`
  - `DirtyRelaunch_Bug` (`tui/mod.rs:224-231, 552`) -> `CleanRelaunch`
  - `SessionLeak_Bug` (`state/ui_impl.rs:331-356`) -> `NoCrossSessionLeak`

### Design-Invariant Regression Witnesses (2)
These verify properties already enforced by the current Rust implementation (or prevent design regressions in the target spec):
- **`HerdrReporter_ReleaseNoAbort_Bug`**: verifies `herdr/reporter.rs:116-123` abort-before-release requirement -> `NoReportAfterRelease`.
- **`HerdrReporter_AbaDedup_Bug`**: verifies delivery-safe dedup prevents ABA state drop (`Working -> Idle(in-flight) -> Working`) -> `WorkingEventuallyDeliveredOrSuperseded`.
