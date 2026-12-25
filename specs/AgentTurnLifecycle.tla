------------------------- MODULE AgentTurnLifecycle -------------------------
(*
 * TLA+ specification of the Harness single-owner Agent actor command queue,
 * turn loop, OpenAI tool-call/result pairing invariant, cooperative
 * CancelToken unwind across streaming/approval/tool-execution/compact,
 * mid-turn ExecutionMode watch updates (including Plan/Yolo), 400 tail-drop,
 * snapshot refresh happens-before ordering, and 2-rule Expectations FSM
 * (priority tie-breaking, requirement-beats-trigger, two-phase commit).
 *
 * Source files modeled:
 *   - crates/harness-agent/src/agent/actor.rs (AgentHandle, cmd_rx queue,
 *       AgentCommand::{RunTurn, Compact, ClearHistory}, CancelToken, set_mode)
 *   - crates/harness-agent/src/agent/turn.rs (run_turn_inner, run_llm_round,
 *       run_tool_calls, request_approval, Plan Mode exec, 400 tail-drop)
 *   - crates/harness-agent/src/agent/tools.rs (push_tool_message)
 *   - crates/harness-agent/src/agent/loop_detector.rs (doom-loop abort wiring;
 *       threshold/cycle arithmetic is verified by Rust unit tests)
 *   - crates/harness-agent/src/domain_log.rs (SessionLog tool-call pairing)
 *   - crates/harness-agent/src/rules/expectations.rs (2-rule Expectations FSM)
 *   - crates/harness-agent/src/hooks.rs (PreToolUse/PostToolUse cancel surface)
 *
 * BugMode values:
 *   - "None": target sound specification (all invariants & liveness hold).
 *   - "BgApprovalUncancellable": models turn.rs:905-938 where background-bash
 *       request_approval awaits without tokio::select! on cancel.cancelled().
 *   - "PlanModeExecUncancellable": models turn.rs:689-709, 978-1002 where
 *       Plan Mode read-only execute_tool_call awaits without cancel.cancelled().
 *   - "StaleSnapshotOnFinish": models turn.rs:1443 emitting TurnFinished
 *       before actor.rs:184 calls agent.refresh_snapshot().
 *   - "StalePendingOnObserve": models expectations.rs:212-235 disarming a
 *       satisfied rule in observe() without clearing self.pending, blocking
 *       other armed rules from firing in on_finish().
 *   - "CompactUncancellable": models actor.rs:220-231 + agent_cmds.rs:305-322
 *       where AgentCommand::Compact takes no CancelToken.
 *   - "ApproveAllClobbersPlan": models turn.rs:1254 where ApproveAll sets
 *       ExecutionMode::Auto over a concurrent user switch into Plan Mode.
 *)

EXTENDS Integers, Sequences, FiniteSets

CONSTANTS
    MaxRounds,      \* Maximum LLM rounds per turn (3 so Expectations nudges execute)
    MaxCalls,       \* Maximum tool calls emitted in one assistant message (2)
    MaxReminders,   \* Maximum expectation reminder nudges per episode (1)
    BugMode         \* "None" | "BgApprovalUncancellable"
                    \* | "PlanModeExecUncancellable" | "StaleSnapshotOnFinish"
                    \* | "StalePendingOnObserve" | "CompactUncancellable"
                    \* | "ApproveAllClobbersPlan"

ASSUME MaxRounds \in Nat /\ MaxRounds >= 3
ASSUME MaxCalls \in Nat /\ MaxCalls >= 2
ASSUME MaxReminders \in Nat /\ MaxReminders >= 1
ASSUME BugMode \in {"None", "BgApprovalUncancellable",
                    "PlanModeExecUncancellable", "StaleSnapshotOnFinish",
                    "StalePendingOnObserve", "CompactUncancellable",
                    "ApproveAllClobbersPlan"}

Rules == {1, 2}
Modes == {"Confirm", "Auto", "Plan", "Yolo"}
CmdKinds == {"RunTurn", "Compact", "ClearHistory"}

