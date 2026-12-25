------------------------- MODULE McpServerLifecycle -------------------------
(*
 * TLA+ specification of the MCP server lifecycle, TrustStore fingerprint
 * gate, concurrent connect/reconnect/kill serialization, child process
 * ownership & PID-reuse safety, stdio read_loop EOF crash detection,
 * self.state lock discipline across MRTR elicitation, drop-then-relock
 * connection-generation safety in calls.rs, and McpManager ToolIndex
 * concurrent rebuild coherence.
 *
 * Source files modeled:
 *   - crates/harness-mcp/src/client/lifecycle.rs (McpServer, connect_inner,
 *       connect_stdio, trust, untrust, reconnect, refresh_tools, kill, Drop)
 *   - crates/harness-mcp/src/client/calls.rs (call, MRTR loop, elicitation,
 *       NeedsSignIn / Transport drop-then-relock error paths at L132-L269)
 *   - crates/harness-mcp/src/lib.rs (McpManager, rebuild_index, untrust_server,
 *       kill_server_for at L215-L299, L462-L469)
 *   - crates/harness-mcp/src/oauth/store.rs (TrustStore)
 *
 * BugMode values:
 *   - "None": target sound specification (all invariants & liveness hold).
 *   - "ZombieUpOnStartup": models lifecycle.rs:325-333 vs stdio.rs:155-163
 *       where read_loop hits EOF while alive=false and connect_inner installs
 *       alive=true, health=Up with a dead reader.
 *   - "UntrustLeavesUp": models lib.rs:288-291 untrust_server removing trust
 *       without killing the live server or updating ToolIndex.
 *   - "HeadlessMrtrKillsStdio": models calls.rs:220, 259-269 classifying
 *       headless elicit_tx=None refusal as Transport error and killing stdio.
 *   - "PidReuseKill": models lifecycle.rs:429-433 reaper never clearing
 *       child_pid, so later kill()/Drop sends SIGKILL to a reaped PID.
 *   - "ConcurrentConnectLeak": models lifecycle.rs:289-374 lacking a lifecycle
 *       mutex, allowing 2 concurrent reconnects to spawn 2 child processes.
 *   - "KillDuringConnectResurrection": models lifecycle.rs:889-915 kill()
 *       returning while connect_inner is handshaking, after which connect_inner
 *       installs the transport and resurrects the killed server.
 *   - "StateLockHeldAcrossElicit": models calls.rs:132, 166-226 holding
 *       self.state mutex across user elicitation, blocking kill()/shutdown().
 *   - "DropRelockClobber": models calls.rs:244-266 dropping state on error and
 *       then tearing down a freshly reconnected generation-2 server.
 *   - "ToolIndexLostUpdate": models lib.rs:215-245 unlocked concurrent
 *       rebuild_index calls overwriting a newer tool version with an older one.
 *)

EXTENDS Integers, FiniteSets

CONSTANTS
    MaxMrtrRounds,  \* MAX_MRTR_ROUNDS (e.g., 2)
    BugMode         \* "None" | "ZombieUpOnStartup" | "UntrustLeavesUp"
                    \* | "HeadlessMrtrKillsStdio" | "PidReuseKill"
                    \* | "ConcurrentConnectLeak" | "KillDuringConnectResurrection"
                    \* | "StateLockHeldAcrossElicit" | "DropRelockClobber"
                    \* | "ToolIndexLostUpdate"

ASSUME MaxMrtrRounds \in Nat /\ MaxMrtrRounds >= 1
ASSUME BugMode \in {"None", "ZombieUpOnStartup", "UntrustLeavesUp",
                    "HeadlessMrtrKillsStdio", "PidReuseKill",
                    "ConcurrentConnectLeak", "KillDuringConnectResurrection",
                    "StateLockHeldAcrossElicit", "DropRelockClobber",
                    "ToolIndexLostUpdate"}

Connectors == {1, 2}
Rebuilders == {1, 2}
HealthStates == {"AwaitingTrust", "Down", "Up", "NeedsSignIn"}
MaxGen == 3

