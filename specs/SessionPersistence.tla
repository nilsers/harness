------------------------- MODULE SessionPersistence -------------------------
(*
 * TLA+ specification of Harness session persistence, concurrent writers
 * (turn persist_session, async maybe_generate_session_title RMW, manual
 * Ctrl+R rename, delete), TitleSource precedence, unique atomic temp-file
 * staging, legacy .json -> .jsonl migration/deletion, and
 * OpenAiProjectionCache in-place mutation invalidation.
 *
 * Source files modeled:
 *   - crates/harness-agent/src/session.rs (SessionStore::save, load, list,
 *       rename, delete, TitleSource precedence at L67-L423)
 *   - crates/harness-tui/src/tui/events/mod.rs (maybe_generate_session_title
 *       unlocked load->save at L663-L693)
 *   - crates/harness-tui/src/state/ui_impl.rs (persist_session at L446-L472)
 *   - crates/harness-tui/src/tui/events/rename.rs (handle_rename_keys at L31-L41)
 *   - crates/harness-agent/src/domain_log.rs (SessionLog::push_tool_result,
 *       OpenAiProjectionCache at L124-L142, L396-L416)
 *
 * BugMode values:
 *   - "None": target sound specification (all invariants & liveness hold).
 *   - "TitleGenClobbersTurn2": models events/mod.rs:663-693 unlocked RMW
 *       loading Turn 1, then saving over Turn 2's newer persisted log.
 *   - "FixedTmpCollision": models session.rs:270 using fixed "{id}.jsonl.tmp"
 *       shared across concurrent save() writers.
 *   - "LegacyJsonZombie": models session.rs:273-311, 412-423 writing .jsonl
 *       without deleting legacy .json, leaving a zombie .json after delete().
 *   - "ManualRenameMissingSource": models events/rename.rs:35 updating title
 *       text without setting TitleSource::Manual, letting async title overwrite it.
 *   - "CacheStaleOnInPlaceUpdate": models domain_log.rs:407-415 invalidating
 *       OpenAiProjectionCache only when entries.len() < synced_len, missing
 *       in-place push_tool_result mutations.
 *)

EXTENDS Integers, FiniteSets

CONSTANTS
    MaxTurns,   \* Number of persisted turns modeled (e.g., 2)
    BugMode     \* "None" | "TitleGenClobbersTurn2" | "FixedTmpCollision"
                \* | "LegacyJsonZombie" | "ManualRenameMissingSource"
                \* | "CacheStaleOnInPlaceUpdate"

ASSUME MaxTurns \in Nat /\ MaxTurns >= 2
ASSUME BugMode \in {"None", "TitleGenClobbersTurn2", "FixedTmpCollision",
                    "LegacyJsonZombie", "ManualRenameMissingSource",
                    "CacheStaleOnInPlaceUpdate"}

TitleValues == {"Default", "Prompt", "Generated", "Manual"}
TitleSources == {"None", "Prompt", "Generated", "Manual"}

VARIABLES
    \* --- Session log & disk state ---
    memTurnVer,       \* 0..MaxTurns (latest turn completed in UI memory)
    diskJsonlVer,     \* 0..MaxTurns (turn version stored in {id}.jsonl; 0 = absent)
    maxPersistedVer,  \* 0..MaxTurns (highest turn version ever persisted to disk)
    legacyJsonExists, \* Legacy {id}.json file present on disk
    sessionDeleted,   \* User deleted session via SessionStore::delete
    \* --- Title & TitleSource state ---
    uiTitle,          \* TitleValues currently shown in UI
    uiTitleSource,    \* TitleSources tag in UI
    diskTitle,        \* TitleValues persisted on disk
    diskTitleSource,  \* TitleSources persisted on disk
    userRenamed,      \* User explicitly performed manual rename
    \* --- Concurrent title-gen task & temp-file writers ---
    titleTaskPhase,   \* "Idle" | "Loaded" | "WritingTmp" | "Done"
    titleLoadedVer,   \* Turn version snapshot loaded by async title task
    persistPhase,     \* "Idle" | "WritingTmp"
    tmpWriters,       \* Number of writers concurrently owning the same .tmp path (0..2)
    \* --- OpenAiProjectionCache state ---
    logLen,           \* Number of entries in SessionLog (1..2)
    logContentVer,    \* Content revision (increments on push_tool_result in-place!)
    cacheSyncedLen,   \* OpenAiProjectionCache.synced_len
    cacheContentVer   \* Content revision reflected in cached projection

