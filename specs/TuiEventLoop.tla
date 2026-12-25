---------------------------- MODULE TuiEventLoop ----------------------------
(*
 * TLA+ specification of the Harness TUI event loop: ActiveTask lifecycle
 * (Turn vs. Background), generation-attributed TurnFinished/UserShellDone
 * delivery, FIFO queued_messages draining on TurnFinished and Background
 * cancel, multi-modal overlap & render-vs-key priority coherence, approval
 * oneshot::Sender preservation, ElicitKind::Form input reachability,
 * session-switch state reset, TitleSource::Manual precedence, bidirectional
 * ExecutionMode epoch coherence, and clean upgrade self_relaunch teardown.
 *
 * Source files modeled:
 *   - crates/harness-tui/src/tui/mod.rs (run_inner, select! loop, Event::Paste,
 *       upgrade_pending relaunch gate at L224-L231, L298-L350, L437-L557)
 *   - crates/harness-tui/src/tui/events/mod.rs (ActiveTask, dispatch_user_prompt,
 *       dispatch_user_shell, maybe_generate_session_title)
 *   - crates/harness-tui/src/tui/events/agent.rs (handle_agent_event:
 *       RequestApproval, RequestElicitation, AutoApproveChanged, TurnFinished)
 *   - crates/harness-tui/src/tui/events/cancel.rs (handle_cancel_key)
 *   - crates/harness-tui/src/tui/events/modals.rs (handle_elicitation_key)
 *   - crates/harness-tui/src/tui/events/reducer.rs (reduce_key priority ladder)
 *   - crates/harness-tui/src/tui/events/rename.rs (handle_rename_keys)
 *   - crates/harness-tui/src/ui/mod.rs (overlay render z-order at L328-L378)
 *   - crates/harness-tui/src/state/ui_impl.rs (apply_loaded_session,
 *       has_blocking_modal, persist_session at L331-L472)
 *   - crates/harness-tui/src/upgrade.rs (self_relaunch)
 *
 * BugMode values:
 *   - "None": target sound specification (all invariants & liveness hold).
 *   - "StrandedQueueOnBgCancel": models cancel.rs:59-77 clearing Background
 *       without popping queued_messages (while TurnFinished still drains).
 *   - "ZombieModalOnCancel": models events/agent.rs:290-307 clearing active_task
 *       on TurnFinished without clearing pending_approval.
 *   - "StaleDoneHijacksNextTurn": models untagged UserShellDone from an aborted
 *       Background task terminating a newly started Turn.
 *   - "FormElicitationUnreachable": models modals.rs:120 + tui/mod.rs:347
 *       blocking typing and paste during ElicitKind::Form.
 *   - "ManualTitleClobbered": models events/rename.rs:35 updating title text
 *       without setting TitleSource::Manual, letting title_rx overwrite it.
 *   - "ModeDivergence": models events/agent.rs:163-171 applying untagged
 *       AutoApproveChanged(true) after user toggled /yolo.
 *   - "ModalPriorityInversion": models ui/mod.rs:328-378 painting Help above
 *       Approval while reducer.rs:51 routes Enter directly to Approval.
 *   - "SilentOneshotOverwrite": models events/agent.rs:51-81 overwriting
 *       pending_approval on a 2nd RequestApproval, dropping the 1st oneshot.
 *   - "DirtyRelaunch": models tui/mod.rs:224-231, 552 calling self_relaunch()
 *       with dirty session, stranded queue, and without MCP shutdown.
 *   - "IncompleteSessionSwitchReset": models state/ui_impl.rs:331-356 leaving
 *       queued_messages/streaming/snapshot state from Session 1 in Session 2.
 *)

EXTENDS Integers, FiniteSets

CONSTANTS
    MaxGens,   \* Maximum task generations (e.g., 2)
    BugMode    \* "None" | "StrandedQueueOnBgCancel" | "ZombieModalOnCancel"
               \* | "StaleDoneHijacksNextTurn" | "FormElicitationUnreachable"
               \* | "ManualTitleClobbered" | "ModeDivergence"
               \* | "ModalPriorityInversion" | "SilentOneshotOverwrite"
               \* | "DirtyRelaunch" | "IncompleteSessionSwitchReset"