VARIABLES
    trusted,           \* TrustStore record present
    health,            \* HealthStates
    alive,             \* AtomicBool alive flag
    hasTransport,      \* state: Option<TransportState> is Some
    activeGen,         \* Monotonic installed connection generation (0..MaxGen)
    killEpoch,         \* Increments on every KillServer (0..3)
    lifecycleLock,     \* 0 = free, c \in Connectors = held by connector c
    stateLock,         \* "None" | "Call" | "Connect" | "Kill"
    childCount,        \* Live OS child processes (0..2)
    pidRecorded,       \* child_pid: Option<u32> is Some
    pidReaped,         \* Child exited and was reaped by reaper
    killedReapedPid,   \* SIGKILL sent while pidRecorded /\ pidReaped
    readerAlive,       \* stdio read_loop task running
    connPhase,         \* [Connectors -> {"Idle", "Spawning", "Handshaking"}]
    connStartKillEp,   \* [Connectors -> 0..3] killEpoch observed at StartConnect
    resurrectedAfterKill, \* Connector installed transport after KillServer ran
    killRequested,     \* External kill()/shutdown() waiting to complete
    \* --- Call & MRTR elicitation state ---
    callPhase,         \* "Idle" | "InCall" | "AwaitElicitation" | "HandleErr"
    callGen,           \* Connection generation bound to current call (0..MaxGen)
    callErrKind,       \* "None" | "Protocol" | "Transport" | "NeedsSignIn"
    callErrWasHeadless,\* Current error originated from headless elicitation refusal
    clobberedNewerConn,\* Stale call error tore down a newer connection generation
    healthyKilledHeadless, \* Healthy stdio transport killed due to headless refusal
    mrtrRounds,        \* 0..MaxMrtrRounds
    \* --- McpManager ToolIndex concurrent rebuild state ---
    serverToolsVer,    \* Authoritative server tool-list version (0..3)
    indexToolsVer,     \* McpManager::ToolIndex published version (0..3)
    maxIndexVer,       \* Highest ToolIndex version committed in current connection (0..3)
    indexLockHeld,     \* Target rebuild_index serialization lock
    rebuilderPhase,    \* [Rebuilders -> {"Idle", "Scanned"}]
    rebuilderSnapGen,  \* [Rebuilders -> 0..MaxGen]
    rebuilderSnapVer,  \* [Rebuilders -> 0..3]
    toolsListChanged   \* notifications/tools/list_changed flag

vars == <<
    trusted, health, alive, hasTransport, activeGen, killEpoch,
    lifecycleLock, stateLock, childCount, pidRecorded, pidReaped,
    killedReapedPid, readerAlive, connPhase, connStartKillEp,
    resurrectedAfterKill, killRequested, callPhase, callGen, callErrKind,
    callErrWasHeadless, clobberedNewerConn, healthyKilledHeadless,
    mrtrRounds, serverToolsVer, indexToolsVer, maxIndexVer, indexLockHeld,
    rebuilderPhase, rebuilderSnapGen, rebuilderSnapVer, toolsListChanged
>>

TypeOK ==
    /\ trusted \in BOOLEAN
    /\ health \in HealthStates
    /\ alive \in BOOLEAN
    /\ hasTransport \in BOOLEAN
    /\ activeGen \in 0..MaxGen
    /\ killEpoch \in 0..3
    /\ lifecycleLock \in ({0} \union Connectors)
    /\ stateLock \in {"None", "Call", "Connect", "Kill"}
    /\ childCount \in 0..2
    /\ pidRecorded \in BOOLEAN
    /\ pidReaped \in BOOLEAN
    /\ killedReapedPid \in BOOLEAN
    /\ readerAlive \in BOOLEAN
    /\ connPhase \in [Connectors -> {"Idle", "Spawning", "Handshaking"}]
    /\ connStartKillEp \in [Connectors -> 0..3]
    /\ resurrectedAfterKill \in BOOLEAN
    /\ killRequested \in BOOLEAN
    /\ callPhase \in {"Idle", "InCall", "AwaitElicitation", "HandleErr"}
    /\ callGen \in 0..MaxGen
    /\ callErrKind \in {"None", "Protocol", "Transport", "NeedsSignIn"}
    /\ callErrWasHeadless \in BOOLEAN
    /\ clobberedNewerConn \in BOOLEAN
    /\ healthyKilledHeadless \in BOOLEAN
    /\ mrtrRounds \in 0..MaxMrtrRounds
    /\ serverToolsVer \in 0..3
    /\ indexToolsVer \in 0..3
    /\ maxIndexVer \in 0..3
    /\ indexLockHeld \in BOOLEAN
    /\ rebuilderPhase \in [Rebuilders -> {"Idle", "Scanned"}]
    /\ rebuilderSnapGen \in [Rebuilders -> 0..MaxGen]
    /\ rebuilderSnapVer \in [Rebuilders -> 0..3]
    /\ toolsListChanged \in BOOLEAN

Init ==
    /\ trusted = FALSE
    /\ health = "AwaitingTrust"
    /\ alive = FALSE
    /\ hasTransport = FALSE
    /\ activeGen = 0
    /\ killEpoch = 0
    /\ lifecycleLock = 0
    /\ stateLock = "None"
    /\ childCount = 0
    /\ pidRecorded = FALSE
    /\ pidReaped = FALSE
    /\ killedReapedPid = FALSE
    /\ readerAlive = FALSE
    /\ connPhase = [c \in Connectors |-> "Idle"]
    /\ connStartKillEp = [c \in Connectors |-> 0]
    /\ resurrectedAfterKill = FALSE
    /\ killRequested = FALSE
    /\ callPhase = "Idle"
    /\ callGen = 0
    /\ callErrKind = "None"
    /\ callErrWasHeadless = FALSE
    /\ clobberedNewerConn = FALSE
    /\ healthyKilledHeadless = FALSE
    /\ mrtrRounds = 0
    /\ serverToolsVer = 0
    /\ indexToolsVer = 0
    /\ maxIndexVer = 0
    /\ indexLockHeld = FALSE
    /\ rebuilderPhase = [r \in Rebuilders |-> "Idle"]
    /\ rebuilderSnapGen = [r \in Rebuilders |-> 0]
    /\ rebuilderSnapVer = [r \in Rebuilders |-> 0]
    /\ toolsListChanged = FALSE

