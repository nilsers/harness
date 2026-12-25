-------------------------- MODULE GoalLoopAndJobs --------------------------
(*
 * TLA+ specification of the Harness background JobRegistry (in-memory table,
 * atomic disk metadata, monitor tasks, external kill, refresh_job_meta, and
 * cleanup_all), run_goal_with_images, and the headless --goal CLI runner
 * (SIGINT handling, interactive stdin approval, goal_rx vs actor.snapshot()
 * ordering, and MCP/Job shutdown across all exit paths).
 *
 * Source files modeled:
 *   - crates/harness-agent/src/tool/jobs/registry.rs (JobRegistry, spawn,
 *       monitor task, has_running, wait_all, cleanup_all)
 *   - crates/harness-agent/src/tool/jobs/meta.rs (JobState #[serde(untagged)],
 *       refresh_job_meta, write_meta_atomic_in)
 *   - crates/harness-agent/src/tool/jobs/job_log.rs (kill_job_in, wait_job_in)
 *   - crates/harness-agent/src/agent/tools.rs (notify_finished_jobs)
 *   - crates/harness-agent/src/agent/goal.rs (run_goal_with_images, verify_code)
 *   - crates/harness/src/goal.rs (run_headless_goal, SIGINT, goal_rx, snapshot)
 *   - crates/harness/src/main.rs (early exit(2) after MCP init at L356, L395)
 *
 * BugMode values:
 *   - "None": target sound specification (all invariants & liveness hold).
 *   - "StaleJobRegistry": models registry.rs:151 never updating self.jobs from
 *       Running -> terminal, causing tools.rs:584-585 disk clobbering, repeated
 *       JobFinished events, and goal.rs:221 stall-bypass livelock.
 *   - "KilledSerdeCollapse": models meta.rs:16-21 #[serde(untagged)] unit
 *       variants collapsing JobState::Killed into TimedOut on load.
 *   - "KillMonitorRace": models job_log.rs:88-99 + registry.rs:126-148 where
 *       SIGKILL wakes monitor's owned.wait() and monitor overwrites Killed
 *       on disk with Done { exit_code: None }.
 *   - "RefreshMetaRace": models meta.rs:106-113 refresh_job_meta racing
 *       between OS Exited0 and MonitorRecordExit, writing DoneFail to disk.
 *   - "StdinApprovalBlocksSigint": models crates/harness/src/goal.rs:258-276
 *       awaiting stdin approval inline outside select! with ctrl_c.
 *   - "VerifyBlocksCancel": models agent/goal.rs:171-196 awaiting verify_code
 *       without selecting on agent.cancel.cancelled().
 *   - "HeadlessStaleSnapshotAndExit2": models crates/harness/src/goal.rs:475
 *       reading actor.snapshot() before goal_rx.await AND main.rs:395 calling
 *       std::process::exit(2) without mcp_manager.shutdown().
 *)

EXTENDS Integers, FiniteSets

CONSTANTS
    Jobs,           \* Set of job IDs (e.g., {1, 2})
    MaxGoalIters,   \* Goal iteration cap (e.g., 2)
    IdleLimit,      \* IDLE_GOAL_ROUNDS stall threshold (e.g., 2)
    BugMode         \* "None" | "StaleJobRegistry" | "KilledSerdeCollapse"
                    \* | "KillMonitorRace" | "RefreshMetaRace"
                    \* | "StdinApprovalBlocksSigint" | "VerifyBlocksCancel"
                    \* | "HeadlessStaleSnapshotAndExit2"

ASSUME IsFiniteSet(Jobs) /\ Jobs /= {}
ASSUME MaxGoalIters \in Nat /\ MaxGoalIters >= 1
ASSUME IdleLimit \in Nat /\ IdleLimit >= 1
ASSUME BugMode \in {"None", "StaleJobRegistry", "KilledSerdeCollapse",
                    "KillMonitorRace", "RefreshMetaRace",
                    "StdinApprovalBlocksSigint", "VerifyBlocksCancel",
                    "HeadlessStaleSnapshotAndExit2"}