VARIABLES
    cmdQueue,           \* Bounded AgentHandle cmd_rx FIFO (Seq(CmdKinds), len <= 2)
    cmdsEnqueued,       \* 0..2
    phase,              \* "Idle" | "Streaming" | "DispatchTools" | "AwaitApproval"
                        \* | "ExecTool" | "Compacting" | "AwaitSnapshot" | "Done"
    mode,               \* Modes (mutable asynchronously via watch::Sender)
    modeSwitches,       \* Bounded out-of-band mode switches (0..1)
    modeSnapshot,       \* Per-tool-dispatch ExecutionMode snapshot
    round,              \* 0..MaxRounds
    cancelRequested,    \* Cooperative CancelToken boolean for active command
    toolKind,           \* "None" | "FgBash" | "BgBash" | "Mcp"
    toolReadOnly,       \* BOOLEAN
    pendingCalls,       \* Remaining tool calls in current round (0..MaxCalls)
    unpairedCalls,      \* Assistant tool_calls in SessionLog missing tool replies
    doomLoopAbort,      \* LoopDetector triggered Abort
    snapshotStale,      \* TRUE when SessionLog has writes not yet published to AgentSnapshot
    turnFinishedSent,   \* AgentEvent::TurnFinished emitted for active command
    observedFinishFresh,\* TRUE iff AgentSnapshot was up-to-date when TurnFinished emitted
    modalOpen,          \* Frontend blocking approval modal open
    \* --- 2-rule Expectations FSM ---
    expArmed,           \* [Rules -> BOOLEAN]
    expEpisode,         \* [Rules -> 0..2]
    expFirstRule,       \* 0 (none) | 1 | 2 (earlier-armed priority tie-breaker)
    expUsed,            \* [Rules -> 0..MaxReminders]
    expPendingRule,     \* 0 (None) | 1 | 2
    expPendingEp,       \* 0..2
    expBlockedOther     \* Armed eligible rule blocked by disarmed pending rule

vars == <<
    cmdQueue, cmdsEnqueued, phase, mode, modeSwitches, modeSnapshot, round,
    cancelRequested, toolKind, toolReadOnly, pendingCalls, unpairedCalls,
    doomLoopAbort, snapshotStale, turnFinishedSent, observedFinishFresh,
    modalOpen, expArmed, expEpisode, expFirstRule, expUsed,
    expPendingRule, expPendingEp, expBlockedOther
>>

TypeOK ==
    /\ Len(cmdQueue) <= 2
    /\ \A i \in 1..Len(cmdQueue) : cmdQueue[i] \in CmdKinds
    /\ cmdsEnqueued \in 0..2
    /\ phase \in {"Idle", "Streaming", "DispatchTools", "AwaitApproval",
                  "ExecTool", "Compacting", "AwaitSnapshot", "Done"}
    /\ mode \in Modes
    /\ modeSwitches \in 0..1
    /\ modeSnapshot \in Modes
    /\ round \in 0..MaxRounds
    /\ cancelRequested \in BOOLEAN
    /\ toolKind \in {"None", "FgBash", "BgBash", "Mcp"}
    /\ toolReadOnly \in BOOLEAN
    /\ pendingCalls \in 0..MaxCalls
    /\ unpairedCalls \in 0..MaxCalls
    /\ doomLoopAbort \in BOOLEAN
    /\ snapshotStale \in BOOLEAN
    /\ turnFinishedSent \in BOOLEAN
    /\ observedFinishFresh \in BOOLEAN
    /\ modalOpen \in BOOLEAN
    /\ expArmed \in [Rules -> BOOLEAN]
    /\ expEpisode \in [Rules -> 0..2]
    /\ expFirstRule \in ({0} \union Rules)
    /\ expUsed \in [Rules -> 0..MaxReminders]
    /\ expPendingRule \in ({0} \union Rules)
    /\ expPendingEp \in 0..2
    /\ expBlockedOther \in BOOLEAN

Init ==
    /\ cmdQueue = <<>>
    /\ cmdsEnqueued = 0
    /\ phase = "Idle"
    /\ mode = "Confirm"
    /\ modeSwitches = 0
    /\ modeSnapshot = "Confirm"
    /\ round = 0
    /\ cancelRequested = FALSE
    /\ toolKind = "None"
    /\ toolReadOnly = FALSE
    /\ pendingCalls = 0
    /\ unpairedCalls = 0
    /\ doomLoopAbort = FALSE
    /\ snapshotStale = FALSE
    /\ turnFinishedSent = FALSE
    /\ observedFinishFresh = TRUE
    /\ modalOpen = FALSE
    /\ expArmed = [r \in Rules |-> FALSE]
    /\ expEpisode = [r \in Rules |-> 0]
    /\ expFirstRule = 0
    /\ expUsed = [r \in Rules |-> 0]
    /\ expPendingRule = 0
    /\ expPendingEp = 0
    /\ expBlockedOther = FALSE

EligibleRules(armed, used) ==
    {r \in Rules : armed[r] /\ used[r] < MaxReminders}

PickPriorityRule(armed, firstR, used) ==
    LET elig == EligibleRules(armed, used)
    IN IF 1 \in elig /\ 2 \in elig
       THEN IF firstR = 2 THEN 2 ELSE 1
       ELSE IF 1 \in elig THEN 1
       ELSE IF 2 \in elig THEN 2
       ELSE 0