ASSUME MaxGens \in Nat /\ MaxGens >= 2
ASSUME BugMode \in {"None", "StrandedQueueOnBgCancel", "ZombieModalOnCancel",
                    "StaleDoneHijacksNextTurn", "FormElicitationUnreachable",
                    "ManualTitleClobbered", "ModeDivergence",
                    "ModalPriorityInversion", "SilentOneshotOverwrite",
                    "DirtyRelaunch", "IncompleteSessionSwitchReset"}

ModalKinds == {"Approval", "FormElicit", "Help"}

VARIABLES
    activeKind,          \* "None" | "Turn" | "Background"
    activeGen,           \* 0..MaxGens
    nextGen,             \* 1..(MaxGens + 1)
    status,              \* "Idle" | "Working" | "AwaitingModal"
    queuedCount,         \* 0..1
    openModals,          \* SUBSET ModalKinds
    approvalSenders,     \* Number of unanswered Approval oneshot::Senders (0..2)
    droppedOneshot,      \* A pending oneshot::Sender was silently overwritten/dropped
    formWantsAccept,     \* User intends to submit FormElicit JSON
    formAccepted,        \* FormElicit accepted
    staleDoneGen,        \* 0 = none, 1..MaxGens = generation of buffered UserShellDone
    hijackedTurn,        \* Stale Done from earlier generation terminated active Turn
    \* --- Session & Title state ---
    sessionId,           \* 1..2 (active session)
    queueSessionId,      \* 0 (empty) | 1..2 (session that owns queued prompt)
    snapshotSessionId,   \* 1..2 (session owning SnapshotStore checkpoints)
    titleValue,          \* "None" | "Prompt" | "Generated" | "Manual"
    titleSource,         \* "None" | "Prompt" | "Generated" | "Manual"
    userRenamed,         \* User explicitly performed manual Ctrl+R rename
    titleGenInFlight,    \* Async LLM title generation in flight
    \* --- Bidirectional ExecutionMode sync ---
    uiMode,              \* "Confirm" | "Auto" | "Yolo"
    agentMode,           \* "Confirm" | "Auto" | "Yolo"
    modeEpoch,           \* 0..2
    autoEvInFlight,      \* Buffered AutoApproveChanged(true)
    autoEvEpoch,         \* 0..2
    \* --- Upgrade relaunch state ---
    upgradePending,      \* Upgrade binary installed and waiting for relaunch
    sessionDirty,        \* Unsaved transcript changes
    mcpShutdown,         \* McpManager::shutdown completed
    relaunched           \* self_relaunch() invoked

vars == <<
    activeKind, activeGen, nextGen, status, queuedCount, openModals,
    approvalSenders, droppedOneshot, formWantsAccept, formAccepted,
    staleDoneGen, hijackedTurn, sessionId, queueSessionId, snapshotSessionId,
    titleValue, titleSource, userRenamed, titleGenInFlight, uiMode,
    agentMode, modeEpoch, autoEvInFlight, autoEvEpoch, upgradePending,
    sessionDirty, mcpShutdown, relaunched
>>

TypeOK ==
    /\ activeKind \in {"None", "Turn", "Background"}
    /\ activeGen \in 0..MaxGens
    /\ nextGen \in 1..(MaxGens + 1)
    /\ status \in {"Idle", "Working", "AwaitingModal"}
    /\ queuedCount \in 0..1
    /\ openModals \subseteq ModalKinds
    /\ approvalSenders \in 0..2
    /\ droppedOneshot \in BOOLEAN
    /\ formWantsAccept \in BOOLEAN
    /\ formAccepted \in BOOLEAN
    /\ staleDoneGen \in 0..MaxGens
    /\ hijackedTurn \in BOOLEAN
    /\ sessionId \in {1, 2}
    /\ queueSessionId \in {0, 1, 2}
    /\ snapshotSessionId \in {1, 2}
    /\ titleValue \in {"None", "Prompt", "Generated", "Manual"}
    /\ titleSource \in {"None", "Prompt", "Generated", "Manual"}
    /\ userRenamed \in BOOLEAN
    /\ titleGenInFlight \in BOOLEAN
    /\ uiMode \in {"Confirm", "Auto", "Yolo"}
    /\ agentMode \in {"Confirm", "Auto", "Yolo"}
    /\ modeEpoch \in 0..2
    /\ autoEvInFlight \in BOOLEAN
    /\ autoEvEpoch \in 0..2
    /\ upgradePending \in BOOLEAN
    /\ sessionDirty \in BOOLEAN
    /\ mcpShutdown \in BOOLEAN
    /\ relaunched \in BOOLEAN