\* User grants trust via /mcp trust
TrustServer ==
    /\ ~trusted
    /\ trusted' = TRUE
    /\ health' = "Down"
    /\ UNCHANGED <<alive, hasTransport, activeGen, killEpoch, lifecycleLock,
                   stateLock, childCount, pidRecorded, pidReaped, killedReapedPid,
                   readerAlive, connPhase, connStartKillEp, resurrectedAfterKill,
                   killRequested, callPhase, callGen, callErrKind,
                   callErrWasHeadless, clobberedNewerConn, healthyKilledHeadless,
                   mrtrRounds, serverToolsVer, indexToolsVer, maxIndexVer,
                   indexLockHeld, rebuilderPhase, rebuilderSnapGen, rebuilderSnapVer,
                   toolsListChanged>>

\* Connect Step 1: connector c begins connecting (serialized by lifecycleLock in target mode)
StartConnect(c) ==
    /\ trusted
    /\ connPhase[c] = "Idle"
    /\ ~hasTransport
    /\ activeGen < MaxGen
    /\ (lifecycleLock = 0 \/ BugMode = "ConcurrentConnectLeak")
    /\ lifecycleLock' = IF BugMode = "ConcurrentConnectLeak" THEN lifecycleLock ELSE c
    /\ connPhase' = [connPhase EXCEPT ![c] = "Spawning"]
    /\ connStartKillEp' = [connStartKillEp EXCEPT ![c] = killEpoch]
    /\ UNCHANGED <<trusted, health, alive, hasTransport, activeGen, killEpoch,
                   stateLock, childCount, pidRecorded, pidReaped, killedReapedPid,
                   readerAlive, resurrectedAfterKill, killRequested, callPhase,
                   callGen, callErrKind, callErrWasHeadless, clobberedNewerConn,
                   healthyKilledHeadless, mrtrRounds, serverToolsVer,
                   indexToolsVer, maxIndexVer, indexLockHeld, rebuilderPhase, rebuilderSnapGen,
                   rebuilderSnapVer, toolsListChanged>>

\* Connect Step 2: spawn stdio child process and start read_loop
SpawnChild(c) ==
    /\ connPhase[c] = "Spawning"
    /\ childCount < 2
    /\ childCount' = childCount + 1
    /\ pidRecorded' = TRUE
    /\ pidReaped' = FALSE
    /\ readerAlive' = TRUE
    /\ connPhase' = [connPhase EXCEPT ![c] = "Handshaking"]
    /\ UNCHANGED <<trusted, health, alive, hasTransport, activeGen, killEpoch,
                   lifecycleLock, stateLock, killedReapedPid, connStartKillEp,
                   resurrectedAfterKill, killRequested, callPhase, callGen,
                   callErrKind, callErrWasHeadless, clobberedNewerConn,
                   healthyKilledHeadless, mrtrRounds, serverToolsVer,
                   indexToolsVer, maxIndexVer, indexLockHeld, rebuilderPhase, rebuilderSnapGen,
                   rebuilderSnapVer, toolsListChanged>>

\* Child process exits/crashes and reaper reaps it
ChildCrashesAndReaps ==
    /\ childCount > 0
    /\ childCount' = childCount - 1
    /\ pidReaped' = TRUE
    /\ pidRecorded' = IF BugMode = "PidReuseKill" THEN pidRecorded ELSE FALSE
    /\ UNCHANGED <<trusted, health, alive, hasTransport, activeGen, killEpoch,
                   lifecycleLock, stateLock, killedReapedPid, readerAlive,
                   connPhase, connStartKillEp, resurrectedAfterKill, killRequested,
                   callPhase, callGen, callErrKind, callErrWasHeadless,
                   clobberedNewerConn, healthyKilledHeadless, mrtrRounds,
                   serverToolsVer, indexToolsVer, maxIndexVer, indexLockHeld,
                   rebuilderPhase, rebuilderSnapGen, rebuilderSnapVer, toolsListChanged>>