\* Helper: transition into command wind-down (clears pending expectation & modal)
EnterWindDown(staleNow) ==
    /\ modalOpen' = FALSE
    /\ expPendingRule' = 0
    /\ expPendingEp' = 0
    /\ toolKind' = "None"
    /\ toolReadOnly' = FALSE
    /\ IF BugMode = "StaleSnapshotOnFinish"
       THEN /\ turnFinishedSent' = TRUE
            /\ observedFinishFresh' = (observedFinishFresh /\ ~staleNow)
            /\ phase' = "AwaitSnapshot"
       ELSE /\ phase' = "AwaitSnapshot"
            /\ UNCHANGED <<turnFinishedSent, observedFinishFresh>>

\* Frontend enqueues an AgentCommand onto AgentHandle::cmd_tx
EnqueueCmd(cmd) ==
    /\ cmdsEnqueued < 2
    /\ Len(cmdQueue) < 2
    /\ cmd \in CmdKinds
    /\ cmdQueue' = Append(cmdQueue, cmd)
    /\ cmdsEnqueued' = cmdsEnqueued + 1
    /\ UNCHANGED <<phase, mode, modeSwitches, modeSnapshot, round,
                   cancelRequested, toolKind, toolReadOnly, pendingCalls,
                   unpairedCalls, doomLoopAbort, snapshotStale, turnFinishedSent,
                   observedFinishFresh, modalOpen, expArmed, expEpisode,
                   expFirstRule, expUsed, expPendingRule, expPendingEp,
                   expBlockedOther>>

\* Actor pops next AgentCommand from cmd_rx when Idle
DequeueCmd ==
    /\ phase = "Idle"
    /\ Len(cmdQueue) > 0
    /\ LET cmd == Head(cmdQueue)
       IN /\ cmdQueue' = Tail(cmdQueue)
          /\ cancelRequested' = FALSE
          /\ doomLoopAbort' = FALSE
          /\ turnFinishedSent' = FALSE
          /\ IF cmd = "RunTurn"
             THEN /\ phase' = "Streaming"
                  /\ round' = 1
                  /\ snapshotStale' = FALSE
                  /\ UNCHANGED <<expArmed, expEpisode, expFirstRule, expUsed,
                                 expPendingRule, expPendingEp>>
             ELSE IF cmd = "Compact"
             THEN /\ phase' = "Compacting"
                  /\ round' = 0
                  /\ UNCHANGED <<snapshotStale, expArmed, expEpisode, expFirstRule,
                                 expUsed, expPendingRule, expPendingEp>>
             ELSE \* ClearHistory: resets log & expectations synchronously
                  /\ phase' = "Idle"
                  /\ round' = 0
                  /\ snapshotStale' = FALSE
                  /\ expArmed' = [r \in Rules |-> FALSE]
                  /\ expFirstRule' = 0
                  /\ expPendingRule' = 0
                  /\ expPendingEp' = 0
                  /\ UNCHANGED <<expEpisode, expUsed>>
    /\ UNCHANGED <<cmdsEnqueued, mode, modeSwitches, modeSnapshot, toolKind,
                   toolReadOnly, pendingCalls, unpairedCalls, observedFinishFresh,
                   modalOpen, expBlockedOther>>

\* Out-of-band ExecutionMode switch via AgentHandle::set_mode (watch::Sender)
SetExecutionMode(m) ==
    /\ modeSwitches < 1
    /\ m \in Modes
    /\ m /= mode
    /\ phase /= "Done"
    /\ mode' = m
    /\ modeSwitches' = modeSwitches + 1
    /\ UNCHANGED <<cmdQueue, cmdsEnqueued, phase, modeSnapshot, round,
                   cancelRequested, toolKind, toolReadOnly, pendingCalls,
                   unpairedCalls, doomLoopAbort, snapshotStale, turnFinishedSent,
                   observedFinishFresh, modalOpen, expArmed, expEpisode,
                   expFirstRule, expUsed, expPendingRule, expPendingEp,
                   expBlockedOther>>

\* User toggles cooperative CancelToken during active work
UserCancel ==
    /\ phase \in {"Streaming", "DispatchTools", "AwaitApproval", "ExecTool", "Compacting"}
    /\ ~cancelRequested
    /\ cancelRequested' = TRUE
    /\ UNCHANGED <<cmdQueue, cmdsEnqueued, phase, mode, modeSwitches, modeSnapshot,
                   round, toolKind, toolReadOnly, pendingCalls, unpairedCalls,
                   doomLoopAbort, snapshotStale, turnFinishedSent,
                   observedFinishFresh, modalOpen, expArmed, expEpisode,
                   expFirstRule, expUsed, expPendingRule, expPendingEp,
                   expBlockedOther>>