OsStates == {"NotSpawned", "Running", "Exited0", "ExitedFail", "KilledSig"}
JobStates == {"None", "Running", "Done0", "DoneFail", "TimedOut", "Killed"}
TerminalJobStates == {"Done0", "DoneFail", "TimedOut", "Killed"}

VARIABLES
    osState,             \* [Jobs -> OsStates]
    diskState,           \* [Jobs -> JobStates]
    memState,            \* [Jobs -> JobStates] (JobRegistry.jobs in memory)
    monitorDone,         \* [Jobs -> BOOLEAN] (monitor task wrote terminal state)
    killPendingWrite,    \* [Jobs -> BOOLEAN] (external kill signaled OS, writing disk)
    wasExternallyKilled, \* [Jobs -> BOOLEAN]
    notifiedCount,       \* [Jobs -> 0..3] (AgentEvent::JobFinished emissions)
    goalPhase,           \* "InitCheck" | "Iterating" | "AwaitStdinApproval"
                         \* | "Verifying" | "WaitJobsCycle" | "Finishing"
                         \* | "Completed" | "Blocked" | "Interrupted" | "StartupError"
    iter,                \* 0..MaxGoalIters
    idleRounds,          \* 0..IdleLimit
    askedApprovalThisIter, \* At most one stdin approval prompt per iteration (prevents artificial infinite prompt loop)
    sigint,              \* Ctrl+C delivered to headless runner
    actorSnapshotFresh,  \* Actor finished refresh_snapshot() & sent goal_rx
    headlessReadFresh,   \* Headless trail reader observed fresh post-goal snapshot
    mcpShutdown,         \* mcp_manager.shutdown().await ran before process exit
    exitCode             \* -1 (running) | 0 | 1 | 2 | 130

vars == <<
    osState, diskState, memState, monitorDone, killPendingWrite,
    wasExternallyKilled, notifiedCount, goalPhase, iter, idleRounds,
    askedApprovalThisIter, sigint, actorSnapshotFresh, headlessReadFresh,
    mcpShutdown, exitCode
>>

TypeOK ==
    /\ osState \in [Jobs -> OsStates]
    /\ diskState \in [Jobs -> JobStates]
    /\ memState \in [Jobs -> JobStates]
    /\ monitorDone \in [Jobs -> BOOLEAN]
    /\ killPendingWrite \in [Jobs -> BOOLEAN]
    /\ wasExternallyKilled \in [Jobs -> BOOLEAN]
    /\ notifiedCount \in [Jobs -> 0..3]
    /\ goalPhase \in {"InitCheck", "Iterating", "AwaitStdinApproval",
                      "Verifying", "WaitJobsCycle", "Finishing",
                      "Completed", "Blocked", "Interrupted", "StartupError"}
    /\ iter \in 0..MaxGoalIters
    /\ idleRounds \in 0..IdleLimit
    /\ askedApprovalThisIter \in BOOLEAN
    /\ sigint \in BOOLEAN
    /\ actorSnapshotFresh \in BOOLEAN
    /\ headlessReadFresh \in BOOLEAN
    /\ mcpShutdown \in BOOLEAN
    /\ exitCode \in {-1, 0, 1, 2, 130}

Init ==
    /\ osState = [j \in Jobs |-> "NotSpawned"]
    /\ diskState = [j \in Jobs |-> "None"]
    /\ memState = [j \in Jobs |-> "None"]
    /\ monitorDone = [j \in Jobs |-> FALSE]
    /\ killPendingWrite = [j \in Jobs |-> FALSE]
    /\ wasExternallyKilled = [j \in Jobs |-> FALSE]
    /\ notifiedCount = [j \in Jobs |-> 0]
    /\ goalPhase = "InitCheck"
    /\ iter = 0
    /\ idleRounds = 0
    /\ askedApprovalThisIter = FALSE
    /\ sigint = FALSE
    /\ actorSnapshotFresh = FALSE
    /\ headlessReadFresh = TRUE
    /\ mcpShutdown = FALSE
    /\ exitCode = -1

TerminalGoalPhases == {"Completed", "Blocked", "Interrupted", "StartupError"}
HasRunningMem == \E j \in Jobs : memState[j] = "Running"
HasRunningOs  == \E j \in Jobs : osState[j] = "Running"