\* stdio read_loop observes EOF after child exits
ReaderHandlesEof ==
    /\ readerAlive
    /\ childCount = 0
    /\ readerAlive' = FALSE
    /\ IF alive
       THEN /\ alive' = FALSE
            /\ health' = "Down"
            /\ hasTransport' = FALSE
            /\ serverToolsVer' = 0
            /\ maxIndexVer' = 0
            /\ IF callPhase \in {"InCall", "AwaitElicitation"}
               THEN /\ callPhase' = "Idle"
                    /\ stateLock' = IF stateLock = "Call" THEN "None" ELSE stateLock
                    /\ mrtrRounds' = 0
               ELSE UNCHANGED <<callPhase, stateLock, mrtrRounds>>
       ELSE UNCHANGED <<alive, health, hasTransport, serverToolsVer, maxIndexVer,
                       callPhase, stateLock, mrtrRounds>>
    /\ UNCHANGED <<trusted, activeGen, killEpoch, lifecycleLock, childCount,
                   pidRecorded, pidReaped, killedReapedPid, connPhase,
                   connStartKillEp, resurrectedAfterKill, killRequested,
                   callGen, callErrKind, callErrWasHeadless, clobberedNewerConn,
                   healthyKilledHeadless, indexToolsVer, indexLockHeld,
                   rebuilderPhase, rebuilderSnapGen, rebuilderSnapVer, toolsListChanged>>

\* Connect Step 3: finish handshake and install transport
FinishConnect(c) ==
    /\ connPhase[c] = "Handshaking"
    /\ stateLock = "None"
    /\ connPhase' = [connPhase EXCEPT ![c] = "Idle"]
    /\ lifecycleLock' = IF lifecycleLock = c THEN 0 ELSE lifecycleLock
    /\ LET killedMidConnect == connStartKillEp[c] < killEpoch
       IN IF ~trusted
          THEN /\ childCount' = IF childCount > 0 THEN childCount - 1 ELSE 0
               /\ pidRecorded' = FALSE
               /\ readerAlive' = FALSE
               /\ health' = "AwaitingTrust"
               /\ UNCHANGED <<alive, hasTransport, activeGen, pidReaped,
                              resurrectedAfterKill, serverToolsVer, indexToolsVer,
                              maxIndexVer>>
          ELSE IF killedMidConnect /\ BugMode /= "KillDuringConnectResurrection"
          THEN /\ childCount' = IF childCount > 0 THEN childCount - 1 ELSE 0
               /\ pidRecorded' = FALSE
               /\ readerAlive' = FALSE
               /\ health' = "Down"
               /\ UNCHANGED <<alive, hasTransport, activeGen, pidReaped,
                              resurrectedAfterKill, serverToolsVer, indexToolsVer,
                              maxIndexVer>>
          ELSE IF readerAlive \/ BugMode = "ZombieUpOnStartup"
          THEN /\ hasTransport' = TRUE
               /\ alive' = TRUE
               /\ health' = "Up"
               /\ activeGen' = IF activeGen < MaxGen THEN activeGen + 1 ELSE MaxGen
               /\ resurrectedAfterKill' = (resurrectedAfterKill \/ killedMidConnect)
               /\ serverToolsVer' = 1
               /\ indexToolsVer' = 1
               /\ maxIndexVer' = 1
               /\ UNCHANGED <<childCount, pidRecorded, pidReaped, readerAlive>>
          ELSE /\ hasTransport' = FALSE
               /\ alive' = FALSE
               /\ health' = "Down"
               /\ UNCHANGED <<activeGen, childCount, pidRecorded, pidReaped,
                              readerAlive, resurrectedAfterKill, serverToolsVer,
                              indexToolsVer, maxIndexVer>>
    /\ UNCHANGED <<trusted, killEpoch, stateLock, killedReapedPid, connStartKillEp,
                   killRequested, callPhase, callGen, callErrKind,
                   callErrWasHeadless, clobberedNewerConn, healthyKilledHeadless,
                   mrtrRounds, indexLockHeld, rebuilderPhase, rebuilderSnapGen, rebuilderSnapVer,
                   toolsListChanged>>

\* Request kill()/shutdown() (tests whether elicitation blocks kill!)
RequestKill ==
    /\ ~killRequested
    /\ (hasTransport \/ pidRecorded \/ \E c \in Connectors : connPhase[c] /= "Idle")
    /\ killRequested' = TRUE
    /\ UNCHANGED <<trusted, health, alive, hasTransport, activeGen, killEpoch,
                   lifecycleLock, stateLock, childCount, pidRecorded, pidReaped,
                   killedReapedPid, readerAlive, connPhase, connStartKillEp,
                   resurrectedAfterKill, callPhase, callGen, callErrKind,
                   callErrWasHeadless, clobberedNewerConn, healthyKilledHeadless,
                   mrtrRounds, serverToolsVer, indexToolsVer, maxIndexVer,
                   indexLockHeld, rebuilderPhase, rebuilderSnapGen, rebuilderSnapVer,
                   toolsListChanged>>