\* Compact finishes normally (not given WF when cancelRequested, to test cancellation!)
FinishCompact ==
    /\ phase = "Compacting"
    /\ ~cancelRequested
    /\ snapshotStale' = TRUE
    /\ EnterWindDown(TRUE)
    /\ UNCHANGED <<cmdQueue, cmdsEnqueued, mode, modeSwitches, modeSnapshot, round,
                   cancelRequested, pendingCalls, unpairedCalls, doomLoopAbort,
                   expArmed, expEpisode, expFirstRule, expUsed, expBlockedOther>>

\* Cancel interrupts Compact (blocked under CompactUncancellable!)
CancelCompact ==
    /\ phase = "Compacting"
    /\ cancelRequested
    /\ BugMode /= "CompactUncancellable"
    /\ EnterWindDown(snapshotStale)
    /\ UNCHANGED <<cmdQueue, cmdsEnqueued, mode, modeSwitches, modeSnapshot, round,
                   cancelRequested, pendingCalls, unpairedCalls, doomLoopAbort,
                   snapshotStale, expArmed, expEpisode, expFirstRule, expUsed,
                   expBlockedOther>>

\* LLM finishes streaming without tool calls: commits pending expectation, checks on_finish()
LlmCompleteNoTools ==
    /\ phase = "Streaming"
    /\ ~cancelRequested
    /\ snapshotStale' = TRUE
    /\ LET commitActive == expPendingRule /= 0 /\ expPendingEp = expEpisode[expPendingRule]
           nextUsed == IF commitActive
                       THEN [expUsed EXCEPT ![expPendingRule] =
                               IF @ < MaxReminders THEN @ + 1 ELSE MaxReminders]
                       ELSE expUsed
           nextArmed == IF commitActive /\ nextUsed[expPendingRule] >= MaxReminders
                        THEN [expArmed EXCEPT ![expPendingRule] = FALSE]
                        ELSE expArmed
           stalePendingBlocks == (expPendingRule /= 0 /\ ~expArmed[expPendingRule]
                                  /\ EligibleRules(nextArmed, nextUsed) /= {})
           nextRule == IF stalePendingBlocks THEN 0
                       ELSE PickPriorityRule(nextArmed, expFirstRule, nextUsed)
       IN /\ expUsed' = nextUsed
          /\ expArmed' = nextArmed
          /\ expBlockedOther' = (expBlockedOther \/ stalePendingBlocks)
          /\ IF nextRule /= 0 /\ round < MaxRounds
             THEN /\ expPendingRule' = nextRule
                  /\ expPendingEp' = expEpisode[nextRule]
                  /\ round' = round + 1
                  /\ phase' = "Streaming"
                  /\ UNCHANGED <<toolKind, toolReadOnly, turnFinishedSent,
                                 observedFinishFresh, modalOpen>>
             ELSE /\ EnterWindDown(TRUE)
                  /\ UNCHANGED round
    /\ UNCHANGED <<cmdQueue, cmdsEnqueued, mode, modeSwitches, modeSnapshot,
                   cancelRequested, pendingCalls, unpairedCalls, doomLoopAbort,
                   expEpisode, expFirstRule>>

\* LLM emits 1..MaxCalls tool calls (recorded atomically as unpaired calls)
LlmEmitToolCalls(n) ==
    /\ phase = "Streaming"
    /\ ~cancelRequested
    /\ n \in 1..MaxCalls
    /\ snapshotStale' = TRUE
    /\ pendingCalls' = n
    /\ unpairedCalls' = n
    /\ phase' = "DispatchTools"
    /\ LET commitActive == expPendingRule /= 0 /\ expPendingEp = expEpisode[expPendingRule]
           nextUsed == IF commitActive
                       THEN [expUsed EXCEPT ![expPendingRule] =
                               IF @ < MaxReminders THEN @ + 1 ELSE MaxReminders]
                       ELSE expUsed
           nextArmed == IF commitActive /\ nextUsed[expPendingRule] >= MaxReminders
                        THEN [expArmed EXCEPT ![expPendingRule] = FALSE]
                        ELSE expArmed
       IN /\ expUsed' = nextUsed
          /\ expArmed' = nextArmed
          /\ expPendingRule' = 0
          /\ expPendingEp' = 0
    /\ UNCHANGED <<cmdQueue, cmdsEnqueued, mode, modeSwitches, modeSnapshot, round,
                   cancelRequested, toolKind, toolReadOnly, doomLoopAbort,
                   turnFinishedSent, observedFinishFresh, modalOpen, expEpisode,
                   expFirstRule, expBlockedOther>>