vars == <<
    memTurnVer, diskJsonlVer, maxPersistedVer, legacyJsonExists, sessionDeleted,
    uiTitle, uiTitleSource, diskTitle, diskTitleSource, userRenamed,
    titleTaskPhase, titleLoadedVer, persistPhase, tmpWriters,
    logLen, logContentVer, cacheSyncedLen, cacheContentVer
>>

TypeOK ==
    /\ memTurnVer \in 0..MaxTurns
    /\ diskJsonlVer \in 0..MaxTurns
    /\ maxPersistedVer \in 0..MaxTurns
    /\ legacyJsonExists \in BOOLEAN
    /\ sessionDeleted \in BOOLEAN
    /\ uiTitle \in TitleValues
    /\ uiTitleSource \in TitleSources
    /\ diskTitle \in TitleValues
    /\ diskTitleSource \in TitleSources
    /\ userRenamed \in BOOLEAN
    /\ titleTaskPhase \in {"Idle", "Loaded", "WritingTmp", "Done"}
    /\ titleLoadedVer \in 0..MaxTurns
    /\ persistPhase \in {"Idle", "WritingTmp"}
    /\ tmpWriters \in 0..2
    /\ logLen \in 1..2
    /\ logContentVer \in 1..3
    /\ cacheSyncedLen \in 0..2
    /\ cacheContentVer \in 0..3

Init ==
    /\ memTurnVer = 1
    /\ diskJsonlVer = 0
    /\ maxPersistedVer = 0
    /\ legacyJsonExists = TRUE  \* Upgraded legacy session starting with {id}.json
    /\ sessionDeleted = FALSE
    /\ uiTitle = "Prompt"
    /\ uiTitleSource = "Prompt"
    /\ diskTitle = "Prompt"
    /\ diskTitleSource = "Prompt"
    /\ userRenamed = FALSE
    /\ titleTaskPhase = "Idle"
    /\ titleLoadedVer = 0
    /\ persistPhase = "Idle"
    /\ tmpWriters = 0
    /\ logLen = 1
    /\ logContentVer = 1
    /\ cacheSyncedLen = 1
    /\ cacheContentVer = 1

\* Turn 2 completes in memory
CompleteNextTurn ==
    /\ ~sessionDeleted
    /\ memTurnVer < MaxTurns
    /\ diskJsonlVer >= 1
    /\ memTurnVer' = memTurnVer + 1
    /\ logLen' = 2
    /\ logContentVer' = IF logContentVer < 3 THEN logContentVer + 1 ELSE 3
    /\ UNCHANGED <<diskJsonlVer, maxPersistedVer, legacyJsonExists, sessionDeleted,
                   uiTitle, uiTitleSource, diskTitle, diskTitleSource, userRenamed,
                   titleTaskPhase, titleLoadedVer, persistPhase, tmpWriters,
                   cacheSyncedLen, cacheContentVer>>

\* TUI persist_session stage 1: begin atomic temp write
PersistStart ==
    /\ ~sessionDeleted
    /\ persistPhase = "Idle"
    /\ diskJsonlVer < memTurnVer
    /\ persistPhase' = "WritingTmp"
    /\ tmpWriters' = IF BugMode = "FixedTmpCollision"
                     THEN tmpWriters + 1
                     ELSE 1  \* Unique {id}.jsonl.tmp.{pid}.{seq}: no collision
    /\ UNCHANGED <<memTurnVer, diskJsonlVer, maxPersistedVer, legacyJsonExists,
                   sessionDeleted, uiTitle, uiTitleSource, diskTitle,
                   diskTitleSource, userRenamed, titleTaskPhase, titleLoadedVer,
                   logLen, logContentVer, cacheSyncedLen, cacheContentVer>>

\* TUI persist_session stage 2: rename temp -> {id}.jsonl and clean up legacy .json
PersistCommit ==
    /\ persistPhase = "WritingTmp"
    /\ persistPhase' = "Idle"
    /\ tmpWriters' = IF tmpWriters > 0 THEN tmpWriters - 1 ELSE 0
    /\ IF ~sessionDeleted
       THEN /\ diskJsonlVer' = memTurnVer
            /\ maxPersistedVer' = IF memTurnVer > maxPersistedVer THEN memTurnVer ELSE maxPersistedVer
            /\ diskTitle' = uiTitle
            /\ diskTitleSource' = uiTitleSource
            \* Target removes legacy {id}.json upon saving {id}.jsonl
            /\ legacyJsonExists' = IF BugMode = "LegacyJsonZombie"
                                   THEN legacyJsonExists
                                   ELSE FALSE
       ELSE UNCHANGED <<diskJsonlVer, maxPersistedVer, diskTitle, diskTitleSource,
                        legacyJsonExists>>
    /\ UNCHANGED <<memTurnVer, sessionDeleted, uiTitle, uiTitleSource,
                   userRenamed, titleTaskPhase, titleLoadedVer, logLen,
                   logContentVer, cacheSyncedLen, cacheContentVer>>