CleanupAllOs ==
    osState' = [j \in Jobs |->
        IF osState[j] = "Running" THEN "KilledSig" ELSE osState[j]]

\* CLI startup validates --image after MCP init (main.rs:356, 395)
StartupCheck(ok) ==
    /\ goalPhase = "InitCheck"
    /\ ok \in BOOLEAN
    /\ IF ok
       THEN /\ goalPhase' = "Iterating"
            /\ UNCHANGED <<mcpShutdown, exitCode>>
       ELSE /\ goalPhase' = "StartupError"
            /\ exitCode' = 2
            /\ mcpShutdown' = (BugMode /= "HeadlessStaleSnapshotAndExit2")
    /\ UNCHANGED <<osState, diskState, memState, monitorDone, killPendingWrite,
                   wasExternallyKilled, notifiedCount, iter, idleRounds,
                   askedApprovalThisIter, sigint, actorSnapshotFresh, headlessReadFresh>>

\* Spawn a new background job during an active goal iteration
SpawnJob(j) ==
    /\ goalPhase = "Iterating"
    /\ ~sigint
    /\ osState[j] = "NotSpawned"
    /\ osState' = [osState EXCEPT ![j] = "Running"]
    /\ diskState' = [diskState EXCEPT ![j] = "Running"]
    /\ memState' = [memState EXCEPT ![j] = "Running"]
    /\ UNCHANGED <<monitorDone, killPendingWrite, wasExternallyKilled,
                   notifiedCount, goalPhase, iter, idleRounds,
                   askedApprovalThisIter, sigint, actorSnapshotFresh,
                   headlessReadFresh, mcpShutdown, exitCode>>

\* OS process exits naturally (0 or non-zero)
OsProcessExits(j, ok) ==
    /\ osState[j] = "Running"
    /\ ok \in BOOLEAN
    /\ osState' = [osState EXCEPT ![j] = IF ok THEN "Exited0" ELSE "ExitedFail"]
    /\ UNCHANGED <<diskState, memState, monitorDone, killPendingWrite,
                   wasExternallyKilled, notifiedCount, goalPhase, iter,
                   idleRounds, askedApprovalThisIter, sigint, actorSnapshotFresh,
                   headlessReadFresh, mcpShutdown, exitCode>>

\* Per-job Tokio monitor observes process exit (including KilledSig!) and writes disk.
\* Notice memState stays Running until NotifyFinishedJobs reconciles it -> exercises NotifyFinishedJobs!
MonitorRecordExit(j) ==
    /\ osState[j] \in {"Exited0", "ExitedFail", "KilledSig"}
    /\ ~monitorDone[j]
    /\ diskState[j] /= "None"
    /\ monitorDone' = [monitorDone EXCEPT ![j] = TRUE]
    /\ LET nextSt == IF osState[j] = "Exited0" THEN "Done0" ELSE "DoneFail"
       IN IF BugMode = "KillMonitorRace"
          THEN \* Bug (registry.rs:126-148): unconditionally overwrites disk even if Killed!
               diskState' = [diskState EXCEPT ![j] = nextSt]
          ELSE \* Target: never overwrite an existing terminal state (e.g. Killed/TimedOut)
               diskState' = IF diskState[j] = "Running"
                            THEN [diskState EXCEPT ![j] = nextSt]
                            ELSE diskState
    /\ UNCHANGED <<osState, memState, killPendingWrite, wasExternallyKilled,
                   notifiedCount, goalPhase, iter, idleRounds,
                   askedApprovalThisIter, sigint, actorSnapshotFresh,
                   headlessReadFresh, mcpShutdown, exitCode>>

\* Per-job Tokio monitor hits timeout, kills process group, writes TimedOut
MonitorTimeout(j) ==
    /\ osState[j] = "Running"
    /\ diskState[j] = "Running"
    /\ ~monitorDone[j]
    /\ osState' = [osState EXCEPT ![j] = "KilledSig"]
    /\ diskState' = [diskState EXCEPT ![j] = "TimedOut"]
    /\ monitorDone' = [monitorDone EXCEPT ![j] = TRUE]
    /\ UNCHANGED <<memState, killPendingWrite, wasExternallyKilled,
                   notifiedCount, goalPhase, iter, idleRounds,
                   askedApprovalThisIter, sigint, actorSnapshotFresh,
                   headlessReadFresh, mcpShutdown, exitCode>>