\* Provider returns 400 Bad Request -> drops trailing user/tool messages cleanly
LlmBadRequestAbort ==
    /\ phase = "Streaming"
    /\ ~cancelRequested
    /\ unpairedCalls = 0
    /\ snapshotStale' = TRUE
    /\ EnterWindDown(TRUE)
    /\ UNCHANGED <<cmdQueue, cmdsEnqueued, mode, modeSwitches, modeSnapshot, round,
                   cancelRequested, pendingCalls, unpairedCalls, doomLoopAbort,
                   expArmed, expEpisode, expFirstRule, expUsed, expBlockedOther>>

\* Cancel interrupts LLM streaming
CancelStreaming ==
    /\ phase = "Streaming"
    /\ cancelRequested
    /\ EnterWindDown(snapshotStale)
    /\ UNCHANGED <<cmdQueue, cmdsEnqueued, mode, modeSwitches, modeSnapshot, round,
                   cancelRequested, pendingCalls, unpairedCalls, doomLoopAbort,
                   snapshotStale, expArmed, expEpisode, expFirstRule, expUsed,
                   expBlockedOther>>

\* Cancel drains all remaining calls with "Execution cancelled by user."
CancelDrainTools ==
    /\ phase = "DispatchTools"
    /\ cancelRequested
    /\ pendingCalls > 0
    /\ snapshotStale' = TRUE
    /\ unpairedCalls' = unpairedCalls - pendingCalls
    /\ pendingCalls' = 0
    /\ EnterWindDown(TRUE)
    /\ UNCHANGED <<cmdQueue, cmdsEnqueued, mode, modeSwitches, modeSnapshot, round,
                   cancelRequested, doomLoopAbort, expArmed, expEpisode,
                   expFirstRule, expUsed, expBlockedOther>>

\* Skip remaining call in round after LoopDetector triggered Abort
SkipAfterDoomLoop ==
    /\ phase = "DispatchTools"
    /\ ~cancelRequested
    /\ doomLoopAbort
    /\ pendingCalls > 0
    /\ snapshotStale' = TRUE
    /\ pendingCalls' = pendingCalls - 1
    /\ unpairedCalls' = unpairedCalls - 1
    /\ UNCHANGED <<cmdQueue, cmdsEnqueued, phase, mode, modeSwitches, modeSnapshot,
                   round, cancelRequested, toolKind, toolReadOnly, doomLoopAbort,
                   turnFinishedSent, observedFinishFresh, modalOpen, expArmed,
                   expEpisode, expFirstRule, expUsed, expPendingRule, expPendingEp,
                   expBlockedOther>>

\* Dispatch next tool call: snapshots mode atomically and enforces Plan Mode / Approval
DispatchNextTool(kind, ro) ==
    /\ phase = "DispatchTools"
    /\ ~cancelRequested
    /\ ~doomLoopAbort
    /\ pendingCalls > 0
    /\ kind \in {"FgBash", "BgBash", "Mcp"}
    /\ ro \in BOOLEAN
    /\ modeSnapshot' = mode
    /\ IF mode = "Plan" /\ (~ro \/ kind = "BgBash")
       THEN /\ snapshotStale' = TRUE
            /\ pendingCalls' = pendingCalls - 1
            /\ unpairedCalls' = unpairedCalls - 1
            /\ UNCHANGED <<phase, toolKind, toolReadOnly, modalOpen>>
       ELSE IF mode = "Plan" /\ ro /\ kind /= "BgBash"
       THEN /\ toolKind' = kind
            /\ toolReadOnly' = ro
            /\ phase' = "ExecTool"
            /\ UNCHANGED <<snapshotStale, pendingCalls, unpairedCalls, modalOpen>>
       ELSE IF mode = "Confirm"
       THEN /\ toolKind' = kind
            /\ toolReadOnly' = ro
            /\ modalOpen' = TRUE
            /\ phase' = "AwaitApproval"
            /\ UNCHANGED <<snapshotStale, pendingCalls, unpairedCalls>>
       ELSE /\ toolKind' = kind
            /\ toolReadOnly' = ro
            /\ phase' = "ExecTool"
            /\ UNCHANGED <<snapshotStale, pendingCalls, unpairedCalls, modalOpen>>
    /\ UNCHANGED <<cmdQueue, cmdsEnqueued, mode, modeSwitches, round,
                   cancelRequested, doomLoopAbort, turnFinishedSent,
                   observedFinishFresh, expArmed, expEpisode, expFirstRule,
                   expUsed, expPendingRule, expPendingEp, expBlockedOther>>