Init ==
    /\ activeKind = "None"
    /\ activeGen = 0
    /\ nextGen = 1
    /\ status = "Idle"
    /\ queuedCount = 0
    /\ openModals = {}
    /\ approvalSenders = 0
    /\ droppedOneshot = FALSE
    /\ formWantsAccept = FALSE
    /\ formAccepted = FALSE
    /\ staleDoneGen = 0
    /\ hijackedTurn = FALSE
    /\ sessionId = 1
    /\ queueSessionId = 0
    /\ snapshotSessionId = 1
    /\ titleValue = "None"
    /\ titleSource = "None"
    /\ userRenamed = FALSE
    /\ titleGenInFlight = FALSE
    /\ uiMode = "Confirm"
    /\ agentMode = "Confirm"
    /\ modeEpoch = 0
    /\ autoEvInFlight = FALSE
    /\ autoEvEpoch = 0
    /\ upgradePending = FALSE
    /\ sessionDirty = FALSE
    /\ mcpShutdown = FALSE
    /\ relaunched = FALSE

\* Render top-most overlay (ui/mod.rs:328-378: Help painted ABOVE FormElicit ABOVE Approval)
RenderTopModal ==
    IF "Help" \in openModals THEN "Help"
    ELSE IF "FormElicit" \in openModals THEN "FormElicit"
    ELSE IF "Approval" \in openModals THEN "Approval"
    ELSE "None"

\* Key-dispatch target (reducer.rs:51-77: Approval checked BEFORE FormElicit BEFORE Help)
KeyTargetModal ==
    IF "Approval" \in openModals THEN "Approval"
    ELSE IF "FormElicit" \in openModals THEN "FormElicit"
    ELSE IF "Help" \in openModals THEN "Help"
    ELSE "None"

\* Start a user Turn or !shell Background task when Idle
StartTask(kind) ==
    /\ ~relaunched
    /\ activeKind = "None"
    /\ openModals = {}
    /\ queuedCount = 0
    /\ nextGen <= MaxGens
    /\ kind \in {"Turn", "Background"}
    /\ activeKind' = kind
    /\ activeGen' = nextGen
    /\ nextGen' = nextGen + 1
    /\ status' = "Working"
    /\ sessionDirty' = TRUE
    /\ IF kind = "Turn" /\ titleSource = "None"
       THEN /\ titleValue' = "Prompt"
            /\ titleSource' = "Prompt"
            /\ titleGenInFlight' = TRUE
       ELSE UNCHANGED <<titleValue, titleSource, titleGenInFlight>>
    /\ UNCHANGED <<queuedCount, openModals, approvalSenders, droppedOneshot,
                   formWantsAccept, formAccepted, staleDoneGen, hijackedTurn,
                   sessionId, queueSessionId, snapshotSessionId, userRenamed,
                   uiMode, agentMode, modeEpoch, autoEvInFlight, autoEvEpoch,
                   upgradePending, mcpShutdown, relaunched>>

\* User submits a prompt while a task is active -> pushed to queued_messages
QueuePromptWhileBusy ==
    /\ ~relaunched
    /\ activeKind /= "None"
    /\ openModals = {}
    /\ queuedCount = 0
    /\ nextGen <= MaxGens
    /\ queuedCount' = 1
    /\ queueSessionId' = sessionId
    /\ UNCHANGED <<activeKind, activeGen, nextGen, status, openModals,
                   approvalSenders, droppedOneshot, formWantsAccept, formAccepted,
                   staleDoneGen, hijackedTurn, sessionId, snapshotSessionId,
                   titleValue, titleSource, userRenamed, titleGenInFlight, uiMode,
                   agentMode, modeEpoch, autoEvInFlight, autoEvEpoch,
                   upgradePending, sessionDirty, mcpShutdown, relaunched>>