\* External kill_job_in Step 1: send SIGKILL to process group
ExternalKillSignal(j) ==
    /\ osState[j] = "Running"
    /\ ~killPendingWrite[j]
    /\ osState' = [osState EXCEPT ![j] = "KilledSig"]
    /\ killPendingWrite' = [killPendingWrite EXCEPT ![j] = TRUE]
    /\ wasExternallyKilled' = [wasExternallyKilled EXCEPT ![j] = TRUE]
    /\ UNCHANGED <<diskState, memState, monitorDone, notifiedCount, goalPhase,
                   iter, idleRounds, askedApprovalThisIter, sigint,
                   actorSnapshotFresh, headlessReadFresh, mcpShutdown, exitCode>>

\* External kill_job_in Step 2: write Killed metadata (collapses to TimedOut under serde bug)
ExternalKillWrite(j) ==
    /\ killPendingWrite[j]
    /\ killPendingWrite' = [killPendingWrite EXCEPT ![j] = FALSE]
    /\ LET persisted == IF BugMode = "KilledSerdeCollapse" THEN "TimedOut" ELSE "Killed"
       IN diskState' = [diskState EXCEPT ![j] = persisted]
    /\ UNCHANGED <<osState, memState, monitorDone, wasExternallyKilled,
                   notifiedCount, goalPhase, iter, idleRounds,
                   askedApprovalThisIter, sigint, actorSnapshotFresh,
                   headlessReadFresh, mcpShutdown, exitCode>>

\* refresh_job_meta called while OS already exited but before MonitorRecordExit writes disk
RefreshRaceCheck(j) ==
    /\ goalPhase = "Iterating"
    /\ ~sigint
    /\ osState[j] = "Exited0"
    /\ diskState[j] = "Running"
    /\ ~monitorDone[j]
    /\ IF BugMode = "RefreshMetaRace"
       THEN \* Bug (meta.rs:106-113): writes DoneFail before monitor records Exited0!
            diskState' = [diskState EXCEPT ![j] = "DoneFail"]
       ELSE \* Target: refresh_job_meta_settled waits for monitor write rather than clobbering
            UNCHANGED diskState
    /\ UNCHANGED <<osState, memState, monitorDone, killPendingWrite,
                   wasExternallyKilled, notifiedCount, goalPhase, iter,
                   idleRounds, askedApprovalThisIter, sigint, actorSnapshotFresh,
                   headlessReadFresh, mcpShutdown, exitCode>>

\* notify_finished_jobs reconciles memState against authoritative diskState and emits JobFinished once
NotifyFinishedJobs(j) ==
    /\ goalPhase = "Iterating"
    /\ ~sigint
    /\ memState[j] = "Running"
    /\ osState[j] /= "Running"
    /\ diskState[j] \in TerminalJobStates
    /\ ~killPendingWrite[j]
    /\ notifiedCount[j] < 3
    /\ IF BugMode = "StaleJobRegistry"
       THEN \* Bug (tools.rs:584-585): passes stale Running copy to refresh_job_meta, clobbering disk!
            /\ diskState' = [diskState EXCEPT ![j] = "DoneFail"]
            /\ notifiedCount' = [notifiedCount EXCEPT ![j] = @ + 1]
            /\ UNCHANGED memState
       ELSE \* Target: syncs memState := diskState and emits JobFinished exactly once
            /\ memState' = [memState EXCEPT ![j] = diskState[j]]
            /\ notifiedCount' = [notifiedCount EXCEPT ![j] = @ + 1]
            /\ UNCHANGED diskState
    /\ UNCHANGED <<osState, monitorDone, killPendingWrite, wasExternallyKilled,
                   goalPhase, iter, idleRounds, askedApprovalThisIter, sigint,
                   actorSnapshotFresh, headlessReadFresh, mcpShutdown, exitCode>>

