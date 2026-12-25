-------------------------- MODULE PythonWorkerIpc --------------------------
(*
 * TLA+ specification of the persistent Python REPL worker (execute_code),
 * multi-connection Unix-socket HostIpcServer bridge, approval-gated h.mcp.call
 * dispatch, cancel-drop cleanup of host_active_events and host_tasks_sync,
 * and dual-path TaskStore synchronization (direct tasks tool + Python IPC
 * HostTaskSync + external editor) with FileStamp optimistic concurrency.
 *
 * Source files modeled:
 *   - crates/harness-agent/src/tool/python.rs (PythonSession, execute_with_images)
 *   - crates/harness-agent/src/tool/ipc.rs (HostIpcServer detached tasks, Drop)
 *   - crates/harness-agent/src/agent/ipc_host.rs (HostTaskSync, AgentHostHandler)
 *   - crates/harness-agent/src/agent/tools.rs (ExecuteCode sync & host_active_events)
 *   - crates/harness-agent/src/agent/turn.rs (CancelToken drop on ExecuteCode,
 *       handle_tasks_tool_call)
 *   - crates/harness-agent/src/tasks/mod.rs (TaskStore::save_checked, delete)
 *
 * BugMode values:
 *   - "None": target sound specification (all invariants & liveness hold).
 *   - "ParseErrorNoReset": models python.rs:365-366 returning Err on JSON parse
 *       failure without resetting self.worker = None, shifting later replies.
 *   - "OrphanIpcMcpCall": models ipc.rs:70-96 detached connection task executing
 *       self.mcp.call() after execute_code timed out and killed Python.
 *   - "CancelDropLeaksEventsAndTasks": models turn.rs:1063-1074 + tools.rs:274-303
 *       dropping execute_tool_call on CancelToken before clearing
 *       host_active_events and syncing host_tasks_sync back to agent.tasks.
 *   - "UncheckedTaskClear": models turn.rs:1182 / ipc_host.rs:584 calling
 *       store.delete() on Clear without checking expected_stamp against disk.
 *   - "SaveCheckedToctou": models tasks/mod.rs:703-729 checking stamp and
 *       renaming fixed .md.tmp in two unlocked steps, losing an external edit.
 *)

EXTENDS Integers, FiniteSets

CONSTANTS
    MaxExecs,   \* Number of execute_code calls modeled (e.g., 2)
    MaxStamp,   \* Maximum FileStamp version (e.g., 4)
    BugMode     \* "None" | "ParseErrorNoReset" | "OrphanIpcMcpCall"
                \* | "CancelDropLeaksEventsAndTasks" | "UncheckedTaskClear"
                \* | "SaveCheckedToctou"

ASSUME MaxExecs \in Nat /\ MaxExecs >= 1
ASSUME MaxStamp \in Nat /\ MaxStamp >= 3
ASSUME BugMode \in {"None", "ParseErrorNoReset", "OrphanIpcMcpCall",
                    "CancelDropLeaksEventsAndTasks", "UncheckedTaskClear",
                    "SaveCheckedToctou"}

IpcConns == {1, 2}

VARIABLES
    agentPhase,         \* "Idle" | "RunningPy" | "Done"
    execCount,          \* 0..MaxExecs
    workerAlive,        \* Persistent python3 child alive
    stdoutQueue,        \* Unread lines on Python stdout pipe (0..2)
    replyMisaligned,    \* Agent read a reply belonging to an earlier request
    hostActiveEvents,   \* agent.host_active_events is Some(...)
    ipcState,           \* [IpcConns -> {"Idle", "AwaitMcpApproval", "ExecMcp",
                        \*               "TaskLoaded", "TaskChecked"}]
    ipcEpoch,           \* [IpcConns -> 0..MaxExecs]
    ipcLoadedStamp,     \* [IpcConns -> 0..MaxStamp]
    timedOutOrCancelled,\* Current execute_code call timed out or cancelled
    diskStamp,          \* Authoritative on-disk TaskStore FileStamp
    diskWriteLock,      \* Target flock held between stamp check and rename
    extEditStamp,       \* Most recent external edit stamp (0 if none)
    extEditOverwritten, \* External edit at extEditStamp was overwritten without being observed
    hostSyncedStamp,    \* HostTaskSync.tasks synced FileStamp
    agentSyncedStamp    \* agent.tasks synced FileStamp

