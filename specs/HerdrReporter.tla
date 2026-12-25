--------------------------- MODULE HerdrReporter ---------------------------
(*
 * TLA+ specification of the asynchronous Herdr status reporter:
 * watch::channel latest-wins coalescing, single-flight run_worker execution,
 * strictly monotonic AtomicU64 SeqGenerator, delivery-safe deduplication,
 * abort-before-release ordering, and external daemon monotonic-seq acceptance.
 *
 * Source files modeled:
 *   - crates/harness-agent/src/herdr/reporter.rs (SeqGenerator, HerdrReporter,
 *       report, release, run_worker, run_herdr_command)
 *
 * Note: Liveness property ReleaseEventuallyDelivered assumes the best-effort
 * 1s release-agent subprocess succeeds under fairness.
 *
 * BugMode values:
 *   - "None": target sound specification (all invariants & liveness hold).
 *   - "DedupSwallowsFailedReport": models reporter.rs:105-108 deduplicating on
 *       last_submitted before delivery succeeds, dropping retries on failure.
 *   - "AbaDedupBug": regression witness for unsound dedup ignoring inFlight
 *       messages (Submit Working -> Idle in-flight -> Working dropped).
 *   - "ReleaseWithoutAbort": regression witness (already satisfied by
 *       reporter.rs:116-123) verifying abort-before-release prevents
 *       post-release report-agent spawns and daemon state regression.
 *)

EXTENDS Integers, FiniteSets

CONSTANTS
    MaxSubmits,   \* Maximum report() calls modeled (3 exercises ABA sequences)
    BugMode       \* "None" | "DedupSwallowsFailedReport" | "AbaDedupBug"
                  \* | "ReleaseWithoutAbort"

ASSUME MaxSubmits \in Nat /\ MaxSubmits >= 3
ASSUME BugMode \in {"None", "DedupSwallowsFailedReport", "AbaDedupBug",
                    "ReleaseWithoutAbort"}

ReportStates == {"Idle", "Working", "Blocked"}
AllStates == {"Idle", "Working", "Blocked", "Released"}
MaxSeq == MaxSubmits * 2 + 2

VARIABLES
    submits,             \* 0..MaxSubmits
    desiredState,        \* AllStates
    watchSlot,           \* "None" | ReportStates (latest-wins watch channel)
    lastDelivered,       \* "None" | ReportStates (confirmed delivered state)
    lastSubmitted,       \* "None" | ReportStates (dedup cache)
    seqCounter,          \* 0..MaxSeq (strictly monotonic AtomicU64)
    failBudget,          \* Bounded transient CLI failures (0..1)
    workerAlive,         \* run_worker task active
    workerBusy,          \* Single-flight worker currently awaiting child subprocess
    inFlight,            \* SUBSET [state: AllStates, seq: 1..MaxSeq]
    releaseStarted,      \* release() entered
    releaseSeq,          \* 0..MaxSeq (seq assigned to release-agent; 0 if not sent)
    daemonState,         \* AllStates accepted by external herdr daemon
    daemonSeq,           \* 0..MaxSeq highest seq accepted by daemon
    daemonEverReleased,  \* TRUE once daemon has accepted Released
    spawnedAfterRelease  \* report-agent spawned after release() started

vars == <<
    submits, desiredState, watchSlot, lastDelivered, lastSubmitted,
    seqCounter, failBudget, workerAlive, workerBusy, inFlight,
    releaseStarted, releaseSeq, daemonState, daemonSeq,
    daemonEverReleased, spawnedAfterRelease
>>

TypeOK ==
    /\ submits \in 0..MaxSubmits
    /\ desiredState \in AllStates
    /\ watchSlot \in ({"None"} \union ReportStates)
    /\ lastDelivered \in ({"None"} \union ReportStates)
    /\ lastSubmitted \in ({"None"} \union ReportStates)
    /\ seqCounter \in 0..MaxSeq
    /\ failBudget \in 0..1
    /\ workerAlive \in BOOLEAN
    /\ workerBusy \in BOOLEAN
    /\ inFlight \subseteq [state: AllStates, seq: 1..MaxSeq]
    /\ releaseStarted \in BOOLEAN
    /\ releaseSeq \in 0..MaxSeq
    /\ daemonState \in AllStates
    /\ daemonSeq \in 0..MaxSeq
    /\ daemonEverReleased \in BOOLEAN
    /\ spawnedAfterRelease \in BOOLEAN

