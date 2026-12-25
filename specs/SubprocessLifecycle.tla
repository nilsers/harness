------------------------ MODULE SubprocessLifecycle ------------------------
(*
 * TLA+ specification of sandboxed subprocess execution, process-group
 * isolation (ProcessGroupKillGuard), dual-pipe (stdout + stderr) bounded
 * draining, chunk forwarding (fwd_task), OS pipe-buffer deadlock avoidance,
 * timeout teardown, and cancellation across ALL execution/drain phases.
 *
 * Source files modeled:
 *   - crates/harness-agent/src/tool/subprocess.rs (ProcessGroupKillGuard,
 *       read_bounded_output, run_subprocess at L101-L392)
 *   - crates/harness-code/src/process.rs (configure_sandboxed_command,
 *       kill_process_group at L48-L72)
 *   - crates/harness-agent/src/agent/tools.rs (ToolKind::Bash chunk_tx /
 *       fwd_task at L250-L270)
 *   - crates/harness-code/src/files.rs (run_captured wait-before-drain pipe
 *       deadlock at L285-L327)
 *   - crates/harness-agent/src/agent/goal.rs:181 & components/runner.rs:142
 *       (kill_process_group_on_drop: false callers)
 *
 * BugMode values:
 *   - "None": target sound specification (all invariants & liveness hold).
 *   - "DetachedPipeHangsFwd": models subprocess.rs:375-384 dropping JoinHandles
 *       on 250ms drain timeout without aborting stdout_task/stderr_task,
 *       keeping chunk_tx clones alive and hanging tools.rs:268 fwd_task.await.
 *   - "DisarmBeforeKillLeak": models subprocess.rs:361 calling guard.disarm()
 *       before kill_process_group(&mut child).await (L370), leaking
 *       grandchildren if cancelled during teardown.
 *   - "CancelDropLeaksTasks": models subprocess.rs:344-354 + tools.rs:253
 *       detached stdout_task/stderr_task/fwd_task surviving future drop when
 *       cancelled during DrainingPipes or AwaitFwd (or with killOnDrop=FALSE).
 *   - "PipeBufferDeadlock": models crates/harness-code/src/files.rs:285-327
 *       (and scip/indexer.rs:300-333) awaiting child.wait() before draining
 *       piped stdout/stderr so a verbose child blocks forever until timeout.
 *)

EXTENDS Integers

CONSTANTS
    BugMode   \* "None" | "DetachedPipeHangsFwd" | "DisarmBeforeKillLeak"
              \* | "CancelDropLeaksTasks" | "PipeBufferDeadlock"

ASSUME BugMode \in {"None", "DetachedPipeHangsFwd", "DisarmBeforeKillLeak",
                    "CancelDropLeaksTasks", "PipeBufferDeadlock"}

VARIABLES
    callerPhase,       \* "Idle" | "Running" | "KillingGroup" | "DrainingPipes"
                       \* | "AwaitFwd" | "Done"
    childAlive,        \* Direct subprocess child alive
    grandchildAlive,   \* Background grandchild in same process group holding pipes open
    childBlockedPipe,  \* Verbose child blocked in write() on full OS pipe buffer
    guardArmed,        \* ProcessGroupKillGuard armed to SIGKILL -pgid on Drop
    stdoutTask,        \* "Idle" | "Reading" | "Done" | "Aborted"
    stderrTask,        \* "Idle" | "Reading" | "Done" | "Aborted"
    callerHoldsTx,     \* Caller still holds its copy of chunk_tx
    fwdTask,           \* "Idle" | "Draining" | "Done" | "Aborted"
    timedOut,          \* Execution hit timeout_secs
    cancelled          \* Caller future cancelled / dropped

vars == <<
    callerPhase, childAlive, grandchildAlive, childBlockedPipe, guardArmed,
    stdoutTask, stderrTask, callerHoldsTx, fwdTask, timedOut, cancelled
>>

TypeOK ==
    /\ callerPhase \in {"Idle", "Running", "KillingGroup", "DrainingPipes",
                        "AwaitFwd", "Done"}
    /\ childAlive \in BOOLEAN
    /\ grandchildAlive \in BOOLEAN
    /\ childBlockedPipe \in BOOLEAN
    /\ guardArmed \in BOOLEAN
    /\ stdoutTask \in {"Idle", "Reading", "Done", "Aborted"}
    /\ stderrTask \in {"Idle", "Reading", "Done", "Aborted"}
    /\ callerHoldsTx \in BOOLEAN
    /\ fwdTask \in {"Idle", "Draining", "Done", "Aborted"}
    /\ timedOut \in BOOLEAN
    /\ cancelled \in BOOLEAN

Init ==
    /\ callerPhase = "Idle"
    /\ childAlive = FALSE
    /\ grandchildAlive = FALSE
    /\ childBlockedPipe = FALSE
    /\ guardArmed = FALSE
    /\ stdoutTask = "Idle"
    /\ stderrTask = "Idle"
    /\ callerHoldsTx = FALSE
    /\ fwdTask = "Idle"
    /\ timedOut = FALSE
    /\ cancelled = FALSE

