--------------------------- MODULE SnapshotStore ---------------------------
(*
 * TLA+ specification of the shadow-git SnapshotStore checkpoint/finish/undo
 * protocol, fire-and-forget spawn_blocking concurrency vs. serialized index
 * persistence, git failure handling, multi-turn conflict detection (including
 * agent file deletion and user recreation/deletion), and all-or-nothing
 * rollback semantics.
 *
 * Source files modeled:
 *   - crates/harness-agent/src/snapshots.rs (SnapshotStore, checkpoint_turn,
 *       finish_turn, undo_last_turns, RestoreError::Conflict at L159-L480)
 *   - crates/harness-tui/src/tui/events/mod.rs (fire-and-forget checkpoint_turn)
 *   - crates/harness-tui/src/tui/events/agent.rs (fire-and-forget finish_turn)
 *   - crates/harness-tui/src/tui/commands/{agent_cmds,session_cmds}.rs (/undo,
 *       /compact, /upgrade check emitting TurnFinished without checkpoint_turn)
 *   - crates/harness-agent/src/agent/actor.rs (Compact emitting TurnFinished)
 *
 * BugMode values:
 *   - "None": target sound specification (all invariants & liveness hold).
 *   - "PartialRestoreOnConflict": models snapshots.rs:424-462 mutating earlier
 *       owned files before detecting conflict on later files.
 *   - "MultiTurnWrongTurnEnd": models snapshots.rs:429-434 checking
 *       turn_ends[keep] instead of turn_ends[last] during multi-turn undo.
 *   - "MissUserDeletionOrRecreate": models snapshots.rs:435-438 only comparing
 *       (Some, Some), missing both (Some, None) user deletion and (None, Some)
 *       user recreation after agent deletion.
 *   - "CompactDesync": models actor.rs:226 / agent_cmds.rs:437 emitting
 *       TurnFinished without checkpoint_turn, pushing unmatched turn_ends.
 *   - "CheckpointAfterEdit": models events/mod.rs:112 spawning checkpoint_turn
 *       fire-and-forget so agent edits workdir before pre-turn snapshot runs.
 *   - "ConcurrentRmwLostUpdate": models unlocked load_index->save_index RMW
 *       between async finish_turn and synchronous /undo on checkpoints.json.
 *   - "FailedCheckpointDesync": models checkpoint_turn returning None (git lock
 *       failure) while finish_turn still pushes turn_ends.
 *)

EXTENDS Integers, Sequences, FiniteSets

CONSTANTS
    MaxTurns,   \* Maximum turns modeled (e.g., 2)
    BugMode     \* "None" | "PartialRestoreOnConflict" | "MultiTurnWrongTurnEnd"
                \* | "MissUserDeletionOrRecreate" | "CompactDesync"
                \* | "CheckpointAfterEdit" | "ConcurrentRmwLostUpdate"
                \* | "FailedCheckpointDesync"

ASSUME MaxTurns \in Nat /\ MaxTurns >= 2
ASSUME BugMode \in {"None", "PartialRestoreOnConflict",
                    "MultiTurnWrongTurnEnd", "MissUserDeletionOrRecreate",
                    "CompactDesync", "CheckpointAfterEdit",
                    "ConcurrentRmwLostUpdate", "FailedCheckpointDesync"}

Files == {"a", "b"}
Versions == 0..3

VARIABLES
    workdir,          \* [Files -> Versions] (0 = absent/deleted)
    preTurnGround,    \* Ground-truth workdir immediately before current turn started
    checkpoints,      \* Seq([Files -> Versions]) persisted in checkpoints.json
    turnEnds,         \* Seq([Files -> Versions]) persisted in checkpoints.json
    phase,            \* "Idle" | "SpawningCkpt" | "InTurn" | "FinishingCkpt" | "Done"
    turnsStarted,     \* 0..MaxTurns
    ckptSucceeded,    \* Did checkpoint_turn succeed for current turn?
    finishLoadedEnds, \* Snapshot of turnEnds loaded by async finish_turn before RMW commit
    finishSnapWorkdir,\* Workdir captured by finish_turn git commit
    indexLockHeld,    \* Target mutex serializing checkpoints.json RMW
    lastUndoStatus,   \* "None" | "Ok" | "Conflict"
    preUndoWorkdir,   \* Workdir before last undo (checks all-or-nothing)
    userEditClobbered,\* Undo silently overwrote a diverged post-turn user edit/delete/recreate
    staleCkptCaptured \* Checkpoint captured post-edit workdir instead of preTurnGround