Init ==
    /\ submits = 0
    /\ desiredState = "Idle"
    /\ watchSlot = "None"
    /\ lastDelivered = "None"
    /\ lastSubmitted = "None"
    /\ seqCounter = 0
    /\ failBudget = 1
    /\ workerAlive = TRUE
    /\ workerBusy = FALSE
    /\ inFlight = {}
    /\ releaseStarted = FALSE
    /\ releaseSeq = 0
    /\ daemonState = "Idle"
    /\ daemonSeq = 0
    /\ daemonEverReleased = FALSE
    /\ spawnedAfterRelease = FALSE

\* Caller submits a new status snapshot (latest-wins overwrite into watch::channel)
SubmitReport(st) ==
    /\ ~releaseStarted
    /\ submits < MaxSubmits
    /\ st \in ReportStates
    /\ submits' = submits + 1
    /\ desiredState' = st
    /\ IF BugMode = "DedupSwallowsFailedReport"
       THEN \* Bug (reporter.rs:105-108): dedups against lastSubmitted before delivery
            IF st = lastSubmitted
            THEN UNCHANGED <<watchSlot, lastSubmitted>>
            ELSE /\ watchSlot' = st
                 /\ lastSubmitted' = st
       ELSE IF BugMode = "AbaDedupBug"
       THEN \* Unsound ABA dedup: ignores contradictory report still in inFlight!
            IF st = lastDelivered /\ watchSlot = "None"
            THEN UNCHANGED <<watchSlot, lastSubmitted>>
            ELSE /\ watchSlot' = st
                 /\ lastSubmitted' = st
       ELSE \* Target sound dedup: only skip if delivered, watch empty, AND no contradictory inFlight
            IF st = lastDelivered /\ watchSlot = "None" /\ inFlight = {}
            THEN UNCHANGED <<watchSlot, lastSubmitted>>
            ELSE /\ watchSlot' = st
                 /\ lastSubmitted' = st
    /\ UNCHANGED <<lastDelivered, seqCounter, failBudget, workerAlive, workerBusy,
                   inFlight, releaseStarted, releaseSeq, daemonState, daemonSeq,
                   daemonEverReleased, spawnedAfterRelease>>

\* Single-flight run_worker reads latest watchSlot, allocates seq, spawns herdr CLI
WorkerDispatch ==
    /\ workerAlive
    /\ ~workerBusy
    /\ watchSlot /= "None"
    /\ seqCounter + 1 < MaxSeq  \* Reserve seq headroom for StartRelease
    /\ seqCounter' = seqCounter + 1
    /\ workerBusy' = TRUE
    /\ inFlight' = inFlight \union {[state |-> watchSlot, seq |-> seqCounter + 1]}
    /\ watchSlot' = "None"
    /\ spawnedAfterRelease' = (spawnedAfterRelease \/ releaseStarted)
    /\ UNCHANGED <<submits, desiredState, lastDelivered, lastSubmitted,
                   failBudget, workerAlive, releaseStarted, releaseSeq,
                   daemonState, daemonSeq, daemonEverReleased>>

\* Spawned report-agent subprocess fails transiently (e.g., timeout / socket error)
SubprocessFails(msg) ==
    /\ msg \in inFlight
    /\ msg.state /= "Released"
    /\ failBudget > 0
    /\ failBudget' = failBudget - 1
    /\ inFlight' = inFlight \ {msg}
    /\ workerBusy' = FALSE
    /\ IF BugMode /= "DedupSwallowsFailedReport" /\ ~releaseStarted /\ watchSlot = "None" /\ msg.state = desiredState
       THEN watchSlot' = desiredState
       ELSE UNCHANGED watchSlot
    /\ UNCHANGED <<submits, desiredState, lastDelivered, lastSubmitted,
                   seqCounter, workerAlive, releaseStarted, releaseSeq,
                   daemonState, daemonSeq, daemonEverReleased, spawnedAfterRelease>>

