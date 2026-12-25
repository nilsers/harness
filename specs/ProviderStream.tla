--------------------------- MODULE ProviderStream ---------------------------
(*
 * TLA+ specification of the Provider::stream contract, SSE-to-ProviderEvent
 * consumption in turn.rs, multi-tool argument-delta correlation, terminal
 * StopReason / Done ordering, CancelToken responsiveness, and OpenAiClient
 * atomic (model, reasoning_effort) request snapshotting.
 *
 * Source files modeled:
 *   - crates/harness-providers/src/lib.rs (CanonicalRequest, ProviderEvent,
 *       StopReason, Provider::stream at L724-L845)
 *   - crates/harness-providers/src/openai_compatible.rs (OpenAiClient split
 *       RwLocks, provider_stream, stream at L23-L33, L163-L259, L337-L370)
 *   - crates/harness-agent/src/agent/turn.rs (run_llm_round stream consumer
 *       at L344-L403)
 *
 * BugMode values:
 *   - "None": target sound specification (all invariants & liveness hold).
 *   - "InterleavedToolArgsCorruption": models lib.rs:737 + turn.rs:384-388
 *       where ToolCallArgsDelta carries no tool-call ID/index and appends to
 *       calls.last_mut(), corrupting call 1 when call 2 starts first.
 *   - "BufferedUncancellableStream": models openai_compatible.rs:163-196,
 *       337-343 awaiting full chat_completion_stream while ignoring CancelToken.
 *   - "WrongStopReasonForTools": models openai_compatible.rs:195 / lib.rs:841
 *       hardcoding Done(StopReason::EndTurn) even when tool_calls were emitted.
 *   - "SplitLockModelEffortRace": models openai_compatible.rs:231-259, 361-370
 *       reading self.model and self.reasoning_effort under separate RwLocks
 *       while a concurrent set_model(M2) runs.
 *)

EXTENDS Integers, Sequences, FiniteSets

CONSTANTS
    BugMode   \* "None" | "InterleavedToolArgsCorruption"
              \* | "BufferedUncancellableStream" | "WrongStopReasonForTools"
              \* | "SplitLockModelEffortRace"

ASSUME BugMode \in {"None", "InterleavedToolArgsCorruption",
                    "BufferedUncancellableStream", "WrongStopReasonForTools",
                    "SplitLockModelEffortRace"}

Models == {"M1", "M2"}
\* Each model has its own configured reasoning effort: M1 -> "low", M2 -> "high"
EffortFor(m) == IF m = "M1" THEN "low" ELSE "high"
CallIds == {1, 2}

VARIABLES
    \* --- OpenAiClient request snapshot state ---
    clientModel,       \* Current active model in OpenAiClient
    clientLockHeld,    \* Single RwLock held across (model, effort) snapshot in target mode
    reqPhase,          \* "Idle" | "SnapModel" | "Streaming" | "Done" | "Cancelled"
    reqModel,          \* "None" | Models
    reqEffort,         \* "None" | "low" | "high"
    \* --- Provider::stream event protocol state ---
    startedCalls,      \* SUBSET CallIds
    lastStartedCall,   \* 0..2
    callArgsTag,       \* [CallIds -> {"None", "Own", "Corrupt"}]
    doneCount,         \* 0..2
    stopReason,        \* "None" | "EndTurn" | "ToolUse"
    postDoneEvent,     \* Event emitted after Done
    cancelSignalled,   \* CancelToken toggled to TRUE
    serverStillSending \* Remote SSE server has not finished yet (for liveness test)

vars == <<
    clientModel, clientLockHeld, reqPhase, reqModel, reqEffort, startedCalls,
    lastStartedCall, callArgsTag, doneCount, stopReason, postDoneEvent,
    cancelSignalled, serverStillSending
>>