\* User opens or closes the '?' Help modal
ToggleHelpModal ==
    /\ ~relaunched
    /\ IF "Help" \in openModals
       THEN openModals' = openModals \ {"Help"}
       ELSE /\ openModals = {}
            /\ openModals' = {"Help"}
    /\ UNCHANGED <<activeKind, activeGen, nextGen, status, queuedCount,
                   approvalSenders, droppedOneshot, formWantsAccept, formAccepted,
                   staleDoneGen, hijackedTurn, sessionId, queueSessionId,
                   snapshotSessionId, titleValue, titleSource, userRenamed,
                   titleGenInFlight, uiMode, agentMode, modeEpoch,
                   autoEvInFlight, autoEvEpoch, upgradePending, sessionDirty,
                   mcpShutdown, relaunched>>

\* Agent sends RequestApproval or RequestElicitation(Form) during active Turn
ReceiveModalRequest(m) ==
    /\ ~relaunched
    /\ activeKind = "Turn"
    /\ m \in {"Approval", "FormElicit"}
    /\ IF m = "Approval"
       THEN IF "Approval" \in openModals
            THEN \* 2nd RequestApproval while one is already pending!
                 IF BugMode = "SilentOneshotOverwrite"
                 THEN /\ droppedOneshot' = TRUE
                      /\ UNCHANGED <<openModals, approvalSenders, status,
                                     formWantsAccept, formAccepted>>
                 ELSE IF approvalSenders < 2
                 THEN \* Target: queues 2nd oneshot::Sender without dropping 1st
                      /\ approvalSenders' = approvalSenders + 1
                      /\ UNCHANGED <<openModals, droppedOneshot, status,
                                     formWantsAccept, formAccepted>>
                 ELSE UNCHANGED <<openModals, approvalSenders, droppedOneshot,
                                  status, formWantsAccept, formAccepted>>
            ELSE IF "Help" \in openModals
            THEN IF BugMode = "ModalPriorityInversion"
                 THEN \* Bug: opens Approval underneath Help (RenderTop="Help", KeyTarget="Approval"!)
                      /\ openModals' = openModals \union {"Approval"}
                      /\ approvalSenders' = 1
                      /\ status' = "AwaitingModal"
                      /\ UNCHANGED <<droppedOneshot, formWantsAccept, formAccepted>>
                 ELSE \* Target: dismisses Help before displaying higher-priority Approval
                      /\ openModals' = {"Approval"}
                      /\ approvalSenders' = 1
                      /\ status' = "AwaitingModal"
                      /\ UNCHANGED <<droppedOneshot, formWantsAccept, formAccepted>>
            ELSE /\ openModals = {}
                 /\ openModals' = {"Approval"}
                 /\ approvalSenders' = 1
                 /\ status' = "AwaitingModal"
                 /\ UNCHANGED <<droppedOneshot, formWantsAccept, formAccepted>>
       ELSE \* FormElicit
            /\ openModals = {}
            /\ openModals' = {"FormElicit"}
            /\ status' = "AwaitingModal"
            /\ formWantsAccept' = TRUE
            /\ formAccepted' = FALSE
            /\ UNCHANGED <<approvalSenders, droppedOneshot>>
    /\ UNCHANGED <<activeKind, activeGen, nextGen, queuedCount, staleDoneGen,
                   hijackedTurn, sessionId, queueSessionId, snapshotSessionId,
                   titleValue, titleSource, userRenamed, titleGenInFlight, uiMode,
                   agentMode, modeEpoch, autoEvInFlight, autoEvEpoch,
                   upgradePending, sessionDirty, mcpShutdown, relaunched>>