vars == <<
    workdir, preTurnGround, checkpoints, turnEnds, phase, turnsStarted,
    ckptSucceeded, finishLoadedEnds, finishSnapWorkdir, indexLockHeld,
    lastUndoStatus, preUndoWorkdir, userEditClobbered, staleCkptCaptured
>>

TypeOK ==
    /\ workdir \in [Files -> Versions]
    /\ preTurnGround \in [Files -> Versions]
    /\ Len(checkpoints) <= MaxTurns
    /\ \A i \in 1..Len(checkpoints) : checkpoints[i] \in [Files -> Versions]
    /\ Len(turnEnds) <= MaxTurns + 1
    /\ \A i \in 1..Len(turnEnds) : turnEnds[i] \in [Files -> Versions]
    /\ phase \in {"Idle", "SpawningCkpt", "InTurn", "FinishingCkpt", "Done"}
    /\ turnsStarted \in 0..MaxTurns
    /\ ckptSucceeded \in BOOLEAN
    /\ Len(finishLoadedEnds) <= MaxTurns + 1
    /\ finishSnapWorkdir \in [Files -> Versions]
    /\ indexLockHeld \in BOOLEAN
    /\ lastUndoStatus \in {"None", "Ok", "Conflict"}
    /\ preUndoWorkdir \in [Files -> Versions]
    /\ userEditClobbered \in BOOLEAN
    /\ staleCkptCaptured \in BOOLEAN

Init ==
    /\ workdir = [f \in Files |-> IF f = "a" THEN 1 ELSE 0]
    /\ preTurnGround = [f \in Files |-> IF f = "a" THEN 1 ELSE 0]
    /\ checkpoints = <<>>
    /\ turnEnds = <<>>
    /\ phase = "Idle"
    /\ turnsStarted = 0
    /\ ckptSucceeded = FALSE
    /\ finishLoadedEnds = <<>>
    /\ finishSnapWorkdir = [f \in Files |-> 0]
    /\ indexLockHeld = FALSE
    /\ lastUndoStatus = "None"
    /\ preUndoWorkdir = [f \in Files |-> IF f = "a" THEN 1 ELSE 0]
    /\ userEditClobbered = FALSE
    /\ staleCkptCaptured = FALSE

\* User submits prompt: records ground-truth pre-turn workdir and spawns checkpoint_turn
StartTurn ==
    /\ phase = "Idle"
    /\ turnsStarted < MaxTurns
    /\ preTurnGround' = workdir
    /\ turnsStarted' = turnsStarted + 1
    /\ ckptSucceeded' = FALSE
    /\ lastUndoStatus' = "None"
    /\ phase' = "SpawningCkpt"
    /\ UNCHANGED <<workdir, checkpoints, turnEnds, finishLoadedEnds,
                   finishSnapWorkdir, indexLockHeld, preUndoWorkdir,
                   userEditClobbered, staleCkptCaptured>>

\* checkpoint_turn commits workdir (or fails on git lock contention)
CompleteCheckpoint(ok) ==
    /\ phase = "SpawningCkpt"
    /\ ok \in BOOLEAN
    /\ IF ok
       THEN /\ checkpoints' = Append(checkpoints, workdir)
            /\ ckptSucceeded' = TRUE
            /\ staleCkptCaptured' = (staleCkptCaptured \/ (workdir /= preTurnGround))
       ELSE /\ UNCHANGED <<checkpoints, staleCkptCaptured>>
            /\ ckptSucceeded' = FALSE
    /\ phase' = "InTurn"
    /\ UNCHANGED <<workdir, preTurnGround, turnEnds, turnsStarted,
                   finishLoadedEnds, finishSnapWorkdir, indexLockHeld,
                   lastUndoStatus, preUndoWorkdir, userEditClobbered>>

\* Agent edits or deletes file f during turn (also races SpawningCkpt under CheckpointAfterEdit!)
AgentMutateFile(f, deleteFile) ==
    /\ (phase = "InTurn" \/ (BugMode = "CheckpointAfterEdit" /\ phase = "SpawningCkpt"))
    /\ f \in Files
    /\ deleteFile \in BOOLEAN
    /\ IF deleteFile
       THEN /\ workdir[f] /= 0
            /\ workdir' = [workdir EXCEPT ![f] = 0]
       ELSE /\ workdir[f] < 2
            /\ workdir' = [workdir EXCEPT ![f] = @ + 1]
    /\ UNCHANGED <<preTurnGround, checkpoints, turnEnds, phase, turnsStarted,
                   ckptSucceeded, finishLoadedEnds, finishSnapWorkdir,
                   indexLockHeld, lastUndoStatus, preUndoWorkdir,
                   userEditClobbered, staleCkptCaptured>>