vars == <<
    agentPhase, execCount, workerAlive, stdoutQueue, replyMisaligned,
    hostActiveEvents, ipcState, ipcEpoch, ipcLoadedStamp,
    timedOutOrCancelled, diskStamp, diskWriteLock, extEditStamp,
    extEditOverwritten, hostSyncedStamp, agentSyncedStamp
>>

TypeOK ==
    /\ agentPhase \in {"Idle", "RunningPy", "Done"}
    /\ execCount \in 0..MaxExecs
    /\ workerAlive \in BOOLEAN
    /\ stdoutQueue \in 0..2
    /\ replyMisaligned \in BOOLEAN
    /\ hostActiveEvents \in BOOLEAN
    /\ ipcState \in [IpcConns -> {"Idle", "AwaitMcpApproval", "ExecMcp",
                                  "TaskLoaded", "TaskChecked"}]
    /\ ipcEpoch \in [IpcConns -> 0..MaxExecs]
    /\ ipcLoadedStamp \in [IpcConns -> 0..MaxStamp]
    /\ timedOutOrCancelled \in BOOLEAN
    /\ diskStamp \in 0..MaxStamp
    /\ diskWriteLock \in BOOLEAN
    /\ extEditStamp \in 0..MaxStamp
    /\ extEditOverwritten \in BOOLEAN
    /\ hostSyncedStamp \in 0..MaxStamp
    /\ agentSyncedStamp \in 0..MaxStamp

Init ==
    /\ agentPhase = "Idle"
    /\ execCount = 0
    /\ workerAlive = FALSE
    /\ stdoutQueue = 0
    /\ replyMisaligned = FALSE
    /\ hostActiveEvents = FALSE
    /\ ipcState = [c \in IpcConns |-> "Idle"]
    /\ ipcEpoch = [c \in IpcConns |-> 0]
    /\ ipcLoadedStamp = [c \in IpcConns |-> 0]
    /\ timedOutOrCancelled = FALSE
    /\ diskStamp = 0
    /\ diskWriteLock = FALSE
    /\ extEditStamp = 0
    /\ extEditOverwritten = FALSE
    /\ hostSyncedStamp = 0
    /\ agentSyncedStamp = 0

AllIpcIdle == \A c \in IpcConns : ipcState[c] = "Idle"

\* Direct built-in tasks tool (turn.rs:1116-1231) updates disk & agent.tasks when Idle
DirectTasksToolUpdate ==
    /\ agentPhase = "Idle"
    /\ ~diskWriteLock
    /\ diskStamp < MaxStamp
    /\ diskStamp' = diskStamp + 1
    /\ agentSyncedStamp' = diskStamp + 1
    /\ hostSyncedStamp' = diskStamp + 1
    /\ extEditStamp' = 0
    /\ UNCHANGED <<agentPhase, execCount, workerAlive, stdoutQueue, replyMisaligned,
                   hostActiveEvents, ipcState, ipcEpoch, ipcLoadedStamp,
                   timedOutOrCancelled, diskWriteLock, extEditOverwritten>>

\* Agent starts execute_code (copies agent.tasks -> host_tasks_sync, sets host_active_events)
StartExec ==
    /\ agentPhase = "Idle"
    /\ execCount < MaxExecs
    /\ agentPhase' = "RunningPy"
    /\ execCount' = execCount + 1
    /\ workerAlive' = TRUE
    /\ hostActiveEvents' = TRUE
    /\ hostSyncedStamp' = agentSyncedStamp
    /\ timedOutOrCancelled' = FALSE
    /\ UNCHANGED <<stdoutQueue, replyMisaligned, ipcState, ipcEpoch,
                   ipcLoadedStamp, diskStamp, diskWriteLock, extEditStamp,
                   extEditOverwritten, agentSyncedStamp>>

\* Python emits clean JSON reply
PythonCleanReply ==
    /\ agentPhase = "RunningPy"
    /\ workerAlive
    /\ AllIpcIdle
    /\ IF stdoutQueue > 0
       THEN /\ replyMisaligned' = TRUE
            /\ stdoutQueue' = stdoutQueue - 1
       ELSE /\ replyMisaligned' = replyMisaligned
            /\ stdoutQueue' = 0
    /\ agentPhase' = IF execCount = MaxExecs THEN "Done" ELSE "Idle"
    /\ hostActiveEvents' = FALSE
    /\ agentSyncedStamp' = hostSyncedStamp
    /\ UNCHANGED <<execCount, workerAlive, ipcState, ipcEpoch, ipcLoadedStamp,
                   timedOutOrCancelled, diskStamp, diskWriteLock, extEditStamp,
                   extEditOverwritten, hostSyncedStamp>>

