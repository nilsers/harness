------------------------- MODULE McpStdioTransport -------------------------
(*
 * TLA+ specification of the MCP stdio NDJSON JSON-RPC transport:
 * request ID correlation, PendingMap and ProgressTokens lifecycle,
 * two-step NDJSON framing (body + newline) cancel safety, read_loop
 * shared frame router (client response vs. server-initiated request),
 * stdout EOF draining, and abort_stdio_connection / Drop cleanup.
 *
 * Source files modeled:
 *   - crates/harness-mcp/src/stdio.rs (PendingMap, ProgressTokens, read_loop,
 *       abort_stdio_connection, stdio_send_request at L24-L351)
 *   - crates/harness-mcp/src/client/lifecycle.rs (connect_stdio, Drop)
 *
 * BugMode values:
 *   - "None": target sound specification (all invariants & liveness hold).
 *   - "PendingMapLeak": models stdio.rs:125-133, 317-333 where read_loop uses
 *       guard.get(&id) and stdio_send_request never removes id on Ok reply.
 *   - "ProgressTokenWriteErrLeak": models stdio.rs:295-310 early returns on
 *       stdin.write_all error removing pending[id] but leaking progress_tokens.
 *   - "CancelDropMapLeak": models stdio.rs:265-336 lacking an RAII Drop guard
 *       so future cancellation leaks both pending[id] and progress_tokens.
 *   - "MidWriteCancelCorruptsFraming": models stdio.rs:295-310 performing two
 *       non-cancel-safe write_all calls (body then "\n"); cancelling between
 *       them without poisoning the transport leaves a half-written NDJSON line.
 *   - "PostEofHang": models stdio.rs:155-175, 288-333 where read_loop exits
 *       on EOF without marking pending closed, hanging late sends until timeout.
 *   - "ServerReqIdCollision": models stdio.rs:111-133 routing any JSON object
 *       with numeric id into PendingMap even when "method" is present.
 *)

EXTENDS Integers, FiniteSets

CONSTANTS
    MaxReqs,   \* Maximum sequential client requests modeled (e.g., 2)
    BugMode    \* "None" | "PendingMapLeak" | "ProgressTokenWriteErrLeak"
               \* | "CancelDropMapLeak" | "MidWriteCancelCorruptsFraming"
               \* | "PostEofHang" | "ServerReqIdCollision"

ASSUME MaxReqs \in Nat /\ MaxReqs >= 2
ASSUME BugMode \in {"None", "PendingMapLeak", "ProgressTokenWriteErrLeak",
                    "CancelDropMapLeak", "MidWriteCancelCorruptsFraming",
                    "PostEofHang", "ServerReqIdCollision"}

ReqIds == 1..MaxReqs

VARIABLES
    callerPhase,        \* "Idle" | "WritingBody" | "WritingNewline" | "AwaitReply" | "Done"
    nextId,             \* 1..(MaxReqs + 1)
    activeId,           \* 0..MaxReqs
    pendingIds,         \* SUBSET ReqIds (entries in PendingMap)
    progressTokens,     \* SUBSET ReqIds (entries in ProgressTokens)
    readerAlive,        \* read_loop task running
    transportPoisoned,  \* Transport aborted / closed (no further writes allowed)
    stdinHalfLine,      \* Partial NDJSON line without "\n" left in stdin buffer
    framingCorrupt,     \* Next write appended onto an unterminated half-line
    inFlightWireIds,    \* SUBSET ReqIds written completely to stdin
    replyStatus,        \* "None" | "Ok" | "TransportErr" | "ServerReqCollision"
    serverReqMisrouted  \* Server-initiated JSON-RPC request resolved a client PendingMap entry

vars == <<
    callerPhase, nextId, activeId, pendingIds, progressTokens,
    readerAlive, transportPoisoned, stdinHalfLine, framingCorrupt,
    inFlightWireIds, replyStatus, serverReqMisrouted
>>

TypeOK ==
    /\ callerPhase \in {"Idle", "WritingBody", "WritingNewline", "AwaitReply", "Done"}
    /\ nextId \in 1..(MaxReqs + 1)
    /\ activeId \in 0..MaxReqs
    /\ pendingIds \subseteq ReqIds
    /\ progressTokens \subseteq ReqIds
    /\ readerAlive \in BOOLEAN
    /\ transportPoisoned \in BOOLEAN
    /\ stdinHalfLine \in BOOLEAN
    /\ framingCorrupt \in BOOLEAN
    /\ inFlightWireIds \subseteq ReqIds
    /\ replyStatus \in {"None", "Ok", "TransportErr", "ServerReqCollision"}
    /\ serverReqMisrouted \in BOOLEAN