\* User resolves Approval modal (drains queued approvalSenders cleanly)
ResolveApproval(approveAll) ==
    /\ "Approval" \in openModals
    /\ approveAll \in BOOLEAN
    /\ IF approvalSenders > 1
       THEN /\ approvalSenders' = approvalSenders - 1
            /\ UNCHANGED <<openModals, status>>
       ELSE /\ approvalSenders' = 0
            /\ openModals' = openModals \ {"Approval"}
            /\ status' = IF openModals \ {"Approval"} = {} THEN "Working" ELSE status
    /\ IF approveAll /\ modeEpoch < 2
       THEN /\ agentMode' = "Auto"
            /\ modeEpoch' = modeEpoch + 1
            /\ autoEvInFlight' = TRUE
            /\ autoEvEpoch' = modeEpoch + 1
       ELSE UNCHANGED <<agentMode, modeEpoch, autoEvInFlight, autoEvEpoch>>
    /\ UNCHANGED <<activeKind, activeGen, nextGen, queuedCount, droppedOneshot,
                   formWantsAccept, formAccepted, staleDoneGen, hijackedTurn,
                   sessionId, queueSessionId, snapshotSessionId, titleValue,
                   titleSource, userRenamed, titleGenInFlight, uiMode,
                   upgradePending, sessionDirty, mcpShutdown, relaunched>>

\* User fills JSON and accepts ElicitKind::Form (blocked under FormElicitationUnreachable!)
AcceptFormElicitation ==
    /\ "FormElicit" \in openModals
    /\ BugMode /= "FormElicitationUnreachable"
    /\ openModals' = openModals \ {"FormElicit"}
    /\ status' = "Working"
    /\ formAccepted' = TRUE
    /\ formWantsAccept' = FALSE
    /\ UNCHANGED <<activeKind, activeGen, nextGen, queuedCount, approvalSenders,
                   droppedOneshot, staleDoneGen, hijackedTurn, sessionId,
                   queueSessionId, snapshotSessionId, titleValue, titleSource,
                   userRenamed, titleGenInFlight, uiMode, agentMode, modeEpoch,
                   autoEvInFlight, autoEvEpoch, upgradePending, sessionDirty,
                   mcpShutdown, relaunched>>

\* User toggles /yolo via mode_tx (advances modeEpoch)
ToggleYolo ==
    /\ ~relaunched
    /\ openModals = {}
    /\ uiMode /= "Yolo"
    /\ modeEpoch < 2
    /\ uiMode' = "Yolo"
    /\ agentMode' = "Yolo"
    /\ modeEpoch' = modeEpoch + 1
    /\ UNCHANGED <<activeKind, activeGen, nextGen, status, queuedCount, openModals,
                   approvalSenders, droppedOneshot, formWantsAccept, formAccepted,
                   staleDoneGen, hijackedTurn, sessionId, queueSessionId,
                   snapshotSessionId, titleValue, titleSource, userRenamed,
                   titleGenInFlight, autoEvInFlight, autoEvEpoch, upgradePending,
                   sessionDirty, mcpShutdown, relaunched>>

\* Deliver buffered AutoApproveChanged(true) from agent event_rx
DeliverAutoApproveEvent ==
    /\ autoEvInFlight
    /\ autoEvInFlight' = FALSE
    /\ IF BugMode = "ModeDivergence"
       THEN uiMode' = "Auto"
       ELSE uiMode' = IF autoEvEpoch = modeEpoch THEN "Auto" ELSE uiMode
    /\ UNCHANGED <<activeKind, activeGen, nextGen, status, queuedCount, openModals,
                   approvalSenders, droppedOneshot, formWantsAccept, formAccepted,
                   staleDoneGen, hijackedTurn, sessionId, queueSessionId,
                   snapshotSessionId, titleValue, titleSource, userRenamed,
                   titleGenInFlight, agentMode, modeEpoch, autoEvEpoch,
                   upgradePending, sessionDirty, mcpShutdown, relaunched>>