\* Execute kill(): blocked if stateLock = "Call" (as under StateLockHeldAcrossElicit!)
ExecuteKill ==
    /\ killRequested
    /\ stateLock = "None"
    /\ killRequested' = FALSE
    /\ killEpoch' = IF killEpoch < 3 THEN killEpoch + 1 ELSE 3
    /\ killedReapedPid' = (killedReapedPid \/ (pidRecorded /\ pidReaped))
    /\ alive' = FALSE
    /\ health' = IF trusted THEN "Down" ELSE "AwaitingTrust"
    /\ hasTransport' = FALSE
    /\ childCount' = 0
    /\ pidRecorded' = FALSE
    /\ pidReaped' = FALSE
    /\ readerAlive' = FALSE
    /\ serverToolsVer' = 0
    /\ indexToolsVer' = 0
    /\ maxIndexVer' = 0
    /\ toolsListChanged' = FALSE
    /\ callPhase' = IF callPhase = "AwaitElicitation" THEN "Idle" ELSE callPhase
    /\ mrtrRounds' = IF callPhase = "AwaitElicitation" THEN 0 ELSE mrtrRounds
    /\ IF BugMode = "KillDuringConnectResurrection"
       THEN UNCHANGED <<connPhase, lifecycleLock>>
       ELSE /\ connPhase' = [c \in Connectors |-> "Idle"]
            /\ lifecycleLock' = 0
    /\ UNCHANGED <<trusted, activeGen, stateLock, connStartKillEp,
                   resurrectedAfterKill, callGen, callErrKind, callErrWasHeadless,
                   clobberedNewerConn, healthyKilledHeadless, indexLockHeld,
                   rebuilderPhase, rebuilderSnapGen, rebuilderSnapVer>>

\* User revokes trust via /mcp untrust
UntrustServer ==
    /\ trusted
    /\ stateLock = "None"
    /\ trusted' = FALSE
    /\ IF BugMode = "UntrustLeavesUp"
       THEN UNCHANGED <<health, alive, hasTransport, killEpoch, lifecycleLock,
                        childCount, pidRecorded, pidReaped, killedReapedPid,
                        readerAlive, connPhase, callPhase, mrtrRounds,
                        serverToolsVer, indexToolsVer, maxIndexVer, toolsListChanged>>
       ELSE /\ killedReapedPid' = (killedReapedPid \/ (pidRecorded /\ pidReaped))
            /\ killEpoch' = IF killEpoch < 3 THEN killEpoch + 1 ELSE 3
            /\ health' = "AwaitingTrust"
            /\ alive' = FALSE
            /\ hasTransport' = FALSE
            /\ lifecycleLock' = 0
            /\ childCount' = 0
            /\ pidRecorded' = FALSE
            /\ pidReaped' = FALSE
            /\ readerAlive' = FALSE
            /\ connPhase' = [c \in Connectors |-> "Idle"]
            /\ callPhase' = "Idle"
            /\ mrtrRounds' = 0
            /\ serverToolsVer' = 0
            /\ indexToolsVer' = 0
            /\ maxIndexVer' = 0
            /\ toolsListChanged' = FALSE
    /\ UNCHANGED <<activeGen, stateLock, connStartKillEp, resurrectedAfterKill,
                   killRequested, callGen, callErrKind, callErrWasHeadless,
                   clobberedNewerConn, healthyKilledHeadless, indexLockHeld,
                   rebuilderPhase, rebuilderSnapGen, rebuilderSnapVer>>

\* Start tools/call on healthy Up server (acquires stateLock = "Call"; yields to pending kill)
StartToolCall ==
    /\ trusted
    /\ alive
    /\ hasTransport
    /\ health = "Up"
    /\ stateLock = "None"
    /\ ~killRequested
    /\ callPhase = "Idle"
    /\ ~toolsListChanged
    /\ stateLock' = "Call"
    /\ callPhase' = "InCall"
    /\ callGen' = activeGen
    /\ callErrKind' = "None"
    /\ callErrWasHeadless' = FALSE
    /\ mrtrRounds' = 1
    /\ UNCHANGED <<trusted, health, alive, hasTransport, activeGen, killEpoch,
                   lifecycleLock, childCount, pidRecorded, pidReaped,
                   killedReapedPid, readerAlive, connPhase, connStartKillEp,
                   resurrectedAfterKill, killRequested, clobberedNewerConn,
                   healthyKilledHeadless, serverToolsVer, indexToolsVer,
                   maxIndexVer, indexLockHeld, rebuilderPhase, rebuilderSnapGen, rebuilderSnapVer,
                   toolsListChanged>>

\* Tool call completes directly and releases stateLock
FinishToolCall ==
    /\ callPhase = "InCall"
    /\ stateLock' = "None"
    /\ callPhase' = "Idle"
    /\ mrtrRounds' = 0
    /\ UNCHANGED <<trusted, health, alive, hasTransport, activeGen, killEpoch,
                   lifecycleLock, childCount, pidRecorded, pidReaped,
                   killedReapedPid, readerAlive, connPhase, connStartKillEp,
                   resurrectedAfterKill, killRequested, callGen, callErrKind,
                   callErrWasHeadless, clobberedNewerConn, healthyKilledHeadless,
                   serverToolsVer, indexToolsVer, maxIndexVer, indexLockHeld,
                   rebuilderPhase, rebuilderSnapGen, rebuilderSnapVer, toolsListChanged>>