\* Turn ends -> finish_turn stage 1: commit workdir & load checkpoints.json
BeginFinishTurn ==
    /\ phase = "InTurn"
    /\ IF ~ckptSucceeded /\ BugMode /= "FailedCheckpointDesync"
       THEN \* Target: skip finish_turn when checkpoint_turn failed so index stays aligned
            /\ phase' = "Idle"
            /\ UNCHANGED <<finishLoadedEnds, finishSnapWorkdir, indexLockHeld>>
       ELSE /\ finishSnapWorkdir' = workdir
            /\ finishLoadedEnds' = turnEnds
            /\ indexLockHeld' = (BugMode /= "ConcurrentRmwLostUpdate")
            /\ phase' = "FinishingCkpt"
    /\ UNCHANGED <<workdir, preTurnGround, checkpoints, turnEnds, turnsStarted,
                   ckptSucceeded, lastUndoStatus, preUndoWorkdir,
                   userEditClobbered, staleCkptCaptured>>

\* finish_turn stage 2: write updated turnEnds to checkpoints.json
CommitFinishTurn ==
    /\ phase = "FinishingCkpt"
    /\ turnEnds' = Append(finishLoadedEnds, finishSnapWorkdir)
    /\ indexLockHeld' = FALSE
    /\ phase' = "Idle"
    /\ UNCHANGED <<workdir, preTurnGround, checkpoints, turnsStarted,
                   ckptSucceeded, finishLoadedEnds, finishSnapWorkdir,
                   lastUndoStatus, preUndoWorkdir, userEditClobbered,
                   staleCkptCaptured>>

\* /compact or /upgrade check emits TurnFinished without checkpoint_turn
NonTurnFinished ==
    /\ phase = "Idle"
    /\ turnsStarted > 0
    /\ Len(turnEnds) <= MaxTurns
    /\ IF BugMode = "CompactDesync"
       THEN turnEnds' = Append(turnEnds, workdir)
       ELSE UNCHANGED turnEnds
    /\ UNCHANGED <<workdir, preTurnGround, checkpoints, phase, turnsStarted,
                   ckptSucceeded, finishLoadedEnds, finishSnapWorkdir,
                   indexLockHeld, lastUndoStatus, preUndoWorkdir,
                   userEditClobbered, staleCkptCaptured>>

\* User edits, recreates, or deletes file f between turns
UserModifyOrDelete(f, deleteFile) ==
    /\ phase = "Idle"
    /\ Len(turnEnds) > 0
    /\ f \in Files
    /\ deleteFile \in BOOLEAN
    /\ IF deleteFile
       THEN /\ workdir[f] /= 0
            /\ workdir' = [workdir EXCEPT ![f] = 0]
       ELSE /\ workdir[f] < 3
            /\ workdir' = [workdir EXCEPT ![f] = @ + 1]
    /\ lastUndoStatus' = "None"
    /\ UNCHANGED <<preTurnGround, checkpoints, turnEnds, phase, turnsStarted,
                   ckptSucceeded, finishLoadedEnds, finishSnapWorkdir,
                   indexLockHeld, preUndoWorkdir, userEditClobbered,
                   staleCkptCaptured>>

FileOwnedInRange(f, keepIdx) ==
    \E i \in keepIdx..Len(checkpoints) :
        /\ i <= Len(turnEnds)
        /\ checkpoints[i][f] /= turnEnds[i][f]

FileHasConflict(f, refEnd) ==
    IF BugMode = "MissUserDeletionOrRecreate"
    THEN (refEnd[f] /= 0 /\ workdir[f] /= 0 /\ workdir[f] /= refEnd[f])
    ELSE (workdir[f] /= refEnd[f])