\* User responds to approval modal (NOT fair, so CancelDuringApproval is proved independently)
ApprovalProceed(approveAll) ==
    /\ phase = "AwaitApproval"
    /\ modalOpen
    /\ approveAll \in BOOLEAN
    /\ modalOpen' = FALSE
    /\ IF approveAll
       THEN IF BugMode = "ApproveAllClobbersPlan"
            THEN /\ modeSnapshot' = mode
                 /\ mode' = "Auto"
                 /\ phase' = "ExecTool"
                 /\ UNCHANGED <<snapshotStale, pendingCalls, unpairedCalls, toolKind, toolReadOnly>>
            ELSE IF mode = "Plan"
            THEN /\ modeSnapshot' = "Plan"
                 /\ mode' = "Plan"
                 /\ snapshotStale' = TRUE
                 /\ pendingCalls' = pendingCalls - 1
                 /\ unpairedCalls' = unpairedCalls - 1
                 /\ toolKind' = "None"
                 /\ toolReadOnly' = FALSE
                 /\ phase' = "DispatchTools"
            ELSE /\ modeSnapshot' = "Auto"
                 /\ mode' = "Auto"
                 /\ phase' = "ExecTool"
                 /\ UNCHANGED <<snapshotStale, pendingCalls, unpairedCalls, toolKind, toolReadOnly>>
       ELSE /\ modeSnapshot' = mode
            /\ mode' = mode
            /\ IF mode = "Plan" /\ (~toolReadOnly \/ toolKind = "BgBash")
               THEN /\ snapshotStale' = TRUE
                    /\ pendingCalls' = pendingCalls - 1
                    /\ unpairedCalls' = unpairedCalls - 1
                    /\ toolKind' = "None"
                    /\ toolReadOnly' = FALSE
                    /\ phase' = "DispatchTools"
               ELSE /\ phase' = "ExecTool"
                    /\ UNCHANGED <<snapshotStale, pendingCalls, unpairedCalls, toolKind, toolReadOnly>>
    /\ UNCHANGED <<cmdQueue, cmdsEnqueued, modeSwitches, round, cancelRequested,
                   doomLoopAbort, turnFinishedSent, observedFinishFresh, expArmed,
                   expEpisode, expFirstRule, expUsed, expPendingRule, expPendingEp,
                   expBlockedOther>>

ApprovalDecline ==
    /\ phase = "AwaitApproval"
    /\ modalOpen
    /\ modalOpen' = FALSE
    /\ snapshotStale' = TRUE
    /\ pendingCalls' = pendingCalls - 1
    /\ unpairedCalls' = unpairedCalls - 1
    /\ toolKind' = "None"
    /\ toolReadOnly' = FALSE
    /\ phase' = "DispatchTools"
    /\ UNCHANGED <<cmdQueue, cmdsEnqueued, mode, modeSwitches, modeSnapshot, round,
                   cancelRequested, doomLoopAbort, turnFinishedSent,
                   observedFinishFresh, expArmed, expEpisode, expFirstRule,
                   expUsed, expPendingRule, expPendingEp, expBlockedOther>>

\* Cancel during approval: blocked for BgBash under BgApprovalUncancellable
CancelDuringApproval ==
    /\ phase = "AwaitApproval"
    /\ cancelRequested
    /\ ~(BugMode = "BgApprovalUncancellable" /\ toolKind = "BgBash")
    /\ snapshotStale' = TRUE
    /\ unpairedCalls' = unpairedCalls - pendingCalls
    /\ pendingCalls' = 0
    /\ EnterWindDown(TRUE)
    /\ UNCHANGED <<cmdQueue, cmdsEnqueued, mode, modeSwitches, modeSnapshot, round,
                   cancelRequested, doomLoopAbort, expArmed, expEpisode,
                   expFirstRule, expUsed, expBlockedOther>>