\* Headless goal asks for interactive approval on stdin (bounded once per iteration)
EnterStdinApproval ==
    /\ goalPhase = "Iterating"
    /\ ~sigint
    /\ ~askedApprovalThisIter
    /\ askedApprovalThisIter' = TRUE
    /\ goalPhase' = "AwaitStdinApproval"
    /\ UNCHANGED <<osState, diskState, memState, monitorDone, killPendingWrite,
                   wasExternallyKilled, notifiedCount, iter, idleRounds, sigint,
                   actorSnapshotFresh, headlessReadFresh, mcpShutdown, exitCode>>

\* User presses Enter on stdin (NOT fair when sigint is TRUE, testing interruptibility!)
ResolveStdinApproval ==
    /\ goalPhase = "AwaitStdinApproval"
    /\ goalPhase' = "Iterating"
    /\ UNCHANGED <<osState, diskState, memState, monitorDone, killPendingWrite,
                   wasExternallyKilled, notifiedCount, iter, idleRounds,
                   askedApprovalThisIter, sigint, actorSnapshotFresh,
                   headlessReadFresh, mcpShutdown, exitCode>>

\* Goal turn emits Complete signal -> enters verify_code phase
GoalEmitComplete ==
    /\ goalPhase = "Iterating"
    /\ ~sigint
    /\ iter < MaxGoalIters
    /\ iter' = iter + 1
    /\ goalPhase' = "Verifying"
    /\ UNCHANGED <<osState, diskState, memState, monitorDone, killPendingWrite,
                   wasExternallyKilled, notifiedCount, idleRounds,
                   askedApprovalThisIter, sigint, actorSnapshotFresh,
                   headlessReadFresh, mcpShutdown, exitCode>>

\* verify_code passes -> enters Finishing (actor refreshes snapshot, headless awaits goal_rx)
VerifyPass ==
    /\ goalPhase = "Verifying"
    /\ ~sigint
    /\ goalPhase' = "Finishing"
    /\ actorSnapshotFresh' = FALSE
    /\ CleanupAllOs
    /\ UNCHANGED <<diskState, memState, monitorDone, killPendingWrite,
                   wasExternallyKilled, notifiedCount, iter, idleRounds,
                   askedApprovalThisIter, sigint, headlessReadFresh, mcpShutdown,
                   exitCode>>

\* verify_code fails -> re-prompt next iteration (or hit MaxGoalIters -> Blocked)
VerifyFail ==
    /\ goalPhase = "Verifying"
    /\ ~sigint
    /\ IF iter >= MaxGoalIters
       THEN /\ goalPhase' = "Blocked"
            /\ exitCode' = 1
            /\ mcpShutdown' = TRUE
            /\ CleanupAllOs
            /\ UNCHANGED <<idleRounds, askedApprovalThisIter>>
       ELSE /\ goalPhase' = "Iterating"
            /\ idleRounds' = 0
            /\ askedApprovalThisIter' = FALSE
            /\ UNCHANGED <<osState, mcpShutdown, exitCode>>
    /\ UNCHANGED <<diskState, memState, monitorDone, killPendingWrite,
                   wasExternallyKilled, notifiedCount, iter, sigint,
                   actorSnapshotFresh, headlessReadFresh>>

\* Actor finishes refresh_snapshot() and sends GoalOutcome on goal_rx
ActorRefreshAndSendOutcome ==
    /\ goalPhase = "Finishing"
    /\ ~actorSnapshotFresh
    /\ actorSnapshotFresh' = TRUE
    /\ UNCHANGED <<osState, diskState, memState, monitorDone, killPendingWrite,
                   wasExternallyKilled, notifiedCount, goalPhase, iter,
                   idleRounds, askedApprovalThisIter, sigint, headlessReadFresh,
                   mcpShutdown, exitCode>>

\* Headless CLI reads actor.snapshot() for goal trail and exits 0
HeadlessFinishGoal ==
    /\ goalPhase = "Finishing"
    /\ (actorSnapshotFresh \/ BugMode = "HeadlessStaleSnapshotAndExit2")
    /\ headlessReadFresh' = actorSnapshotFresh
    /\ goalPhase' = "Completed"
    /\ exitCode' = 0
    /\ mcpShutdown' = TRUE
    /\ UNCHANGED <<osState, diskState, memState, monitorDone, killPendingWrite,
                   wasExternallyKilled, notifiedCount, iter, idleRounds,
                   askedApprovalThisIter, sigint, actorSnapshotFresh>>