\* User performs manual Ctrl+R rename (events/rename.rs:35)
\* Always updates titleValue = "Manual" & userRenamed = TRUE; omits titleSource under bug!
UserManualRename ==
    /\ ~relaunched
    /\ titleValue \in {"Prompt", "Generated"}
    /\ ~userRenamed
    /\ userRenamed' = TRUE
    /\ titleValue' = "Manual"
    /\ titleSource' = IF BugMode = "ManualTitleClobbered" THEN titleSource ELSE "Manual"
    /\ UNCHANGED <<activeKind, activeGen, nextGen, status, queuedCount, openModals,
                   approvalSenders, droppedOneshot, formWantsAccept, formAccepted,
                   staleDoneGen, hijackedTurn, sessionId, queueSessionId,
                   snapshotSessionId, titleGenInFlight, uiMode, agentMode,
                   modeEpoch, autoEvInFlight, autoEvEpoch, upgradePending,
                   sessionDirty, mcpShutdown, relaunched>>

\* Async LLM title generation finishes: overwrites titleValue whenever titleSource /= "Manual"
DeliverGeneratedTitle ==
    /\ titleGenInFlight
    /\ titleGenInFlight' = FALSE
    /\ IF titleSource /= "Manual"
       THEN /\ titleValue' = "Generated"
            /\ titleSource' = "Generated"
       ELSE UNCHANGED <<titleValue, titleSource>>
    /\ UNCHANGED <<activeKind, activeGen, nextGen, status, queuedCount, openModals,
                   approvalSenders, droppedOneshot, formWantsAccept, formAccepted,
                   staleDoneGen, hijackedTurn, sessionId, queueSessionId,
                   snapshotSessionId, userRenamed, uiMode, agentMode, modeEpoch,
                   autoEvInFlight, autoEvEpoch, upgradePending, sessionDirty,
                   mcpShutdown, relaunched>>

\* Cancel active Background (!shell) task via Ctrl+C (cancel.rs:59-77)
\* Target drains queuedCount if present; StrandedQueueOnBgCancel forgets to pop queue!
CancelBackgroundTask ==
    /\ activeKind = "Background"
    /\ staleDoneGen' = activeGen
    /\ IF queuedCount > 0 /\ BugMode /= "StrandedQueueOnBgCancel" /\ nextGen <= MaxGens
       THEN /\ queuedCount' = queuedCount - 1
            /\ queueSessionId' = 0
            /\ activeKind' = "Turn"
            /\ activeGen' = nextGen
            /\ nextGen' = nextGen + 1
            /\ status' = "Working"
            /\ sessionDirty' = TRUE
       ELSE /\ activeKind' = "None"
            /\ activeGen' = 0
            /\ status' = "Idle"
            /\ UNCHANGED <<queuedCount, queueSessionId, nextGen, sessionDirty>>
    /\ UNCHANGED <<openModals, approvalSenders, droppedOneshot, formWantsAccept,
                   formAccepted, hijackedTurn, sessionId, snapshotSessionId,
                   titleValue, titleSource, userRenamed, titleGenInFlight, uiMode,
                   agentMode, modeEpoch, autoEvInFlight, autoEvEpoch,
                   upgradePending, mcpShutdown, relaunched>>

\* Stale UserShellDone(staleDoneGen) from cancelled Background task arrives in event_rx
DeliverStaleBgDone ==
    /\ staleDoneGen > 0
    /\ staleDoneGen' = 0
    /\ IF activeKind /= "None" /\ (BugMode = "StaleDoneHijacksNextTurn" \/ staleDoneGen = activeGen)
       THEN /\ hijackedTurn' = (hijackedTurn \/ (staleDoneGen /= activeGen))
            /\ activeKind' = "None"
            /\ activeGen' = 0
            /\ status' = "Idle"
       ELSE UNCHANGED <<activeKind, activeGen, status, hijackedTurn>>
    /\ UNCHANGED <<nextGen, queuedCount, openModals, approvalSenders,
                   droppedOneshot, formWantsAccept, formAccepted, sessionId,
                   queueSessionId, snapshotSessionId, titleValue, titleSource,
                   userRenamed, titleGenInFlight, uiMode, agentMode, modeEpoch,
                   autoEvInFlight, autoEvEpoch, upgradePending, sessionDirty,
                   mcpShutdown, relaunched>>