\* Tool executes to completion, records response, runs 2-rule Expectations::observe
CompleteToolExec(obsKind, triggersDoom) ==
    /\ phase = "ExecTool"
    /\ ~cancelRequested
    /\ obsKind \in {"Arm1", "Sat1Arm2", "SatBoth"}
    /\ triggersDoom \in BOOLEAN
    /\ snapshotStale' = TRUE
    /\ pendingCalls' = pendingCalls - 1
    /\ unpairedCalls' = unpairedCalls - 1
    /\ toolKind' = "None"
    /\ toolReadOnly' = FALSE
    /\ doomLoopAbort' = (doomLoopAbort \/ triggersDoom)
    /\ phase' = "DispatchTools"
    /\ LET sat1 == obsKind \in {"Sat1Arm2", "SatBoth"}
           sat2 == obsKind = "SatBoth"
           arm1 == obsKind = "Arm1"
           arm2 == obsKind = "Sat1Arm2"
           afterReq == [r \in Rules |->
               IF (r = 1 /\ sat1) \/ (r = 2 /\ sat2) THEN FALSE ELSE expArmed[r]]
           newArm1 == ~sat1 /\ arm1 /\ ~afterReq[1] /\ expEpisode[1] < 2
           newArm2 == ~sat2 /\ arm2 /\ ~afterReq[2] /\ expEpisode[2] < 2
           finalArmed == [r \in Rules |->
               IF r = 1 THEN (afterReq[1] \/ newArm1)
               ELSE (afterReq[2] \/ newArm2)]
       IN /\ expArmed' = finalArmed
          /\ expEpisode' = [r \in Rules |->
               IF (r = 1 /\ newArm1) \/ (r = 2 /\ newArm2)
               THEN expEpisode[r] + 1 ELSE expEpisode[r]]
          /\ expFirstRule' = IF ~finalArmed[1] /\ ~finalArmed[2] THEN 0
                             ELSE IF finalArmed[1] /\ ~finalArmed[2] THEN 1
                             ELSE IF finalArmed[2] /\ ~finalArmed[1] THEN 2
                             ELSE IF expFirstRule = 0 THEN 1 ELSE expFirstRule
          /\ expUsed' = [r \in Rules |->
               IF (r = 1 /\ newArm1) \/ (r = 2 /\ newArm2)
               THEN 0 ELSE expUsed[r]]
          /\ IF expPendingRule /= 0 /\ ~finalArmed[expPendingRule] /\ BugMode /= "StalePendingOnObserve"
             THEN /\ expPendingRule' = 0
                  /\ expPendingEp' = 0
             ELSE UNCHANGED <<expPendingRule, expPendingEp>>
    /\ UNCHANGED <<cmdQueue, cmdsEnqueued, mode, modeSwitches, modeSnapshot, round,
                   cancelRequested, turnFinishedSent, observedFinishFresh,
                   modalOpen, expBlockedOther>>

\* Background job finishes and triggers Expectations::observe while reminder is pending
ObserveBackgroundJobSatisfies1 ==
    /\ phase = "Streaming"
    /\ ~cancelRequested
    /\ expPendingRule = 1
    /\ expArmed' = [r \in Rules |-> IF r = 1 THEN FALSE ELSE TRUE]
    /\ expEpisode' = [r \in Rules |->
         IF r = 2 /\ ~expArmed[2] /\ expEpisode[2] < 2
         THEN expEpisode[2] + 1 ELSE expEpisode[2]]
    /\ expFirstRule' = 2
    /\ expUsed' = [r \in Rules |-> IF r = 2 /\ ~expArmed[2] THEN 0 ELSE expUsed[r]]
    /\ IF BugMode /= "StalePendingOnObserve"
       THEN /\ expPendingRule' = 0
            /\ expPendingEp' = 0
       ELSE UNCHANGED <<expPendingRule, expPendingEp>>
    /\ UNCHANGED <<cmdQueue, cmdsEnqueued, phase, mode, modeSwitches, modeSnapshot,
                   round, cancelRequested, toolKind, toolReadOnly, pendingCalls,
                   unpairedCalls, doomLoopAbort, snapshotStale, turnFinishedSent,
                   observedFinishFresh, modalOpen, expBlockedOther>>

\* Cancel interrupts tool execution (blocked in Plan Mode under PlanModeExecUncancellable!)
CancelDuringExec ==
    /\ phase = "ExecTool"
    /\ cancelRequested
    /\ ~(BugMode = "PlanModeExecUncancellable" /\ modeSnapshot = "Plan")
    /\ snapshotStale' = TRUE
    /\ unpairedCalls' = unpairedCalls - pendingCalls
    /\ pendingCalls' = 0
    /\ EnterWindDown(TRUE)
    /\ UNCHANGED <<cmdQueue, cmdsEnqueued, mode, modeSwitches, modeSnapshot, round,
                   cancelRequested, doomLoopAbort, expArmed, expEpisode,
                   expFirstRule, expUsed, expBlockedOther>>

\* All calls in current round answered: abort on doom-loop/max-turns or start next round
FinishToolRound ==
    /\ phase = "DispatchTools"
    /\ pendingCalls = 0
    /\ IF doomLoopAbort \/ round >= MaxRounds
       THEN /\ EnterWindDown(snapshotStale)
            /\ UNCHANGED round
       ELSE /\ round' = round + 1
            /\ phase' = "Streaming"
            /\ UNCHANGED <<toolKind, toolReadOnly, turnFinishedSent,
                           observedFinishFresh, modalOpen, expPendingRule,
                           expPendingEp>>
    /\ UNCHANGED <<cmdQueue, cmdsEnqueued, mode, modeSwitches, modeSnapshot,
                   cancelRequested, pendingCalls, unpairedCalls, doomLoopAbort,
                   snapshotStale, expArmed, expEpisode, expFirstRule, expUsed,
                   expBlockedOther>>