\* Spawn subprocess in its own process group with concurrent pipe readers (unless PipeBufferDeadlock)
SpawnSubprocess(spawnsGrandchild, verboseOutput) ==
    /\ callerPhase = "Idle"
    /\ spawnsGrandchild \in BOOLEAN
    /\ verboseOutput \in BOOLEAN
    /\ callerPhase' = "Running"
    /\ childAlive' = TRUE
    /\ grandchildAlive' = spawnsGrandchild
    /\ guardArmed' = TRUE
    /\ IF BugMode = "PipeBufferDeadlock"
       THEN \* Bug (files.rs:285-327): does NOT read pipes until after child.wait()!
            /\ stdoutTask' = "Idle"
            /\ stderrTask' = "Idle"
            /\ childBlockedPipe' = verboseOutput
       ELSE \* Target: spawns concurrent stdout_task & stderr_task draining pipes
            /\ stdoutTask' = "Reading"
            /\ stderrTask' = "Reading"
            /\ childBlockedPipe' = FALSE
    /\ callerHoldsTx' = TRUE
    /\ fwdTask' = "Draining"
    /\ UNCHANGED <<timedOut, cancelled>>

\* Direct child exits normally (cannot exit if blocked on full unread OS pipe buffer!)
ChildExitsNormally ==
    /\ callerPhase = "Running"
    /\ childAlive
    /\ ~childBlockedPipe
    /\ childAlive' = FALSE
    /\ guardArmed' = FALSE
    /\ callerPhase' = "DrainingPipes"
    /\ UNCHANGED <<grandchildAlive, childBlockedPipe, stdoutTask, stderrTask,
                   callerHoldsTx, fwdTask, timedOut, cancelled>>

\* Timeout fires -> enter kill_process_group phase
TimeoutFires ==
    /\ callerPhase = "Running"
    /\ ~childBlockedPipe \/ BugMode /= "PipeBufferDeadlock"
    /\ timedOut' = TRUE
    /\ callerPhase' = "KillingGroup"
    /\ guardArmed' = IF BugMode = "DisarmBeforeKillLeak" THEN FALSE ELSE TRUE
    /\ UNCHANGED <<childAlive, grandchildAlive, childBlockedPipe, stdoutTask,
                   stderrTask, callerHoldsTx, fwdTask, cancelled>>

\* kill_process_group kills both child and grandchild, then disarms guard
CompleteKillGroup ==
    /\ callerPhase = "KillingGroup"
    /\ childAlive' = FALSE
    /\ grandchildAlive' = FALSE
    /\ childBlockedPipe' = FALSE
    /\ guardArmed' = FALSE
    /\ callerPhase' = "DrainingPipes"
    /\ UNCHANGED <<stdoutTask, stderrTask, callerHoldsTx, fwdTask, timedOut, cancelled>>

\* Pipe readers reach EOF once neither child nor grandchild holds stdout/stderr open
PipesReachEof ==
    /\ (stdoutTask = "Reading" \/ stderrTask = "Reading")
    /\ ~childAlive
    /\ ~grandchildAlive
    /\ stdoutTask' = IF stdoutTask = "Reading" THEN "Done" ELSE stdoutTask
    /\ stderrTask' = IF stderrTask = "Reading" THEN "Done" ELSE stderrTask
    /\ UNCHANGED <<callerPhase, childAlive, grandchildAlive, childBlockedPipe,
                   guardArmed, callerHoldsTx, fwdTask, timedOut, cancelled>>

\* Drain phase finishes cleanly on EOF, or hits 250ms drain timeout
FinishDrainPipes ==
    /\ callerPhase = "DrainingPipes"
    /\ callerHoldsTx' = FALSE
    /\ callerPhase' = "AwaitFwd"
    /\ IF stdoutTask \in {"Done", "Idle"} /\ stderrTask \in {"Done", "Idle"}
       THEN UNCHANGED <<stdoutTask, stderrTask>>
       ELSE IF BugMode = "DetachedPipeHangsFwd"
       THEN \* Bug (subprocess.rs:375-384): drops JoinHandles without abort(), keeping chunk_tx alive!
            UNCHANGED <<stdoutTask, stderrTask>>
       ELSE \* Target: abort() both reader JoinHandles so chunk_tx drops immediately
            /\ stdoutTask' = IF stdoutTask = "Reading" THEN "Aborted" ELSE stdoutTask
            /\ stderrTask' = IF stderrTask = "Reading" THEN "Aborted" ELSE stderrTask
    /\ UNCHANGED <<childAlive, grandchildAlive, childBlockedPipe, guardArmed,
                   fwdTask, timedOut, cancelled>>