\* External herdr daemon receives subprocess call and applies iff seq > daemonSeq
DaemonAccept(msg) ==
    /\ msg \in inFlight
    /\ inFlight' = inFlight \ {msg}
    /\ workerBusy' = IF msg.state = "Released" THEN workerBusy ELSE FALSE
    /\ IF msg.seq > daemonSeq
       THEN /\ daemonSeq' = msg.seq
            /\ daemonState' = msg.state
            /\ daemonEverReleased' = (daemonEverReleased \/ msg.state = "Released")
            /\ lastDelivered' = IF msg.state \in ReportStates THEN msg.state ELSE lastDelivered
       ELSE UNCHANGED <<daemonSeq, daemonState, daemonEverReleased, lastDelivered>>
    /\ UNCHANGED <<submits, desiredState, watchSlot, lastSubmitted,
                   seqCounter, failBudget, workerAlive, releaseStarted,
                   releaseSeq, spawnedAfterRelease>>

\* Caller invokes release(): aborts & joins run_worker (unless ReleaseWithoutAbort),
\* allocates strictly higher seq, and sends release-agent.
StartRelease ==
    /\ ~releaseStarted
    /\ seqCounter < MaxSeq
    /\ releaseStarted' = TRUE
    /\ desiredState' = "Released"
    /\ seqCounter' = seqCounter + 1
    /\ releaseSeq' = seqCounter + 1
    /\ inFlight' = inFlight \union {[state |-> "Released", seq |-> seqCounter + 1]}
    /\ IF BugMode = "ReleaseWithoutAbort"
       THEN UNCHANGED <<workerAlive, workerBusy, watchSlot>>
       ELSE /\ workerAlive' = FALSE
            /\ workerBusy' = FALSE
            /\ watchSlot' = "None"
    /\ UNCHANGED <<submits, lastDelivered, lastSubmitted, failBudget,
                   daemonState, daemonSeq, daemonEverReleased, spawnedAfterRelease>>

\* Quiescent idling (app running with no pending work, or already released)
Quiescent ==
    /\ watchSlot = "None"
    /\ inFlight = {}
    /\ UNCHANGED vars

Next ==
    \/ \E st \in ReportStates : SubmitReport(st)
    \/ WorkerDispatch
    \/ \E m \in inFlight : SubprocessFails(m)
    \/ \E m \in inFlight : DaemonAccept(m)
    \/ StartRelease
    \/ Quiescent

Fairness ==
    /\ WF_vars(WorkerDispatch)
    /\ WF_vars(\E m \in inFlight : DaemonAccept(m))

Spec == Init /\ [][Next]_vars /\ Fairness

-----------------------------------------------------------------------------
\* Safety Invariants

\* No report-agent subprocess is spawned once release() has begun
NoReportAfterRelease ==
    ~spawnedAfterRelease

\* release-agent's seq is strictly greater than every report-agent's seq
ReleaseSeqStrictlyGreatest ==
    releaseSeq > 0 =>
        \A m \in inFlight : m.state /= "Released" => m.seq < releaseSeq

\* Once daemon accepts Released, it never regresses to any earlier report state
ReleasedIsTerminalAtDaemon ==
    daemonEverReleased => daemonState = "Released"

\* Liveness Properties

\* Under fairness (assuming release CLI succeeds), release() is eventually applied
ReleaseEventuallyDelivered ==
    [](releaseStarted => <>(daemonState = "Released"))

\* Before release, a submitted Working state is eventually delivered or superseded
WorkingEventuallyDeliveredOrSuperseded ==
    []((desiredState = "Working" /\ ~releaseStarted) =>
        <>(daemonState = "Working" \/ desiredState /= "Working" \/ releaseStarted))

=============================================================================