\* Actor refreshes AgentSnapshot before emitting TurnFinished, then returns to Idle (or Done)
RefreshAndFinish ==
    /\ phase = "AwaitSnapshot"
    /\ snapshotStale' = FALSE
    /\ IF ~turnFinishedSent
       THEN /\ turnFinishedSent' = TRUE
            /\ UNCHANGED observedFinishFresh
       ELSE UNCHANGED <<turnFinishedSent, observedFinishFresh>>
    /\ phase' = IF cmdsEnqueued = 2 /\ Len(cmdQueue) = 0 THEN "Done" ELSE "Idle"
    /\ UNCHANGED <<cmdQueue, cmdsEnqueued, mode, modeSwitches, modeSnapshot, round,
                   cancelRequested, toolKind, toolReadOnly, pendingCalls,
                   unpairedCalls, doomLoopAbort, modalOpen, expArmed, expEpisode,
                   expFirstRule, expUsed, expPendingRule, expPendingEp,
                   expBlockedOther>>

\* Quiescent terminal or bug-blocked waiting state
Quiescent ==
    /\ (phase = "Done"
        \/ (phase = "Idle" /\ Len(cmdQueue) = 0 /\ cmdsEnqueued = 2)
        \/ (BugMode = "CompactUncancellable" /\ phase = "Compacting" /\ cancelRequested)
        \/ (BugMode = "PlanModeExecUncancellable" /\ phase = "ExecTool" /\ modeSnapshot = "Plan" /\ cancelRequested))
    /\ UNCHANGED vars

Next ==
    \/ \E c \in CmdKinds : EnqueueCmd(c)
    \/ DequeueCmd
    \/ \E m \in Modes : SetExecutionMode(m)
    \/ UserCancel
    \/ FinishCompact
    \/ CancelCompact
    \/ LlmCompleteNoTools
    \/ \E n \in 1..MaxCalls : LlmEmitToolCalls(n)
    \/ LlmBadRequestAbort
    \/ CancelStreaming
    \/ CancelDrainTools
    \/ SkipAfterDoomLoop
    \/ \E k \in {"FgBash", "BgBash", "Mcp"}, ro \in BOOLEAN : DispatchNextTool(k, ro)
    \/ \E all \in BOOLEAN : ApprovalProceed(all)
    \/ ApprovalDecline
    \/ CancelDuringApproval
    \/ \E o \in {"Arm1", "Sat1Arm2", "SatBoth"}, d \in BOOLEAN : CompleteToolExec(o, d)
    \/ ObserveBackgroundJobSatisfies1
    \/ CancelDuringExec
    \/ FinishToolRound
    \/ RefreshAndFinish
    \/ Quiescent

Fairness ==
    /\ WF_vars(DequeueCmd)
    /\ WF_vars(CancelCompact)
    /\ WF_vars(CancelStreaming)
    /\ WF_vars(CancelDrainTools)
    /\ WF_vars(CancelDuringApproval)
    /\ WF_vars(CancelDuringExec)
    /\ WF_vars(SkipAfterDoomLoop)
    /\ WF_vars(FinishToolRound)
    /\ WF_vars(RefreshAndFinish)

Spec == Init /\ [][Next]_vars /\ Fairness

-----------------------------------------------------------------------------
\* Safety Invariants

\* OpenAI Chat Completions wire contract: zero dangling tool_calls at LLM boundary or idle/done
ToolCallsPaired ==
    phase \in {"Idle", "Streaming", "Compacting", "AwaitSnapshot", "Done"} => unpairedCalls = 0

\* No blocking approval modal leaks outside AwaitApproval
ModalConsistency ==
    modalOpen <=> (phase = "AwaitApproval")

\* Expectations reminder budget, pending-episode binding, and non-blocking invariant
ExpectationsSafety ==
    /\ \A r \in Rules : expUsed[r] <= MaxReminders
    /\ expPendingRule /= 0 => (expArmed[expPendingRule] /\ expPendingEp = expEpisode[expPendingRule])
    /\ ~expBlockedOther

\* Frontend observing TurnFinished always sees an up-to-date post-turn AgentSnapshot
FreshSnapshotOnFinish ==
    observedFinishFresh

\* Plan mode at dispatch/approval time never launches background bash or mutating tools
PlanModeBlocksMutation ==
    (modeSnapshot = "Plan" /\ phase = "ExecTool") => (toolKind /= "BgBash" /\ toolReadOnly)

\* Liveness Properties

\* Cooperative cancellation always unwinds active work (including Compact and Plan Mode exec)
CancelEventuallyUnwinds ==
    [](cancelRequested => <>(phase \in {"Idle", "Done"} /\ turnFinishedSent /\ ~modalOpen))

=============================================================================