\* Goal turn ends without signal: wait on running jobs, else increment idle_rounds -> Blocked
GoalIdleTurn ==
    /\ goalPhase = "Iterating"
    /\ ~sigint
    /\ IF HasRunningMem
       THEN /\ ~HasRunningOs
            /\ \A j \in Jobs : ~killPendingWrite[j]
            /\ goalPhase' = "WaitJobsCycle"
            /\ UNCHANGED <<osState, memState, idleRounds, iter,
                           askedApprovalThisIter, mcpShutdown, exitCode>>
       ELSE IF idleRounds + 1 >= IdleLimit \/ iter + 1 >= MaxGoalIters
       THEN /\ goalPhase' = "Blocked"
            /\ exitCode' = 1
            /\ mcpShutdown' = TRUE
            /\ idleRounds' = IF idleRounds + 1 <= IdleLimit THEN idleRounds + 1 ELSE IdleLimit
            /\ iter' = IF iter + 1 <= MaxGoalIters THEN iter + 1 ELSE MaxGoalIters
            /\ CleanupAllOs
            /\ UNCHANGED <<memState, askedApprovalThisIter>>
       ELSE /\ idleRounds' = idleRounds + 1
            /\ iter' = iter + 1
            /\ askedApprovalThisIter' = FALSE
            /\ UNCHANGED <<osState, memState, goalPhase, mcpShutdown, exitCode>>
    /\ UNCHANGED <<diskState, monitorDone, killPendingWrite, wasExternallyKilled,
                   notifiedCount, sigint, actorSnapshotFresh, headlessReadFresh>>

\* Non-stuttering return from wait_all: reconciles memState in target mode; loops infinitely in StaleJobRegistry!
FinishWaitJobsCycle ==
    /\ goalPhase = "WaitJobsCycle"
    /\ goalPhase' = "Iterating"
    /\ IF BugMode = "StaleJobRegistry"
       THEN UNCHANGED memState
       ELSE memState' = [j \in Jobs |->
               IF memState[j] = "Running" /\ diskState[j] \in TerminalJobStates
               THEN diskState[j] ELSE memState[j]]
    /\ UNCHANGED <<osState, diskState, monitorDone, killPendingWrite,
                   wasExternallyKilled, notifiedCount, iter, idleRounds,
                   askedApprovalThisIter, sigint, actorSnapshotFresh,
                   headlessReadFresh, mcpShutdown, exitCode>>

\* SIGINT arrives during headless goal execution
SigintArrive ==
    /\ goalPhase \in {"Iterating", "AwaitStdinApproval", "Verifying", "WaitJobsCycle"}
    /\ ~sigint
    /\ sigint' = TRUE
    /\ UNCHANGED <<osState, diskState, memState, monitorDone, killPendingWrite,
                   wasExternallyKilled, notifiedCount, goalPhase, iter,
                   idleRounds, askedApprovalThisIter, actorSnapshotFresh,
                   headlessReadFresh, mcpShutdown, exitCode>>

\* Headless runner handles SIGINT -> cleans up child process groups & MCP, exits 130
HandleSigint ==
    /\ sigint
    /\ goalPhase \in {"Iterating", "AwaitStdinApproval", "Verifying", "WaitJobsCycle"}
    /\ ~(BugMode = "StdinApprovalBlocksSigint" /\ goalPhase = "AwaitStdinApproval")
    /\ ~(BugMode = "VerifyBlocksCancel" /\ goalPhase = "Verifying")
    /\ goalPhase' = "Interrupted"
    /\ exitCode' = 130
    /\ mcpShutdown' = TRUE
    /\ CleanupAllOs
    /\ UNCHANGED <<diskState, memState, monitorDone, killPendingWrite,
                   wasExternallyKilled, notifiedCount, iter, idleRounds,
                   askedApprovalThisIter, sigint, actorSnapshotFresh,
                   headlessReadFresh>>