\* Server returns MRTR input_required (interactive releases stateLock in target, holds in bug!)
\* or headless refusal (classified as Protocol in target, Transport in bug -> feeds HandleCallError!)
MrtrInputRequired(headless) ==
    /\ callPhase = "InCall"
    /\ headless \in BOOLEAN
    /\ IF headless
       THEN /\ stateLock' = "None"
            /\ callPhase' = "HandleErr"
            /\ callErrWasHeadless' = TRUE
            /\ callErrKind' = IF BugMode = "HeadlessMrtrKillsStdio"
                              THEN "Transport"
                              ELSE "Protocol"
            /\ mrtrRounds' = 0
       ELSE IF mrtrRounds < MaxMrtrRounds
       THEN /\ callPhase' = "AwaitElicitation"
            /\ stateLock' = IF BugMode = "StateLockHeldAcrossElicit" THEN "Call" ELSE "None"
            /\ UNCHANGED <<callErrKind, callErrWasHeadless, mrtrRounds>>
       ELSE /\ stateLock' = "None"
            /\ callPhase' = "HandleErr"
            /\ callErrWasHeadless' = FALSE
            /\ callErrKind' = "Protocol"
            /\ mrtrRounds' = 0
    /\ UNCHANGED <<trusted, health, alive, hasTransport, activeGen, killEpoch,
                   lifecycleLock, childCount, pidRecorded, pidReaped,
                   killedReapedPid, readerAlive, connPhase, connStartKillEp,
                   resurrectedAfterKill, killRequested, callGen,
                   clobberedNewerConn, healthyKilledHeadless, serverToolsVer,
                   indexToolsVer, maxIndexVer, indexLockHeld, rebuilderPhase, rebuilderSnapGen,
                   rebuilderSnapVer, toolsListChanged>>

\* Call hits NeedsSignIn / Transport error and drops stateLock before teardown (calls.rs:244-266)
CallDropsStateOnError(errKind) ==
    /\ callPhase = "InCall"
    /\ errKind \in {"NeedsSignIn", "Transport"}
    /\ stateLock' = "None"
    /\ callPhase' = "HandleErr"
    /\ callErrKind' = errKind
    /\ callErrWasHeadless' = FALSE
    /\ mrtrRounds' = 0
    /\ UNCHANGED <<trusted, health, alive, hasTransport, activeGen, killEpoch,
                   lifecycleLock, childCount, pidRecorded, pidReaped,
                   killedReapedPid, readerAlive, connPhase, connStartKillEp,
                   resurrectedAfterKill, killRequested, callGen,
                   clobberedNewerConn, healthyKilledHeadless, serverToolsVer,
                   indexToolsVer, maxIndexVer, indexLockHeld, rebuilderPhase, rebuilderSnapGen,
                   rebuilderSnapVer, toolsListChanged>>

\* Shared error handler: tears down transport on NeedsSignIn/Transport if callGen matches activeGen
HandleCallError ==
    /\ callPhase = "HandleErr"
    /\ stateLock = "None"
    /\ callPhase' = "Idle"
    /\ callErrKind' = "None"
    /\ callErrWasHeadless' = FALSE
    /\ IF callErrKind = "Protocol"
       THEN UNCHANGED <<health, alive, hasTransport, childCount, pidRecorded,
                       readerAlive, clobberedNewerConn, healthyKilledHeadless,
                       serverToolsVer, indexToolsVer, maxIndexVer>>
       ELSE LET isStale == (callGen /= activeGen)
            IN IF isStale /\ BugMode /= "DropRelockClobber"
               THEN UNCHANGED <<health, alive, hasTransport, childCount, pidRecorded,
                                readerAlive, clobberedNewerConn, healthyKilledHeadless,
                                serverToolsVer, indexToolsVer, maxIndexVer>>
               ELSE /\ clobberedNewerConn' = (clobberedNewerConn \/ (isStale /\ alive))
                    /\ healthyKilledHeadless' = (healthyKilledHeadless \/ (callErrWasHeadless /\ childCount > 0 /\ readerAlive))
                    /\ alive' = FALSE
                    /\ health' = IF callErrKind = "NeedsSignIn" THEN "NeedsSignIn" ELSE "Down"
                    /\ hasTransport' = FALSE
                    /\ childCount' = 0
                    /\ pidRecorded' = FALSE
                    /\ readerAlive' = FALSE
                    /\ serverToolsVer' = 0
                    /\ indexToolsVer' = 0
                    /\ maxIndexVer' = 0
    /\ UNCHANGED <<trusted, activeGen, killEpoch, lifecycleLock, stateLock,
                   pidReaped, killedReapedPid, connPhase, connStartKillEp,
                   resurrectedAfterKill, killRequested, callGen, mrtrRounds,
                   indexLockHeld, rebuilderPhase, rebuilderSnapGen, rebuilderSnapVer, toolsListChanged>>