Init ==
    /\ callerPhase = "Idle"
    /\ nextId = 1
    /\ activeId = 0
    /\ pendingIds = {}
    /\ progressTokens = {}
    /\ readerAlive = TRUE
    /\ transportPoisoned = FALSE
    /\ stdinHalfLine = FALSE
    /\ framingCorrupt = FALSE
    /\ inFlightWireIds = {}
    /\ replyStatus = "None"
    /\ serverReqMisrouted = FALSE

\* Caller begins request: rejects immediately if transportPoisoned (unless PostEofHang bug!)
BeginRequest ==
    /\ callerPhase = "Idle"
    /\ nextId <= MaxReqs
    /\ IF transportPoisoned /\ BugMode /= "PostEofHang"
       THEN /\ callerPhase' = "Done"
            /\ UNCHANGED <<nextId, activeId, pendingIds, progressTokens, replyStatus>>
       ELSE /\ activeId' = nextId
            /\ nextId' = nextId + 1
            /\ pendingIds' = pendingIds \union {nextId}
            /\ progressTokens' = progressTokens \union {nextId}
            /\ callerPhase' = "WritingBody"
            /\ replyStatus' = "None"
    /\ UNCHANGED <<readerAlive, transportPoisoned, stdinHalfLine, framingCorrupt,
                   inFlightWireIds, serverReqMisrouted>>

\* Write Step 1: write serialized JSON body to stdin (or fail)
WriteBody(writeOk) ==
    /\ callerPhase = "WritingBody"
    /\ writeOk \in BOOLEAN
    /\ IF writeOk
       THEN /\ framingCorrupt' = (framingCorrupt \/ stdinHalfLine)
            /\ stdinHalfLine' = TRUE
            /\ callerPhase' = "WritingNewline"
            /\ UNCHANGED <<pendingIds, progressTokens, activeId, replyStatus>>
       ELSE \* Write error -> target cleans both maps; ProgressTokenWriteErrLeak leaves token!
            /\ pendingIds' = pendingIds \ {activeId}
            /\ progressTokens' = IF BugMode = "ProgressTokenWriteErrLeak"
                                 THEN progressTokens
                                 ELSE progressTokens \ {activeId}
            /\ activeId' = 0
            /\ replyStatus' = "TransportErr"
            /\ callerPhase' = IF nextId > MaxReqs THEN "Done" ELSE "Idle"
            /\ UNCHANGED <<stdinHalfLine, framingCorrupt>>
    /\ UNCHANGED <<nextId, readerAlive, transportPoisoned, inFlightWireIds,
                   serverReqMisrouted>>

\* Write Step 2: write terminating "\n" and flush
WriteNewline(writeOk) ==
    /\ callerPhase = "WritingNewline"
    /\ writeOk \in BOOLEAN
    /\ IF writeOk
       THEN /\ stdinHalfLine' = FALSE
            /\ inFlightWireIds' = inFlightWireIds \union {activeId}
            /\ callerPhase' = "AwaitReply"
            /\ UNCHANGED <<pendingIds, progressTokens, activeId, transportPoisoned, replyStatus>>
       ELSE /\ pendingIds' = pendingIds \ {activeId}
            /\ progressTokens' = IF BugMode = "ProgressTokenWriteErrLeak"
                                 THEN progressTokens
                                 ELSE progressTokens \ {activeId}
            /\ activeId' = 0
            /\ transportPoisoned' = IF BugMode = "MidWriteCancelCorruptsFraming"
                                    THEN transportPoisoned ELSE TRUE
            /\ replyStatus' = "TransportErr"
            /\ callerPhase' = IF nextId > MaxReqs THEN "Done" ELSE "Idle"
            /\ UNCHANGED <<stdinHalfLine, inFlightWireIds>>
    /\ UNCHANGED <<nextId, readerAlive, framingCorrupt, serverReqMisrouted>>

\* Shared read_loop frame router: handles both client "Response" and server-initiated "ServerReq"
RouteIncomingFrame(frameKind) ==
    /\ readerAlive
    /\ frameKind \in {"Response", "ServerReq"}
    /\ activeId \in pendingIds
    /\ replyStatus = "None"
    /\ IF frameKind = "Response"
       THEN /\ activeId \in inFlightWireIds
            /\ inFlightWireIds' = inFlightWireIds \ {activeId}
            /\ replyStatus' = "Ok"
            /\ pendingIds' = IF BugMode = "PendingMapLeak"
                             THEN pendingIds
                             ELSE pendingIds \ {activeId}
            /\ UNCHANGED serverReqMisrouted
       ELSE \* frameKind = "ServerReq" (carries "method" and matching numeric id)
            IF BugMode = "ServerReqIdCollision"
            THEN /\ replyStatus' = "ServerReqCollision"
                 /\ serverReqMisrouted' = TRUE
                 /\ UNCHANGED <<inFlightWireIds, pendingIds>>
            ELSE \* Target checks "method" absent before matching PendingMap -> ignores cleanly
                 UNCHANGED <<inFlightWireIds, pendingIds, replyStatus, serverReqMisrouted>>
    /\ UNCHANGED <<callerPhase, nextId, activeId, progressTokens, readerAlive,
                   transportPoisoned, stdinHalfLine, framingCorrupt>>