Quiescent ==
    /\ (goalPhase \in TerminalGoalPhases
        \/ (BugMode = "VerifyBlocksCancel" /\ goalPhase = "Verifying" /\ sigint))
    /\ UNCHANGED vars

Next ==
    \/ \E ok \in BOOLEAN : StartupCheck(ok)
    \/ \E j \in Jobs : SpawnJob(j)
    \/ \E j \in Jobs, ok \in BOOLEAN : OsProcessExits(j, ok)
    \/ \E j \in Jobs : MonitorRecordExit(j)
    \/ \E j \in Jobs : MonitorTimeout(j)
    \/ \E j \in Jobs : ExternalKillSignal(j)
    \/ \E j \in Jobs : ExternalKillWrite(j)
    \/ \E j \in Jobs : RefreshRaceCheck(j)
    \/ \E j \in Jobs : NotifyFinishedJobs(j)
    \/ EnterStdinApproval
    \/ ResolveStdinApproval
    \/ GoalEmitComplete
    \/ VerifyPass
    \/ VerifyFail
    \/ ActorRefreshAndSendOutcome
    \/ HeadlessFinishGoal
    \/ GoalIdleTurn
    \/ FinishWaitJobsCycle
    \/ SigintArrive
    \/ HandleSigint
    \/ Quiescent

\* Note: GoalEmitComplete is NOT forced by fairness so pure-idle runs must terminate!
\* ResolveStdinApproval is only fair when ~sigint so SIGINT liveness never cheats via user Enter.
Fairness ==
    /\ WF_vars(StartupCheck(TRUE) \/ StartupCheck(FALSE))
    /\ \A j \in Jobs : WF_vars(OsProcessExits(j, TRUE) \/ OsProcessExits(j, FALSE) \/ MonitorTimeout(j))
    /\ \A j \in Jobs : WF_vars(MonitorRecordExit(j))
    /\ \A j \in Jobs : WF_vars(ExternalKillWrite(j))
    /\ \A j \in Jobs : WF_vars(NotifyFinishedJobs(j))
    /\ WF_vars(GoalIdleTurn)
    /\ WF_vars(FinishWaitJobsCycle)
    /\ WF_vars(VerifyPass \/ VerifyFail)
    /\ WF_vars(ActorRefreshAndSendOutcome)
    /\ WF_vars(HeadlessFinishGoal)
    /\ WF_vars(HandleSigint)
    /\ WF_vars(~sigint /\ ResolveStdinApproval)

Spec == Init /\ [][Next]_vars /\ Fairness

-----------------------------------------------------------------------------
\* Safety Invariants

\* AgentEvent::JobFinished is emitted at most once per background job
NotifyAtMostOnce ==
    \A j \in Jobs : notifiedCount[j] <= 1

\* Successful OS exit is never overwritten with DoneFail on disk
DiskExit0NotClobbered ==
    \A j \in Jobs : (osState[j] = "Exited0" /\ diskState[j] \in TerminalJobStates)
                    => diskState[j] = "Done0"

\* External kill is preserved as Killed on disk (never collapsed to TimedOut or overwritten by monitor)
ExternalKillPreserved ==
    \A j \in Jobs : (wasExternallyKilled[j] /\ ~killPendingWrite[j]) => diskState[j] = "Killed"

\* No OS background job survives after goal terminates
NoOrphanProcessesOnExit ==
    goalPhase \in TerminalGoalPhases => ~HasRunningOs

\* Every CLI exit path (including exit(2)) shuts down MCP and reads fresh snapshots
HeadlessExitClean ==
    /\ (goalPhase \in TerminalGoalPhases => mcpShutdown)
    /\ headlessReadFresh

\* Liveness Properties

\* Ctrl+C always interrupts the goal promptly (even during stdin approval or verify_code)
SigintEventuallyInterrupts ==
    [](sigint => <>(goalPhase \in TerminalGoalPhases))

\* Goal always reaches a true terminal phase (no stale-job livelock)
GoalEventuallyTerminates ==
    <>(goalPhase \in TerminalGoalPhases)

=============================================================================