\* Python preload/subprocess pollutes fd 1 -> JSON parse error in execute_with_images
PythonStdoutParseError ==
    /\ agentPhase = "RunningPy"
    /\ workerAlive
    /\ AllIpcIdle
    /\ IF BugMode = "ParseErrorNoReset"
       THEN /\ workerAlive' = TRUE
            /\ stdoutQueue' = IF stdoutQueue < 2 THEN stdoutQueue + 1 ELSE 2
       ELSE /\ workerAlive' = FALSE
            /\ stdoutQueue' = 0
    /\ agentPhase' = IF execCount = MaxExecs THEN "Done" ELSE "Idle"
    /\ hostActiveEvents' = FALSE
    /\ agentSyncedStamp' = hostSyncedStamp
    /\ UNCHANGED <<execCount, replyMisaligned, ipcState, ipcEpoch, ipcLoadedStamp,
                   timedOutOrCancelled, diskStamp, diskWriteLock, extEditStamp,
                   extEditOverwritten, hostSyncedStamp>>

\* Python opens IPC connection c to call h.mcp.call() -> requests approval
IpcStartMcpCall(c) ==
    /\ agentPhase = "RunningPy"
    /\ workerAlive
    /\ ipcState[c] = "Idle"
    /\ ipcState' = [ipcState EXCEPT ![c] = "AwaitMcpApproval"]
    /\ ipcEpoch' = [ipcEpoch EXCEPT ![c] = execCount]
    /\ UNCHANGED <<agentPhase, execCount, workerAlive, stdoutQueue, replyMisaligned,
                   hostActiveEvents, ipcLoadedStamp, timedOutOrCancelled,
                   diskStamp, diskWriteLock, extEditStamp, extEditOverwritten,
                   hostSyncedStamp, agentSyncedStamp>>

\* User approves or declines pending IPC MCP call
IpcRespondMcp(c, approve) ==
    /\ ipcState[c] = "AwaitMcpApproval"
    /\ approve \in BOOLEAN
    /\ IF ~approve
       THEN ipcState' = [ipcState EXCEPT ![c] = "Idle"]
       ELSE IF BugMode = "OrphanIpcMcpCall"
       THEN \* Bug: detached handler executes mcp.call without checking epoch/cancel!
            ipcState' = [ipcState EXCEPT ![c] = "ExecMcp"]
       ELSE IF agentPhase = "RunningPy" /\ ipcEpoch[c] = execCount /\ ~timedOutOrCancelled
       THEN ipcState' = [ipcState EXCEPT ![c] = "ExecMcp"]
       ELSE ipcState' = [ipcState EXCEPT ![c] = "Idle"]
    /\ UNCHANGED <<agentPhase, execCount, workerAlive, stdoutQueue, replyMisaligned,
                   hostActiveEvents, ipcEpoch, ipcLoadedStamp, timedOutOrCancelled,
                   diskStamp, diskWriteLock, extEditStamp, extEditOverwritten,
                   hostSyncedStamp, agentSyncedStamp>>

IpcFinishMcp(c) ==
    /\ ipcState[c] = "ExecMcp"
    /\ ipcState' = [ipcState EXCEPT ![c] = "Idle"]
    /\ UNCHANGED <<agentPhase, execCount, workerAlive, stdoutQueue, replyMisaligned,
                   hostActiveEvents, ipcEpoch, ipcLoadedStamp, timedOutOrCancelled,
                   diskStamp, diskWriteLock, extEditStamp, extEditOverwritten,
                   hostSyncedStamp, agentSyncedStamp>>

\* Python calls h.tasks.* over IPC connection c: step 1 loads current disk stamp
IpcLoadTasks(c) ==
    /\ agentPhase = "RunningPy"
    /\ workerAlive
    /\ ipcState[c] = "Idle"
    /\ ipcState' = [ipcState EXCEPT ![c] = "TaskLoaded"]
    /\ ipcEpoch' = [ipcEpoch EXCEPT ![c] = execCount]
    /\ ipcLoadedStamp' = [ipcLoadedStamp EXCEPT ![c] = diskStamp]
    /\ UNCHANGED <<agentPhase, execCount, workerAlive, stdoutQueue, replyMisaligned,
                   hostActiveEvents, timedOutOrCancelled, diskStamp, diskWriteLock,
                   extEditStamp, extEditOverwritten, hostSyncedStamp, agentSyncedStamp>>