\* TurnFinished arrives for current active task (ALWAYS drains queuedCount when present!)
ReceiveTurnFinished ==
    /\ activeKind /= "None"
    /\ (openModals = {} \/ (activeKind = "Turn" /\ openModals = {"Approval"}))
    /\ sessionDirty' = FALSE
    /\ IF BugMode = "ZombieModalOnCancel"
       THEN UNCHANGED <<openModals, approvalSenders, formWantsAccept>>
       ELSE /\ openModals' = {}
            /\ approvalSenders' = 0
            /\ formWantsAccept' = FALSE
    /\ IF queuedCount > 0 /\ nextGen <= MaxGens
       THEN /\ queuedCount' = queuedCount - 1
            /\ queueSessionId' = 0
            /\ activeKind' = "Turn"
            /\ activeGen' = nextGen
            /\ nextGen' = nextGen + 1
            /\ status' = "Working"
       ELSE /\ activeKind' = "None"
            /\ activeGen' = 0
            /\ status' = "Idle"
            /\ UNCHANGED <<queuedCount, queueSessionId, nextGen>>
    /\ UNCHANGED <<droppedOneshot, formAccepted, staleDoneGen, hijackedTurn,
                   sessionId, snapshotSessionId, titleValue, titleSource,
                   userRenamed, titleGenInFlight, uiMode, agentMode, modeEpoch,
                   autoEvInFlight, autoEvEpoch, upgradePending, mcpShutdown,
                   relaunched>>

\* User resumes/switches to Session 2 via /resume or /new (apply_loaded_session)
SwitchSession ==
    /\ ~relaunched
    /\ activeKind = "None"
    /\ openModals = {}
    /\ sessionId = 1
    /\ sessionId' = 2
    /\ IF BugMode = "IncompleteSessionSwitchReset"
       THEN \* Bug (ui_impl.rs:331-356): leaves queued_messages & snapshots from Session 1!
            UNCHANGED <<queuedCount, queueSessionId, snapshotSessionId,
                        titleGenInFlight, sessionDirty>>
       ELSE \* Target: flushes/resets queue, streaming, title_rx, and rebinds SnapshotStore
            /\ queuedCount' = 0
            /\ queueSessionId' = 0
            /\ snapshotSessionId' = 2
            /\ titleGenInFlight' = FALSE
            /\ sessionDirty' = FALSE
    /\ UNCHANGED <<activeKind, activeGen, nextGen, status, openModals,
                   approvalSenders, droppedOneshot, formWantsAccept, formAccepted,
                   staleDoneGen, hijackedTurn, titleValue, titleSource,
                   userRenamed, uiMode, agentMode, modeEpoch, autoEvInFlight,
                   autoEvEpoch, upgradePending, mcpShutdown, relaunched>>

\* Background /upgrade --install completes and sets app.upgrade_pending = TRUE
MarkUpgradePending ==
    /\ ~relaunched
    /\ ~upgradePending
    /\ upgradePending' = TRUE
    /\ UNCHANGED <<activeKind, activeGen, nextGen, status, queuedCount, openModals,
                   approvalSenders, droppedOneshot, formWantsAccept, formAccepted,
                   staleDoneGen, hijackedTurn, sessionId, queueSessionId,
                   snapshotSessionId, titleValue, titleSource, userRenamed,
                   titleGenInFlight, uiMode, agentMode, modeEpoch, autoEvInFlight,
                   autoEvEpoch, sessionDirty, mcpShutdown, relaunched>>

\* TUI breaks loop to self_relaunch() once upgradePending /\ activeKind = "None"
UpgradeRelaunch ==
    /\ ~relaunched
    /\ upgradePending
    /\ activeKind = "None"
    /\ IF BugMode = "DirtyRelaunch"
       THEN \* Bug (tui/mod.rs:224-231, 552): exec()s without dirty persist, queue drain, or MCP shutdown!
            /\ relaunched' = TRUE
            /\ UNCHANGED <<sessionDirty, mcpShutdown>>
       ELSE \* Target: waits for modals/queue/in-flight events, persists dirty session, shuts down MCP
            /\ openModals = {}
            /\ queuedCount = 0
            /\ staleDoneGen = 0
            /\ ~titleGenInFlight
            /\ ~autoEvInFlight
            /\ sessionDirty' = FALSE
            /\ mcpShutdown' = TRUE
            /\ relaunched' = TRUE
    /\ UNCHANGED <<activeKind, activeGen, nextGen, status, queuedCount, openModals,
                   approvalSenders, droppedOneshot, formWantsAccept, formAccepted,
                   staleDoneGen, hijackedTurn, sessionId, queueSessionId,
                   snapshotSessionId, titleValue, titleSource, userRenamed,
                   titleGenInFlight, uiMode, agentMode, modeEpoch, autoEvInFlight,
                   autoEvEpoch, upgradePending>>