\* fwd_task completes only when ALL chunk_tx clones are dropped
FwdTaskCompletes ==
    /\ fwdTask = "Draining"
    /\ ~callerHoldsTx
    /\ stdoutTask /= "Reading"
    /\ stderrTask /= "Reading"
    /\ fwdTask' = "Done"
    /\ UNCHANGED <<callerPhase, childAlive, grandchildAlive, childBlockedPipe,
                   guardArmed, stdoutTask, stderrTask, callerHoldsTx, timedOut,
                   cancelled>>

\* execute_builtin_tool_call returns once fwd_task.await resolves
CallerFinishes ==
    /\ callerPhase = "AwaitFwd"
    /\ fwdTask = "Done"
    /\ callerPhase' = "Done"
    /\ UNCHANGED <<childAlive, grandchildAlive, childBlockedPipe, guardArmed,
                   stdoutTask, stderrTask, callerHoldsTx, fwdTask, timedOut,
                   cancelled>>

\* Caller future cancelled/dropped in ANY active phase (Running, KillingGroup, DrainingPipes, AwaitFwd)
CancelSubprocess ==
    /\ callerPhase \in {"Running", "KillingGroup", "DrainingPipes", "AwaitFwd"}
    /\ cancelled' = TRUE
    /\ childAlive' = FALSE  \* kill_on_drop kills direct child
    /\ childBlockedPipe' = FALSE
    /\ grandchildAlive' = IF guardArmed THEN FALSE ELSE grandchildAlive
    /\ guardArmed' = FALSE
    /\ callerHoldsTx' = FALSE
    /\ IF BugMode = "CancelDropLeaksTasks"
       THEN \* Bug: detached tokio::spawn tasks have no abort-on-drop guard!
            UNCHANGED <<stdoutTask, stderrTask, fwdTask>>
       ELSE \* Target: abort-on-drop guards abort stdout_task, stderr_task, and fwd_task
            /\ stdoutTask' = IF stdoutTask = "Reading" THEN "Aborted" ELSE stdoutTask
            /\ stderrTask' = IF stderrTask = "Reading" THEN "Aborted" ELSE stderrTask
            /\ fwdTask' = IF fwdTask = "Draining" THEN "Aborted" ELSE fwdTask
    /\ callerPhase' = "Done"
    /\ UNCHANGED timedOut

\* Grandchild may eventually exit on its own (NOT given weak fairness: e.g. sleep 3600 &)
GrandchildExitsEventually ==
    /\ grandchildAlive
    /\ grandchildAlive' = FALSE
    /\ UNCHANGED <<callerPhase, childAlive, childBlockedPipe, guardArmed,
                   stdoutTask, stderrTask, callerHoldsTx, fwdTask, timedOut,
                   cancelled>>

Quiescent ==
    /\ (callerPhase = "Done"
        \/ (BugMode = "PipeBufferDeadlock" /\ callerPhase = "Running" /\ childBlockedPipe))
    /\ UNCHANGED vars

Next ==
    \/ \E g, v \in BOOLEAN : SpawnSubprocess(g, v)
    \/ ChildExitsNormally
    \/ TimeoutFires
    \/ CompleteKillGroup
    \/ PipesReachEof
    \/ FinishDrainPipes
    \/ FwdTaskCompletes
    \/ CallerFinishes
    \/ CancelSubprocess
    \/ GrandchildExitsEventually
    \/ Quiescent

Fairness ==
    /\ WF_vars(ChildExitsNormally \/ TimeoutFires)
    /\ WF_vars(CompleteKillGroup)
    /\ WF_vars(PipesReachEof)
    /\ WF_vars(FinishDrainPipes)
    /\ WF_vars(FwdTaskCompletes)
    /\ WF_vars(CallerFinishes)

Spec == Init /\ [][Next]_vars /\ Fairness

-----------------------------------------------------------------------------
\* Safety Invariants

\* Direct child is never left alive once caller reaches Done
NoOrphanOnTimeoutOrKillCancel ==
    (callerPhase = "Done" /\ (timedOut \/ cancelled)) => ~childAlive

\* Timeout (even if cancelled mid-kill) must never leave surviving grandchildren
NoOrphanGrandchildOnDisarm ==
    (callerPhase = "Done" /\ timedOut) => (~childAlive /\ ~grandchildAlive)

\* On cancellation, no background pipe-reader or forwarder task is leaked
NoLeakedTasksOnCancel ==
    (callerPhase = "Done" /\ cancelled) =>
        (stdoutTask /= "Reading" /\ stderrTask /= "Reading" /\ fwdTask \in {"Done", "Aborted"})

\* Liveness Properties

\* Subprocess execution (including fwd_task.await) always terminates cleanly, even with
\* verbose output or a grandchild holding stdout/stderr open indefinitely.
SubprocessAlwaysTerminates ==
    [](callerPhase = "Running" => <>(callerPhase = "Done" /\ fwdTask \in {"Done", "Aborted"}))

=============================================================================