\* External editor or second harness process updates tasks/<session>.md on disk
\* (blocked while target flock diskWriteLock is held during save_checked!)
ExternalTaskEdit ==
    /\ ~diskWriteLock
    /\ diskStamp < MaxStamp
    /\ diskStamp' = diskStamp + 1
    /\ extEditStamp' = diskStamp + 1
    /\ UNCHANGED <<agentPhase, execCount, workerAlive, stdoutQueue, replyMisaligned,
                   hostActiveEvents, ipcState, ipcEpoch, ipcLoadedStamp,
                   timedOutOrCancelled, diskWriteLock, extEditOverwritten,
                   hostSyncedStamp, agentSyncedStamp>>

\* save_checked step 1: check stamp against disk (acquires flock in target; unlocked in SaveCheckedToctou)
IpcCheckTaskStamp(c) ==
    /\ ipcState[c] = "TaskLoaded"
    /\ ~diskWriteLock
    /\ IF ipcLoadedStamp[c] = diskStamp /\ diskStamp < MaxStamp
       THEN /\ ipcState' = [ipcState EXCEPT ![c] = "TaskChecked"]
            /\ diskWriteLock' = (BugMode /= "SaveCheckedToctou")
       ELSE \* Stamp mismatch -> OCC conflict rejected cleanly
            /\ ipcState' = [ipcState EXCEPT ![c] = "Idle"]
            /\ UNCHANGED diskWriteLock
    /\ UNCHANGED <<agentPhase, execCount, workerAlive, stdoutQueue, replyMisaligned,
                   hostActiveEvents, ipcEpoch, ipcLoadedStamp, timedOutOrCancelled,
                   diskStamp, extEditStamp, extEditOverwritten, hostSyncedStamp,
                   agentSyncedStamp>>

\* save_checked step 2: atomic rename commits update and releases flock
IpcRenameTaskCommit(c) ==
    /\ ipcState[c] = "TaskChecked"
    /\ ipcState' = [ipcState EXCEPT ![c] = "Idle"]
    /\ diskWriteLock' = FALSE
    /\ extEditOverwritten' = (extEditOverwritten \/ (extEditStamp > ipcLoadedStamp[c]))
    /\ diskStamp' = IF diskStamp < MaxStamp THEN diskStamp + 1 ELSE MaxStamp
    /\ hostSyncedStamp' = IF diskStamp < MaxStamp THEN diskStamp + 1 ELSE MaxStamp
    /\ UNCHANGED <<agentPhase, execCount, workerAlive, stdoutQueue, replyMisaligned,
                   hostActiveEvents, ipcEpoch, ipcLoadedStamp, timedOutOrCancelled,
                   extEditStamp, agentSyncedStamp>>

\* h.tasks.clear(): target checks stamp; UncheckedTaskClear deletes disk unconditionally!
IpcClearTasks(c) ==
    /\ ipcState[c] = "TaskLoaded"
    /\ ~diskWriteLock
    /\ ipcState' = [ipcState EXCEPT ![c] = "Idle"]
    /\ IF BugMode = "UncheckedTaskClear"
       THEN \* Bug (ipc_host.rs:584 / turn.rs:1182): store.delete() skips expected_stamp!
            /\ extEditOverwritten' = (extEditOverwritten \/ (extEditStamp > ipcLoadedStamp[c]))
            /\ hostSyncedStamp' = diskStamp
       ELSE IF ipcLoadedStamp[c] = diskStamp
       THEN /\ UNCHANGED extEditOverwritten
            /\ hostSyncedStamp' = diskStamp
       ELSE UNCHANGED <<extEditOverwritten, hostSyncedStamp>>
    /\ UNCHANGED <<agentPhase, execCount, workerAlive, stdoutQueue, replyMisaligned,
                   hostActiveEvents, ipcEpoch, ipcLoadedStamp, timedOutOrCancelled,
                   diskStamp, diskWriteLock, extEditStamp, agentSyncedStamp>>

\* execute_code times out (python.execute_with_images returns Err(Timeout), cleanup lines run)
TimeoutExec ==
    /\ agentPhase = "RunningPy"
    /\ ~diskWriteLock
    /\ timedOutOrCancelled' = TRUE
    /\ workerAlive' = FALSE
    /\ stdoutQueue' = 0
    /\ hostActiveEvents' = FALSE
    /\ agentSyncedStamp' = hostSyncedStamp
    /\ agentPhase' = IF execCount = MaxExecs THEN "Done" ELSE "Idle"
    /\ ipcState' = IF BugMode = "OrphanIpcMcpCall"
                   THEN ipcState
                   ELSE [c \in IpcConns |-> "Idle"]
    /\ UNCHANGED <<execCount, replyMisaligned, ipcEpoch, ipcLoadedStamp,
                   diskStamp, diskWriteLock, extEditStamp, extEditOverwritten,
                   hostSyncedStamp>>