\* Async title-generation task loads session from disk (RMW step 1)
TitleGenLoad ==
    /\ ~sessionDeleted
    /\ titleTaskPhase = "Idle"
    /\ diskJsonlVer >= 1
    /\ titleTaskPhase' = "Loaded"
    /\ titleLoadedVer' = diskJsonlVer
    /\ UNCHANGED <<memTurnVer, diskJsonlVer, maxPersistedVer, legacyJsonExists,
                   sessionDeleted, uiTitle, uiTitleSource, diskTitle,
                   diskTitleSource, userRenamed, persistPhase, tmpWriters,
                   logLen, logContentVer, cacheSyncedLen, cacheContentVer>>

\* Async title-generation task begins writing updated session (RMW step 2)
TitleGenStartWrite ==
    /\ ~sessionDeleted
    /\ titleTaskPhase = "Loaded"
    /\ titleTaskPhase' = "WritingTmp"
    /\ tmpWriters' = IF BugMode = "FixedTmpCollision"
                     THEN tmpWriters + 1
                     ELSE 1  \* Unique temp file path
    /\ UNCHANGED <<memTurnVer, diskJsonlVer, maxPersistedVer, legacyJsonExists,
                   sessionDeleted, uiTitle, uiTitleSource, diskTitle,
                   diskTitleSource, userRenamed, titleLoadedVer, persistPhase,
                   logLen, logContentVer, cacheSyncedLen, cacheContentVer>>

\* Async title-generation task commits title (RMW step 3)
TitleGenCommit ==
    /\ titleTaskPhase = "WritingTmp"
    /\ titleTaskPhase' = "Done"
    /\ tmpWriters' = IF tmpWriters > 0 THEN tmpWriters - 1 ELSE 0
    /\ IF ~sessionDeleted
       THEN /\ IF BugMode = "TitleGenClobbersTurn2"
               THEN \* Bug (events/mod.rs:663-693): overwrites disk log with stale titleLoadedVer!
                    diskJsonlVer' = titleLoadedVer
               ELSE \* Target: re-loads under lock or updates only title metadata via UI actor
                    UNCHANGED diskJsonlVer
            /\ IF uiTitleSource /= "Manual"
               THEN /\ uiTitle' = "Generated"
                    /\ uiTitleSource' = "Generated"
                    /\ diskTitle' = "Generated"
                    /\ diskTitleSource' = "Generated"
               ELSE UNCHANGED <<uiTitle, uiTitleSource, diskTitle, diskTitleSource>>
       ELSE UNCHANGED <<diskJsonlVer, uiTitle, uiTitleSource, diskTitle, diskTitleSource>>
    /\ UNCHANGED <<memTurnVer, maxPersistedVer, legacyJsonExists, sessionDeleted,
                   userRenamed, titleLoadedVer, persistPhase, logLen,
                   logContentVer, cacheSyncedLen, cacheContentVer>>

\* User performs manual Ctrl+R rename (events/rename.rs:35)
UserManualRename ==
    /\ ~sessionDeleted
    /\ ~userRenamed
    /\ userRenamed' = TRUE
    /\ uiTitle' = "Manual"
    /\ diskTitle' = "Manual"
    /\ IF BugMode = "ManualRenameMissingSource"
       THEN \* Bug (rename.rs:35): forgets to set TitleSource::Manual!
            UNCHANGED <<uiTitleSource, diskTitleSource>>
       ELSE /\ uiTitleSource' = "Manual"
            /\ diskTitleSource' = "Manual"
    /\ UNCHANGED <<memTurnVer, diskJsonlVer, maxPersistedVer, legacyJsonExists,
                   sessionDeleted, titleTaskPhase, titleLoadedVer, persistPhase,
                   tmpWriters, logLen, logContentVer, cacheSyncedLen,
                   cacheContentVer>>