\* User invokes /undo n (can interleave with FinishingCkpt if indexLockHeld is FALSE!)
UndoLastTurns(n) ==
    /\ (phase = "Idle" \/ (phase = "FinishingCkpt" /\ ~indexLockHeld))
    /\ Len(checkpoints) >= 1
    /\ Len(turnEnds) >= 1
    /\ n \in 1..Len(checkpoints)
    /\ LET keepIdx == Len(checkpoints) - n + 1
           owned == {f \in Files : FileOwnedInRange(f, keepIdx)}
           refEnd == IF BugMode = "MultiTurnWrongTurnEnd"
                     THEN turnEnds[IF keepIdx <= Len(turnEnds) THEN keepIdx ELSE Len(turnEnds)]
                     ELSE turnEnds[Len(turnEnds)]
           targetSnap == checkpoints[keepIdx]
           conflicts == {f \in owned : FileHasConflict(f, refEnd)}
       IN /\ preUndoWorkdir' = workdir
          /\ IF conflicts /= {}
             THEN /\ lastUndoStatus' = "Conflict"
                  /\ workdir' = IF BugMode = "PartialRestoreOnConflict" /\ "a" \in owned /\ "a" \notin conflicts
                                THEN [workdir EXCEPT !["a"] = targetSnap["a"]]
                                ELSE workdir
                  /\ UNCHANGED <<checkpoints, turnEnds, userEditClobbered>>
             ELSE /\ lastUndoStatus' = "Ok"
                  /\ workdir' = [f \in Files |-> IF f \in owned THEN targetSnap[f] ELSE workdir[f]]
                  /\ checkpoints' = SubSeq(checkpoints, 1, keepIdx - 1)
                  /\ turnEnds' = SubSeq(turnEnds, 1,
                                    IF keepIdx - 1 <= Len(turnEnds) THEN keepIdx - 1 ELSE Len(turnEnds))
                  /\ userEditClobbered' = (userEditClobbered \/
                        \E f \in owned :
                            /\ Len(turnEnds) >= Len(checkpoints)
                            /\ workdir[f] /= turnEnds[Len(turnEnds)][f])
          /\ phase' = IF phase = "FinishingCkpt" THEN "FinishingCkpt" ELSE "Done"
          /\ UNCHANGED <<preTurnGround, turnsStarted, ckptSucceeded,
                         finishLoadedEnds, finishSnapWorkdir, indexLockHeld,
                         staleCkptCaptured>>

EnterDone ==
    /\ phase = "Idle"
    /\ turnsStarted = MaxTurns
    /\ phase' = "Done"
    /\ UNCHANGED <<workdir, preTurnGround, checkpoints, turnEnds, turnsStarted,
                   ckptSucceeded, finishLoadedEnds, finishSnapWorkdir,
                   indexLockHeld, lastUndoStatus, preUndoWorkdir,
                   userEditClobbered, staleCkptCaptured>>

Terminated ==
    /\ phase = "Done"
    /\ UNCHANGED vars

Next ==
    \/ StartTurn
    \/ \E ok \in BOOLEAN : CompleteCheckpoint(ok)
    \/ \E f \in Files, del \in BOOLEAN : AgentMutateFile(f, del)
    \/ BeginFinishTurn
    \/ CommitFinishTurn
    \/ NonTurnFinished
    \/ \E f \in Files, del \in BOOLEAN : UserModifyOrDelete(f, del)
    \/ \E n \in 1..MaxTurns : UndoLastTurns(n)
    \/ EnterDone
    \/ Terminated

Fairness ==
    /\ WF_vars(CompleteCheckpoint(TRUE) \/ CompleteCheckpoint(FALSE))
    /\ WF_vars(BeginFinishTurn)
    /\ WF_vars(CommitFinishTurn)

Spec == Init /\ [][Next]_vars /\ Fairness

-----------------------------------------------------------------------------
\* Safety Invariants

\* Checkpoint and turn_end arrays stay strictly 1-to-1 aligned whenever idle
IndexAlignedWhenIdle ==
    phase \in {"Idle", "Done"} => Len(checkpoints) = Len(turnEnds)

\* Returning RestoreError::Conflict guarantees zero workdir files were mutated
ConflictIsAllOrNothing ==
    lastUndoStatus = "Conflict" => workdir = preUndoWorkdir

\* Undo must never silently clobber a user's post-turn modification, deletion, or recreation
UserEditsNeverClobbered ==
    ~userEditClobbered

\* Pre-turn checkpoint always captures pre-turn ground truth before agent mutations begin
CheckpointPrecedesEdits ==
    ~staleCkptCaptured

\* Liveness Properties

\* Any started turn eventually completes its snapshot lifecycle and returns to Idle
TurnEventuallyFinishes ==
    [](phase \in {"SpawningCkpt", "InTurn", "FinishingCkpt"} => <>(phase = "Idle"))

=============================================================================