\* CancelToken drops execute_tool_call future (turn.rs:1063-1074 + tools.rs:274-303)
CancelExec ==
    /\ agentPhase = "RunningPy"
    /\ ~diskWriteLock
    /\ timedOutOrCancelled' = TRUE
    /\ workerAlive' = FALSE
    /\ stdoutQueue' = 0
    /\ agentPhase' = IF execCount = MaxExecs THEN "Done" ELSE "Idle"
    /\ IF BugMode = "CancelDropLeaksEventsAndTasks"
       THEN \* Bug: future dropped at .await -> host_active_events stays Some, agent.tasks not synced!
            UNCHANGED <<hostActiveEvents, agentSyncedStamp>>
       ELSE \* Target: RAII drop guard clears host_active_events & syncs host_tasks_sync -> agent.tasks
            /\ hostActiveEvents' = FALSE
            /\ agentSyncedStamp' = hostSyncedStamp
    /\ ipcState' = IF BugMode = "OrphanIpcMcpCall"
                   THEN ipcState
                   ELSE [c \in IpcConns |-> "Idle"]
    /\ UNCHANGED <<execCount, replyMisaligned, ipcEpoch, ipcLoadedStamp,
                   diskStamp, diskWriteLock, extEditStamp, extEditOverwritten,
                   hostSyncedStamp>>

Terminated ==
    /\ agentPhase = "Done"
    /\ AllIpcIdle
    /\ UNCHANGED vars

Next ==
    \/ DirectTasksToolUpdate
    \/ StartExec
    \/ PythonCleanReply
    \/ PythonStdoutParseError
    \/ \E c \in IpcConns : IpcStartMcpCall(c)
    \/ \E c \in IpcConns, a \in BOOLEAN : IpcRespondMcp(c, a)
    \/ \E c \in IpcConns : IpcFinishMcp(c)
    \/ \E c \in IpcConns : IpcLoadTasks(c)
    \/ ExternalTaskEdit
    \/ \E c \in IpcConns : IpcCheckTaskStamp(c)
    \/ \E c \in IpcConns : IpcRenameTaskCommit(c)
    \/ \E c \in IpcConns : IpcClearTasks(c)
    \/ TimeoutExec
    \/ CancelExec
    \/ Terminated

\* Note: user approval click is NOT given weak fairness — timeout/cancel must guarantee liveness!
Fairness ==
    /\ WF_vars(StartExec)
    /\ WF_vars(PythonCleanReply \/ TimeoutExec \/ CancelExec)
    /\ \A c \in IpcConns : WF_vars(IpcFinishMcp(c))
    /\ \A c \in IpcConns : WF_vars(IpcCheckTaskStamp(c) \/ IpcClearTasks(c))
    /\ \A c \in IpcConns : WF_vars(IpcRenameTaskCommit(c))

Spec == Init /\ [][Next]_vars /\ Fairness

-----------------------------------------------------------------------------
\* Safety Invariants

\* Python stdin/stdout request-reply framing never shifts off-by-one
FramingLockstep ==
    ~replyMisaligned

\* Pure state predicate: side-effecting MCP call executes ONLY while caller is actively in same epoch
NoOrphanMcpExecution ==
    \A c \in IpcConns :
        ipcState[c] = "ExecMcp" =>
            (agentPhase = "RunningPy" /\ ipcEpoch[c] = execCount /\ ~timedOutOrCancelled)

\* host_active_events is cleared whenever Agent is not inside ExecuteCode
ActiveEventsScoped ==
    agentPhase /= "RunningPy" => ~hostActiveEvents

\* Agent.tasks stays synchronized with HostTaskSync whenever ExecuteCode finishes or cancels
AgentTasksSyncedWhenIdle ==
    agentPhase /= "RunningPy" => agentSyncedStamp = hostSyncedStamp

\* OCC never silently overwrites or deletes an unseen external TaskStore edit
NoLostExternalTaskEdit ==
    ~extEditOverwritten

\* Liveness Properties

\* Every execute_code run eventually finishes and releases host_active_events (even if user ignores approval)
ExecEventuallyCompletes ==
    [](agentPhase = "RunningPy" => <>(agentPhase \in {"Idle", "Done"} /\ ~hostActiveEvents))

=============================================================================