TypeOK ==
    /\ clientModel \in Models
    /\ clientLockHeld \in BOOLEAN
    /\ reqPhase \in {"Idle", "SnapModel", "Streaming", "Done", "Cancelled"}
    /\ reqModel \in ({"None"} \union Models)
    /\ reqEffort \in {"None", "low", "high"}
    /\ startedCalls \subseteq CallIds
    /\ lastStartedCall \in 0..2
    /\ callArgsTag \in [CallIds -> {"None", "Own", "Corrupt"}]
    /\ doneCount \in 0..2
    /\ stopReason \in {"None", "EndTurn", "ToolUse"}
    /\ postDoneEvent \in BOOLEAN
    /\ cancelSignalled \in BOOLEAN
    /\ serverStillSending \in BOOLEAN

Init ==
    /\ clientModel = "M1"
    /\ clientLockHeld = FALSE
    /\ reqPhase = "Idle"
    /\ reqModel = "None"
    /\ reqEffort = "None"
    /\ startedCalls = {}
    /\ lastStartedCall = 0
    /\ callArgsTag = [c \in CallIds |-> "None"]
    /\ doneCount = 0
    /\ stopReason = "None"
    /\ postDoneEvent = FALSE
    /\ cancelSignalled = FALSE
    /\ serverStillSending = TRUE

\* Concurrent UI / command switches active model in OpenAiClient (blocked while single RwLock held)
SwitchClientModel ==
    /\ clientModel = "M1"
    /\ ~clientLockHeld
    /\ clientModel' = "M2"
    /\ UNCHANGED <<clientLockHeld, reqPhase, reqModel, reqEffort, startedCalls,
                   lastStartedCall, callArgsTag, doneCount, stopReason,
                   postDoneEvent, cancelSignalled, serverStillSending>>

\* Step 1 of outbound request: read active model (under unified RwLock in target mode;
\* unlocked before effort lookup in SplitLockModelEffortRace)
BeginRequest ==
    /\ reqPhase = "Idle"
    /\ reqModel' = clientModel
    /\ reqPhase' = "SnapModel"
    /\ clientLockHeld' = (BugMode /= "SplitLockModelEffortRace")
    /\ UNCHANGED <<clientModel, reqEffort, startedCalls, lastStartedCall,
                   callArgsTag, doneCount, stopReason, postDoneEvent,
                   cancelSignalled, serverStillSending>>

\* Step 2 of outbound request: read effort for model, release lock, begin streaming
SnapshotEffortAndSend ==
    /\ reqPhase = "SnapModel"
    /\ reqEffort' = EffortFor(clientModel)
    /\ clientLockHeld' = FALSE
    /\ reqPhase' = "Streaming"
    /\ UNCHANGED <<clientModel, reqModel, startedCalls, lastStartedCall,
                   callArgsTag, doneCount, stopReason, postDoneEvent,
                   cancelSignalled, serverStillSending>>

\* Stream emits ToolCallStart(id) for call 1 or 2
EmitToolCallStart(id) ==
    /\ reqPhase = "Streaming"
    /\ doneCount = 0
    /\ id \in CallIds
    /\ id \notin startedCalls
    /\ startedCalls' = startedCalls \union {id}
    /\ lastStartedCall' = id
    /\ UNCHANGED <<clientModel, clientLockHeld, reqPhase, reqModel, reqEffort,
                   callArgsTag, doneCount, stopReason, postDoneEvent,
                   cancelSignalled, serverStillSending>>

\* Stream emits ToolCallArgsDelta targeted for call id (may interleave across calls 1 & 2)
EmitToolCallArgsDelta(id) ==
    /\ reqPhase = "Streaming"
    /\ doneCount = 0
    /\ id \in startedCalls
    /\ callArgsTag[id] = "None"
    /\ LET targetId == IF BugMode = "InterleavedToolArgsCorruption"
                       THEN lastStartedCall   \* Bug: appends to calls.last_mut()!
                       ELSE id                \* Target: delta carries explicit call id
           newTag == IF targetId = id THEN "Own" ELSE "Corrupt"
       IN callArgsTag' = [callArgsTag EXCEPT ![targetId] =
                            IF @ = "Corrupt" \/ newTag = "Corrupt" THEN "Corrupt" ELSE "Own"]
    /\ UNCHANGED <<clientModel, clientLockHeld, reqPhase, reqModel, reqEffort,
                   startedCalls, lastStartedCall, doneCount, stopReason,
                   postDoneEvent, cancelSignalled, serverStillSending>>