\* User deletes session via SessionStore::delete
DeleteSession ==
    /\ ~sessionDeleted
    /\ diskJsonlVer >= 1
    /\ persistPhase = "Idle"
    /\ titleTaskPhase \in {"Idle", "Done"}
    /\ sessionDeleted' = TRUE
    /\ diskJsonlVer' = 0
    /\ legacyJsonExists' = IF BugMode = "LegacyJsonZombie"
                           THEN legacyJsonExists  \* Bug: delete() only removes .jsonl!
                           ELSE FALSE
    /\ UNCHANGED <<memTurnVer, maxPersistedVer, uiTitle, uiTitleSource,
                   diskTitle, diskTitleSource, userRenamed, titleTaskPhase,
                   titleLoadedVer, persistPhase, tmpWriters, logLen,
                   logContentVer, cacheSyncedLen, cacheContentVer>>

\* In-place SessionLog::push_tool_result mutates an existing Assistant entry without changing logLen
InPlaceToolResultUpdate ==
    /\ logContentVer < 3
    /\ logContentVer' = logContentVer + 1
    /\ UNCHANGED <<memTurnVer, diskJsonlVer, maxPersistedVer, legacyJsonExists,
                   sessionDeleted, uiTitle, uiTitleSource, diskTitle,
                   diskTitleSource, userRenamed, titleTaskPhase, titleLoadedVer,
                   persistPhase, tmpWriters, logLen, cacheSyncedLen,
                   cacheContentVer>>

\* OpenAiProjectionCache::sync projects SessionLog to wire messages
SyncProjectionCache ==
    /\ cacheContentVer /= logContentVer
    /\ IF BugMode = "CacheStaleOnInPlaceUpdate"
       THEN \* Bug (domain_log.rs:407-415): only invalidates if logLen < cacheSyncedLen!
            IF logLen /= cacheSyncedLen
            THEN /\ cacheSyncedLen' = logLen
                 /\ cacheContentVer' = logContentVer
            ELSE UNCHANGED <<cacheSyncedLen, cacheContentVer>>
       ELSE \* Target: tracks content revision counter so in-place updates invalidate cache
            /\ cacheSyncedLen' = logLen
            /\ cacheContentVer' = logContentVer
    /\ UNCHANGED <<memTurnVer, diskJsonlVer, maxPersistedVer, legacyJsonExists,
                   sessionDeleted, uiTitle, uiTitleSource, diskTitle,
                   diskTitleSource, userRenamed, titleTaskPhase, titleLoadedVer,
                   persistPhase, tmpWriters, logLen, logContentVer>>

Quiescent ==
    /\ persistPhase = "Idle"
    /\ titleTaskPhase \in {"Idle", "Done"}
    /\ UNCHANGED vars

Next ==
    \/ CompleteNextTurn
    \/ PersistStart
    \/ PersistCommit
    \/ TitleGenLoad
    \/ TitleGenStartWrite
    \/ TitleGenCommit
    \/ UserManualRename
    \/ DeleteSession
    \/ InPlaceToolResultUpdate
    \/ SyncProjectionCache
    \/ Quiescent

Fairness ==
    /\ WF_vars(PersistCommit)
    /\ WF_vars(TitleGenStartWrite)
    /\ WF_vars(TitleGenCommit)
    /\ WF_vars(SyncProjectionCache)

Spec == Init /\ [][Next]_vars /\ Fairness

-----------------------------------------------------------------------------
\* Safety Invariants

\* Persisted session log never regresses to an older turn version (unless deleted)
NoLostTurnOnDisk ==
    ~sessionDeleted => diskJsonlVer >= maxPersistedVer

\* Manual rename is never clobbered in UI or on disk by async title generation
ManualTitleNeverClobbered ==
    userRenamed => (uiTitle = "Manual" /\ diskTitle = "Manual")

\* Concurrent save() writers never share the same temp file path
NoTmpFileCollision ==
    tmpWriters <= 1

\* Deleting a session leaves neither .jsonl nor a zombie legacy .json behind
DeleteLeavesNoLegacyZombie ==
    sessionDeleted => (diskJsonlVer = 0 /\ ~legacyJsonExists)

\* Liveness Properties

\* Projection cache eventually reflects in-place tool-result updates
ProjectionCacheEventuallyFresh ==
    \A v \in 1..3 : [](logContentVer = v => <>(cacheContentVer = v \/ logContentVer /= v))

=============================================================================