\* User responds to elicitation (NOT fair while killRequested; yields to pending kill in target mode)
RespondElicitation(accept) ==
    /\ callPhase = "AwaitElicitation"
    /\ accept \in BOOLEAN
    /\ IF accept /\ mrtrRounds < MaxMrtrRounds /\ alive /\ ~killRequested /\ (stateLock = "Call" \/ stateLock = "None")
       THEN /\ callPhase' = "InCall"
            /\ stateLock' = "Call"
            /\ mrtrRounds' = mrtrRounds + 1
       ELSE /\ callPhase' = "Idle"
            /\ stateLock' = IF stateLock = "Call" THEN "None" ELSE stateLock
            /\ mrtrRounds' = 0
    /\ UNCHANGED <<trusted, health, alive, hasTransport, activeGen, killEpoch,
                   lifecycleLock, childCount, pidRecorded, pidReaped,
                   killedReapedPid, readerAlive, connPhase, connStartKillEp,
                   resurrectedAfterKill, killRequested, callGen, callErrKind,
                   callErrWasHeadless, clobberedNewerConn, healthyKilledHeadless,
                   serverToolsVer, indexToolsVer, maxIndexVer, indexLockHeld,
                   rebuilderPhase, rebuilderSnapGen, rebuilderSnapVer, toolsListChanged>>

\* Server sends notifications/tools/list_changed -> bumps serverToolsVer upon refresh
NotifyToolsChanged ==
    /\ alive
    /\ readerAlive
    /\ ~toolsListChanged
    /\ serverToolsVer < 3
    /\ toolsListChanged' = TRUE
    /\ UNCHANGED <<trusted, health, alive, hasTransport, activeGen, killEpoch,
                   lifecycleLock, stateLock, childCount, pidRecorded, pidReaped,
                   killedReapedPid, readerAlive, connPhase, connStartKillEp,
                   resurrectedAfterKill, killRequested, callPhase, callGen,
                   callErrKind, callErrWasHeadless, clobberedNewerConn,
                   healthyKilledHeadless, mrtrRounds, serverToolsVer,
                   indexToolsVer, maxIndexVer, indexLockHeld, rebuilderPhase,
                   rebuilderSnapGen, rebuilderSnapVer>>

RefreshTools ==
    /\ alive
    /\ hasTransport
    /\ stateLock = "None"
    /\ callPhase = "Idle"
    /\ toolsListChanged
    /\ serverToolsVer < 3
    /\ toolsListChanged' = FALSE
    /\ serverToolsVer' = serverToolsVer + 1
    /\ UNCHANGED <<trusted, health, alive, hasTransport, activeGen, killEpoch,
                   lifecycleLock, stateLock, childCount, pidRecorded, pidReaped,
                   killedReapedPid, readerAlive, connPhase, connStartKillEp,
                   resurrectedAfterKill, killRequested, callPhase, callGen,
                   callErrKind, callErrWasHeadless, clobberedNewerConn,
                   healthyKilledHeadless, mrtrRounds, indexToolsVer, maxIndexVer,
                   indexLockHeld, rebuilderPhase, rebuilderSnapGen, rebuilderSnapVer>>

\* McpManager::rebuild_index Step 1: scan server tools snapshot
StartRebuildIndex(r) ==
    /\ rebuilderPhase[r] = "Idle"
    /\ alive
    /\ (~indexLockHeld \/ BugMode = "ToolIndexLostUpdate")
    /\ indexLockHeld' = IF BugMode = "ToolIndexLostUpdate" THEN indexLockHeld ELSE TRUE
    /\ rebuilderPhase' = [rebuilderPhase EXCEPT ![r] = "Scanned"]
    /\ rebuilderSnapGen' = [rebuilderSnapGen EXCEPT ![r] = activeGen]
    /\ rebuilderSnapVer' = [rebuilderSnapVer EXCEPT ![r] = serverToolsVer]
    /\ UNCHANGED <<trusted, health, alive, hasTransport, activeGen, killEpoch,
                   lifecycleLock, stateLock, childCount, pidRecorded, pidReaped,
                   killedReapedPid, readerAlive, connPhase, connStartKillEp,
                   resurrectedAfterKill, killRequested, callPhase, callGen,
                   callErrKind, callErrWasHeadless, clobberedNewerConn,
                   healthyKilledHeadless, mrtrRounds, serverToolsVer,
                   indexToolsVer, maxIndexVer, toolsListChanged>>