\* Stream finishes cleanly with ProviderEvent::Done(stopReason)
EmitDone ==
    /\ reqPhase = "Streaming"
    /\ doneCount = 0
    /\ doneCount' = 1
    /\ stopReason' = IF startedCalls = {}
                     THEN "EndTurn"
                     ELSE IF BugMode = "WrongStopReasonForTools"
                          THEN "EndTurn"   \* Bug: hardcodes EndTurn even with tool_calls!
                          ELSE "ToolUse"
    /\ serverStillSending' = FALSE
    /\ reqPhase' = "Done"
    /\ UNCHANGED <<clientModel, clientLockHeld, reqModel, reqEffort, startedCalls,
                   lastStartedCall, callArgsTag, postDoneEvent, cancelSignalled>>

\* User toggles CancelToken while stream is active
SignalCancel ==
    /\ reqPhase = "Streaming"
    /\ ~cancelSignalled
    /\ cancelSignalled' = TRUE
    /\ UNCHANGED <<clientModel, clientLockHeld, reqPhase, reqModel, reqEffort,
                   startedCalls, lastStartedCall, callArgsTag, doneCount,
                   stopReason, postDoneEvent, serverStillSending>>

\* Stream observes CancelToken and aborts promptly even while remote server is still sending.
\* Under BufferedUncancellableStream, provider_stream ignores CancelToken until server finishes!
ObserveCancel ==
    /\ reqPhase = "Streaming"
    /\ cancelSignalled
    /\ ~(BugMode = "BufferedUncancellableStream" /\ serverStillSending)
    /\ reqPhase' = "Cancelled"
    /\ UNCHANGED <<clientModel, clientLockHeld, reqModel, reqEffort, startedCalls,
                   lastStartedCall, callArgsTag, doneCount, stopReason,
                   postDoneEvent, cancelSignalled, serverStillSending>>

\* Remote server may stall indefinitely while sending (NOT fair), or eventually complete
Quiescent ==
    /\ (reqPhase \in {"Done", "Cancelled"}
        \/ (BugMode = "BufferedUncancellableStream" /\ reqPhase = "Streaming" /\ cancelSignalled))
    /\ UNCHANGED vars

Next ==
    \/ SwitchClientModel
    \/ BeginRequest
    \/ SnapshotEffortAndSend
    \/ \E id \in CallIds : EmitToolCallStart(id)
    \/ \E id \in CallIds : EmitToolCallArgsDelta(id)
    \/ EmitDone
    \/ SignalCancel
    \/ ObserveCancel
    \/ Quiescent

\* Notice EmitDone is NOT given weak fairness when cancelSignalled is TRUE,
\* so liveness proves CancelToken interrupts a stalled/slow remote stream!
Fairness ==
    /\ WF_vars(BeginRequest)
    /\ WF_vars(SnapshotEffortAndSend)
    /\ WF_vars(ObserveCancel)

Spec == Init /\ [][Next]_vars /\ Fairness

-----------------------------------------------------------------------------
\* Safety Invariants

\* Outbound request's (model, reasoning_effort) pair is atomically consistent
AtomicModelEffortSnapshot ==
    reqPhase \in {"Streaming", "Done", "Cancelled"} =>
        (reqModel \in Models /\ reqEffort = EffortFor(reqModel))

\* Every ToolCallArgsDelta lands on its own matching tool call (no cross-call corruption)
ArgsDeltaRoutedToMatchingCall ==
    \A c \in CallIds : callArgsTag[c] /= "Corrupt"

\* ProviderEvent::Done is emitted at most once and never followed by further events
DoneAtMostOnceAndTerminal ==
    doneCount <= 1 /\ ~postDoneEvent

\* StopReason accurately reflects whether tool calls were emitted
StopReasonMatchesToolCalls ==
    reqPhase = "Done" =>
        IF startedCalls = {} THEN stopReason = "EndTurn" ELSE stopReason = "ToolUse"

\* Liveness Properties

\* Toggling CancelToken interrupts an active stream promptly even if the server stalls
CancelInterruptsStreamPromptly ==
    [](cancelSignalled => <>(reqPhase \in {"Done", "Cancelled"}))

=============================================================================