Quiescent ==
    /\ (relaunched
        \/ (BugMode = "StrandedQueueOnBgCancel" /\ activeKind = "None" /\ queuedCount > 0)
        \/ (BugMode = "FormElicitationUnreachable" /\ "FormElicit" \in openModals))
    /\ UNCHANGED vars

Next ==
    \/ \E k \in {"Turn", "Background"} : StartTask(k)
    \/ QueuePromptWhileBusy
    \/ ToggleHelpModal
    \/ \E m \in {"Approval", "FormElicit"} : ReceiveModalRequest(m)
    \/ \E all \in BOOLEAN : ResolveApproval(all)
    \/ AcceptFormElicitation
    \/ ToggleYolo
    \/ DeliverAutoApproveEvent
    \/ UserManualRename
    \/ DeliverGeneratedTitle
    \/ CancelBackgroundTask
    \/ DeliverStaleBgDone
    \/ ReceiveTurnFinished
    \/ SwitchSession
    \/ MarkUpgradePending
    \/ UpgradeRelaunch
    \/ Quiescent

Fairness ==
    /\ WF_vars(ResolveApproval(TRUE) \/ ResolveApproval(FALSE))
    /\ WF_vars(AcceptFormElicitation)
    /\ WF_vars(DeliverAutoApproveEvent)
    /\ WF_vars(DeliverGeneratedTitle)
    /\ WF_vars(DeliverStaleBgDone)
    /\ WF_vars(ReceiveTurnFinished)

Spec == Init /\ [][Next]_vars /\ Fairness

-----------------------------------------------------------------------------
\* Safety Invariants (pure semantic state predicates; zero BugMode shortcuts!)

\* Idle active_task implies Idle status and no zombie blocking modal
NoZombieModalWhenIdle ==
    activeKind = "None" => (status = "Idle" /\ ("Approval" \notin openModals) /\ ("FormElicit" \notin openModals))

\* At most one blocking modal is open, and render z-order agrees with key-dispatch target
ModalPriorityCoherent ==
    /\ Cardinality(openModals) <= 1
    /\ RenderTopModal = KeyTargetModal

\* Pending approval oneshot::Senders are never silently dropped/overwritten
NoSilentOneshotDrop ==
    ~droppedOneshot

\* A cancelled task's delayed completion event never terminates a newer Turn
NoStaleDoneHijack ==
    ~hijackedTurn

\* Pure state invariant: once user manually renames, title stays Manual
ManualTitleProtected ==
    userRenamed => titleValue = "Manual"

\* UI and Agent ExecutionMode agree once in-flight mode events settle
ModeCoherentWhenSettled ==
    ~autoEvInFlight => (uiMode = agentMode)

\* Switching sessions leaves no prior-session queued prompts or SnapshotStore bindings behind
NoCrossSessionLeak ==
    /\ (queuedCount > 0 => queueSessionId = sessionId)
    /\ snapshotSessionId = sessionId

\* self_relaunch executes only after dirty persistence, queue drain, and MCP shutdown
CleanRelaunch ==
    relaunched => (~sessionDirty /\ mcpShutdown /\ queuedCount = 0)

\* Liveness Properties

\* A queued prompt never stays stranded when Idle (if capacity remains for another turn)
QueueNeverStranded ==
    []((queuedCount > 0 /\ activeKind = "None" /\ nextGen <= MaxGens) => <>(activeKind /= "None"))

\* ElicitKind::Form is always reachable to Accept (not trapped by blocked input/paste)
FormElicitationAcceptable ==
    [](("FormElicit" \in openModals /\ formWantsAccept) => <>(formAccepted))

=============================================================================