\* CommitRebuildIndex updates indexToolsVer and checks monotonicity via maxIndexVer
CommitRebuildIndex(r) ==
    /\ rebuilderPhase[r] = "Scanned"
    /\ rebuilderPhase' = [rebuilderPhase EXCEPT ![r] = "Idle"]
    /\ indexLockHeld' = FALSE
    /\ IF alive /\ (rebuilderSnapGen[r] = activeGen \/ BugMode = "ToolIndexLostUpdate")
       THEN /\ indexToolsVer' = rebuilderSnapVer[r]
            /\ maxIndexVer' = IF rebuilderSnapVer[r] > maxIndexVer THEN rebuilderSnapVer[r] ELSE maxIndexVer
       ELSE UNCHANGED <<indexToolsVer, maxIndexVer>>
    /\ UNCHANGED <<trusted, health, alive, hasTransport, activeGen, killEpoch,
                   lifecycleLock, stateLock, childCount, pidRecorded, pidReaped,
                   killedReapedPid, readerAlive, connPhase, connStartKillEp,
                   resurrectedAfterKill, killRequested, callPhase, callGen,
                   callErrKind, callErrWasHeadless, clobberedNewerConn,
                   healthyKilledHeadless, mrtrRounds, serverToolsVer,
                   rebuilderSnapGen, rebuilderSnapVer, toolsListChanged>>

Next ==
    \/ TrustServer
    \/ \E c \in Connectors : StartConnect(c)
    \/ \E c \in Connectors : SpawnChild(c)
    \/ ChildCrashesAndReaps
    \/ ReaderHandlesEof
    \/ \E c \in Connectors : FinishConnect(c)
    \/ RequestKill
    \/ ExecuteKill
    \/ UntrustServer
    \/ StartToolCall
    \/ FinishToolCall
    \/ \E h \in BOOLEAN : MrtrInputRequired(h)
    \/ \E e \in {"NeedsSignIn", "Transport"} : CallDropsStateOnError(e)
    \/ HandleCallError
    \/ \E a \in BOOLEAN : RespondElicitation(a)
    \/ NotifyToolsChanged
    \/ RefreshTools
    \/ \E r \in Rebuilders : StartRebuildIndex(r)
    \/ \E r \in Rebuilders : CommitRebuildIndex(r)

\* Note: RespondElicitation is NOT fair while killRequested is TRUE so kill liveness
\* cannot cheat by waiting for the user to click!
Fairness ==
    /\ WF_vars(ReaderHandlesEof)
    /\ \A c \in Connectors : WF_vars(SpawnChild(c))
    /\ \A c \in Connectors : WF_vars(FinishConnect(c))
    /\ WF_vars(ExecuteKill)
    /\ WF_vars(FinishToolCall)
    /\ WF_vars(HandleCallError)
    /\ WF_vars(~killRequested /\ (RespondElicitation(TRUE) \/ RespondElicitation(FALSE)))
    /\ WF_vars(RefreshTools)
    /\ \A r \in Rebuilders : WF_vars(CommitRebuildIndex(r))

Spec == Init /\ [][Next]_vars /\ Fairness

-----------------------------------------------------------------------------
\* Safety Invariants

\* Server marked alive must have a live transport, Up health, and live stdio reader
StateHealthCoherence ==
    alive => (hasTransport /\ health = "Up" /\ readerAlive)

\* An untrusted server must never be alive, run a child process, or advertise tools
UntrustedNeverActive ==
    ~trusted => (~alive /\ childCount = 0 /\ indexToolsVer = 0)

\* At most one OS child process exists per McpServer (non-vacuous with 2 Connectors!)
AtMostOneChild ==
    childCount <= 1

\* SIGKILL is never sent to a PID already reaped by child.wait()
NeverKillReapedPid ==
    ~killedReapedPid

\* A kill() during connect_inner never lets the stale connector resurrect the server
NoResurrectionAfterKill ==
    ~resurrectedAfterKill

\* A dropped-state call error from an old connection generation never tears down a newer server
StaleCallNeverClobbersNewerConn ==
    ~clobberedNewerConn

\* Headless elicitation refusal never tears down a healthy stdio server
HeadlessNeverKillsHealthyServer ==
    ~healthyKilledHeadless

\* Concurrent rebuild_index commits never regress ToolIndex to an older tool version
ToolIndexMonotonic ==
    alive => indexToolsVer >= maxIndexVer

\* Liveness Properties

\* Once the child process dies, read_loop eventually marks the server non-alive & non-Up
CrashEventuallyDetected ==
    []((alive /\ childCount = 0) => <>(~alive /\ health /= "Up"))

\* kill()/shutdown() always completes without blocking indefinitely on user elicitation
KillEventuallyCompletes ==
    [](killRequested => <>(~killRequested /\ ~alive /\ childCount = 0))

\* A pending tools/list_changed notification is eventually processed (unless server stops)
ToolsRefreshEventuallyApplied ==
    []((alive /\ toolsListChanged) => <>(~toolsListChanged \/ ~alive))

=============================================================================