\* read_loop encounters stdout EOF or abort_stdio_connection runs
ReaderEofOrAbort ==
    /\ readerAlive
    /\ readerAlive' = FALSE
    /\ transportPoisoned' = TRUE
    /\ inFlightWireIds' = {}
    /\ IF activeId \in pendingIds /\ replyStatus = "None"
       THEN /\ replyStatus' = "TransportErr"
            /\ pendingIds' = {}
       ELSE /\ pendingIds' = {}
            /\ UNCHANGED replyStatus
    /\ UNCHANGED <<callerPhase, nextId, activeId, progressTokens,
                   stdinHalfLine, framingCorrupt, serverReqMisrouted>>

\* Caller receives reply and cleans up maps
CallerFinishRequest ==
    /\ callerPhase = "AwaitReply"
    /\ replyStatus /= "None"
    /\ progressTokens' = progressTokens \ {activeId}
    /\ pendingIds' = IF BugMode = "PendingMapLeak" /\ replyStatus = "Ok"
                     THEN pendingIds
                     ELSE pendingIds \ {activeId}
    /\ activeId' = 0
    /\ replyStatus' = "None"
    /\ callerPhase' = IF nextId > MaxReqs \/ ~readerAlive THEN "Done" ELSE "Idle"
    /\ UNCHANGED <<nextId, readerAlive, transportPoisoned, stdinHalfLine,
                   framingCorrupt, inFlightWireIds, serverReqMisrouted>>

\* Caller future cancelled / dropped mid-write or while awaiting reply
CallerCancel ==
    /\ callerPhase \in {"WritingBody", "WritingNewline", "AwaitReply"}
    /\ readerAlive
    /\ IF BugMode = "CancelDropMapLeak"
       THEN \* Bug (stdio.rs:265-336): no RAII Drop guard -> leaks pending & progress_tokens!
            UNCHANGED <<pendingIds, progressTokens>>
       ELSE /\ pendingIds' = pendingIds \ {activeId}
            /\ progressTokens' = progressTokens \ {activeId}
    /\ activeId' = 0
    /\ replyStatus' = "None"
    \* Target poisons transport if cancelled mid-line (stdinHalfLine = TRUE) so next call cannot corrupt framing!
    /\ transportPoisoned' = IF stdinHalfLine /\ BugMode /= "MidWriteCancelCorruptsFraming"
                            THEN TRUE ELSE transportPoisoned
    /\ callerPhase' = IF nextId > MaxReqs THEN "Done" ELSE "Idle"
    /\ UNCHANGED <<nextId, readerAlive, stdinHalfLine, framingCorrupt,
                   inFlightWireIds, serverReqMisrouted>>

Quiescent ==
    /\ (callerPhase = "Done"
        \/ (BugMode = "PostEofHang" /\ callerPhase = "AwaitReply" /\ ~readerAlive /\ replyStatus = "None"))
    /\ UNCHANGED vars

Next ==
    \/ BeginRequest
    \/ \E ok \in BOOLEAN : WriteBody(ok)
    \/ \E ok \in BOOLEAN : WriteNewline(ok)
    \/ \E fk \in {"Response", "ServerReq"} : RouteIncomingFrame(fk)
    \/ ReaderEofOrAbort
    \/ CallerFinishRequest
    \/ CallerCancel
    \/ Quiescent

Fairness ==
    /\ WF_vars(BeginRequest)
    /\ WF_vars(WriteBody(TRUE))
    /\ WF_vars(WriteNewline(TRUE))
    /\ WF_vars(RouteIncomingFrame("Response") \/ ReaderEofOrAbort)
    /\ WF_vars(CallerFinishRequest)

Spec == Init /\ [][Next]_vars /\ Fairness

-----------------------------------------------------------------------------
\* Safety Invariants

\* Zero PendingMap or ProgressTokens entries leak once caller returns to Idle/Done
NoMapLeakWhenIdle ==
    callerPhase \in {"Idle", "Done"} => (pendingIds = {} /\ progressTokens = {})

\* Cancelled or failed mid-line writes never corrupt NDJSON framing on stdin
FramingAlwaysValid ==
    ~framingCorrupt

\* Server-initiated JSON-RPC requests never collide with or resolve client calls
NoServerReqMisroute ==
    ~serverReqMisrouted

\* Liveness Properties

\* After stdout EOF, an awaiting caller wakes promptly rather than hanging until timeout
PostEofWakesPromptly ==
    []((callerPhase = "AwaitReply" /\ ~readerAlive) => <>(callerPhase \in {"Idle", "Done"}))

=============================================================================
