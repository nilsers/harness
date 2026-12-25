--------------------------- MODULE ScipIndexCache ---------------------------
(*
 * TLA+ specification of SCIP incremental indexing (Strategy::ReindexOnSourceChange),
 * source manifest freshness checks, multi-indexer manifest RMW persistence,
 * indexer subprocess pipe-buffer deadlock & cancellation process-group teardown,
 * intra-process temp-file staging uniqueness, 3-point stat/read/stat sidecar
 * .hcache TOCTOU, and CodeWorkspace cache invalidation in harness-code-server
 * and AgentHostHandler (ipc_host.rs).
 *
 * Source files modeled:
 *   - crates/harness-code/src/scip/indexer.rs (run_indexers, run_one,
 *       run_indexer_command, may_skip, refresh_manifest at L286-L627)
 *   - crates/harness-code/src/scip/manifest.rs (load_manifest, write_manifest,
 *       PID-only manifest.tmp.<pid>.json at L79-L113)
 *   - crates/harness-code/src/scip/cache.rs (load_index_with_cache,
 *       write_sidecar 3-point stat/read/stat & .tmp.<pid>.hcache at L584-L671)
 *   - crates/harness-code/src/lib.rs (CodeWorkspace::load_scip sticky cache)
 *   - crates/harness-code/src/bin/harness-code-server.rs &
 *       crates/harness-agent/src/agent/ipc_host.rs (long-lived CodeWorkspace)
 *
 * BugMode values:
 *   - "None": target sound specification (all invariants & liveness hold).
 *   - "PostRunManifestToctou": models indexer.rs:429-495 walking workspace
 *       AFTER run_indexer_command completes, recording post-edit source V2
 *       in manifest.json for a stale V1 .scip index -> false SkippedFresh.
 *   - "ManifestLostUpdate": models indexer.rs:548-624 + manifest.rs:105
 *       performing unlocked RMW on manifest.json across concurrent indexers.
 *   - "StickyServerCache": models lib.rs:45, 74-90 caching Some(None) or a
 *       stale ScipWorkspace forever without mtime/reload checks.
 *   - "PipeBufferDeadlock": models indexer.rs:300-333 awaiting child.wait()
 *       before reading piped stdout/stderr, deadlocking verbose indexers.
 *   - "OrphanIndexerOnCancel": models indexer.rs:300-310 omitting kill_on_drop
 *       and ProcessGroupKillGuard, leaking indexer subprocesses on cancel.
 *   - "PidOnlyTmpCollision": models indexer.rs:289 / manifest.rs:105 /
 *       cache.rs:600 using PID-only temp paths shared by same-PID tasks.
 *   - "SidecarStatReadStatToctou": models cache.rs:658, 664, 591 combining
 *       stat1(mtime) + read2(payload) + stat3(len) across concurrent .scip swap.
 *)

EXTENDS Integers, FiniteSets

CONSTANTS
    MaxVer,   \* Maximum workspace source version (e.g., 2)
    BugMode   \* "None" | "PostRunManifestToctou" | "ManifestLostUpdate"
              \* | "StickyServerCache" | "PipeBufferDeadlock"
              \* | "OrphanIndexerOnCancel" | "PidOnlyTmpCollision"
              \* | "SidecarStatReadStatToctou"

ASSUME MaxVer \in Nat /\ MaxVer >= 2
ASSUME BugMode \in {"None", "PostRunManifestToctou", "ManifestLostUpdate",
                    "StickyServerCache", "PipeBufferDeadlock",
                    "OrphanIndexerOnCancel", "PidOnlyTmpCollision",
                    "SidecarStatReadStatToctou"}

Langs == {"rust", "ts"}

VARIABLES
    srcVer,          \* [Langs -> 1..MaxVer] current workspace source versions
    scipVer,         \* [Langs -> 0..MaxVer] on-disk .scip index version (0 = missing)
    manifestVer,     \* [Langs -> 0..MaxVer] on-disk manifest.json version per lang
    maxManifestVer,  \* [Langs -> 0..MaxVer] highest manifest version ever written for lang
    idxPhase,        \* [Langs -> {"Idle", "Running", "WriteManifest"}]
    idxSnapVer,      \* [Langs -> 0..MaxVer] source snapshot read by indexer
    idxLoadedMan,    \* [Langs -> [Langs -> 0..MaxVer]] manifest snapshot for RMW
    idxPipeBlocked,  \* [Langs -> BOOLEAN] child blocked writing to unread OS pipe
    orphanAlive,     \* [Langs -> BOOLEAN] leaked indexer process after future drop
    falseFreshSkip,  \* may_skip skipped when scipVer /= srcVer
    \* --- 3-point sidecar .hcache stat/read/stat & temp-file staging state ---
    sidecarPhase,    \* "Idle" | "Statted" | "ReadBytes" | "WritingTmp"
    scMetaVer,       \* Version observed at STAT #1 (mtime)
    scPayloadVer,    \* Version observed at READ #2 (bytes)
    sidecarMetaVer,  \* Published .hcache header mtime version
    sidecarLenVer,   \* Published .hcache header len version (STAT #3)
    sidecarPayVer,   \* Published .hcache decoded payload version
    samePidTmpHolders, \* Count of concurrent same-PID writers using shared tmp path (0..2)
    \* --- Long-lived CodeWorkspace::scip cache ---
    serverCachedVer  \* (-1) = None, 0 = Some(None), v > 0 = Some(Some(v))

vars == <<
    srcVer, scipVer, manifestVer, maxManifestVer, idxPhase, idxSnapVer,
    idxLoadedMan, idxPipeBlocked, orphanAlive, falseFreshSkip,
    sidecarPhase, scMetaVer, scPayloadVer, sidecarMetaVer, sidecarLenVer,
    sidecarPayVer, samePidTmpHolders, serverCachedVer
>>

TypeOK ==
    /\ srcVer \in [Langs -> 1..MaxVer]
    /\ scipVer \in [Langs -> 0..MaxVer]
    /\ manifestVer \in [Langs -> 0..MaxVer]
    /\ maxManifestVer \in [Langs -> 0..MaxVer]
    /\ idxPhase \in [Langs -> {"Idle", "Running", "WriteManifest"}]
    /\ idxSnapVer \in [Langs -> 0..MaxVer]
    /\ idxLoadedMan \in [Langs -> [Langs -> 0..MaxVer]]
    /\ idxPipeBlocked \in [Langs -> BOOLEAN]
    /\ orphanAlive \in [Langs -> BOOLEAN]
    /\ falseFreshSkip \in BOOLEAN
    /\ sidecarPhase \in {"Idle", "Statted", "ReadBytes", "WritingTmp"}
    /\ scMetaVer \in 0..MaxVer
    /\ scPayloadVer \in 0..MaxVer
    /\ sidecarMetaVer \in 0..MaxVer
    /\ sidecarLenVer \in 0..MaxVer
    /\ sidecarPayVer \in 0..MaxVer
    /\ samePidTmpHolders \in 0..2
    /\ serverCachedVer \in (-1)..MaxVer

Init ==
    /\ srcVer = [l \in Langs |-> 1]
    /\ scipVer = [l \in Langs |-> 0]
    /\ manifestVer = [l \in Langs |-> 0]
    /\ maxManifestVer = [l \in Langs |-> 0]
    /\ idxPhase = [l \in Langs |-> "Idle"]
    /\ idxSnapVer = [l \in Langs |-> 0]
    /\ idxLoadedMan = [l \in Langs |-> [k \in Langs |-> 0]]
    /\ idxPipeBlocked = [l \in Langs |-> FALSE]
    /\ orphanAlive = [l \in Langs |-> FALSE]
    /\ falseFreshSkip = FALSE
    /\ sidecarPhase = "Idle"
    /\ scMetaVer = 0
    /\ scPayloadVer = 0
    /\ sidecarMetaVer = 0
    /\ sidecarLenVer = 0
    /\ sidecarPayVer = 0
    /\ samePidTmpHolders = 0
    /\ serverCachedVer = -1

\* User or AI agent edits a source file in language l
EditSource(l) ==
    /\ l \in Langs
    /\ srcVer[l] < MaxVer
    /\ srcVer' = [srcVer EXCEPT ![l] = @ + 1]
    /\ UNCHANGED <<scipVer, manifestVer, maxManifestVer, idxPhase, idxSnapVer,
                   idxLoadedMan, idxPipeBlocked, orphanAlive, falseFreshSkip,
                   sidecarPhase, scMetaVer, scPayloadVer, sidecarMetaVer,
                   sidecarLenVer, sidecarPayVer, samePidTmpHolders, serverCachedVer>>

\* ReindexOnSourceChange checks may_skip, else spawns indexer subprocess
StartIndexer(l) ==
    /\ l \in Langs
    /\ idxPhase[l] = "Idle"
    /\ IF manifestVer[l] = srcVer[l] /\ scipVer[l] > 0
       THEN /\ falseFreshSkip' = (falseFreshSkip \/ (scipVer[l] /= srcVer[l]))
            /\ UNCHANGED <<idxPhase, idxSnapVer, idxLoadedMan, idxPipeBlocked>>
       ELSE /\ idxPhase' = [idxPhase EXCEPT ![l] = "Running"]
            /\ idxSnapVer' = [idxSnapVer EXCEPT ![l] = srcVer[l]]
            /\ idxLoadedMan' = [idxLoadedMan EXCEPT ![l] = manifestVer]
            /\ idxPipeBlocked' = [idxPipeBlocked EXCEPT ![l] = (BugMode = "PipeBufferDeadlock")]
            /\ UNCHANGED falseFreshSkip
    /\ UNCHANGED <<srcVer, scipVer, manifestVer, maxManifestVer, orphanAlive,
                   sidecarPhase, scMetaVer, scPayloadVer, sidecarMetaVer,
                   sidecarLenVer, sidecarPayVer, samePidTmpHolders, serverCachedVer>>

\* Indexer subprocess finishes (blocked if child filled unread OS pipe buffer!)
FinishIndexerSubprocess(l) ==
    /\ l \in Langs
    /\ idxPhase[l] = "Running"
    /\ ~idxPipeBlocked[l]
    /\ scipVer' = [scipVer EXCEPT ![l] = idxSnapVer[l]]
    /\ idxPhase' = [idxPhase EXCEPT ![l] = "WriteManifest"]
    /\ samePidTmpHolders' = IF BugMode = "PidOnlyTmpCollision"
                            THEN (IF samePidTmpHolders < 2 THEN samePidTmpHolders + 1 ELSE 2)
                            ELSE 1  \* Unique manifest.tmp.<pid>.<seq>.json
    /\ UNCHANGED <<srcVer, manifestVer, maxManifestVer, idxSnapVer, idxLoadedMan,
                   idxPipeBlocked, orphanAlive, falseFreshSkip, sidecarPhase,
                   scMetaVer, scPayloadVer, sidecarMetaVer, sidecarLenVer,
                   sidecarPayVer, serverCachedVer>>

\* Future running run_indexers is cancelled/dropped while indexer subprocess is Running
CancelIndexer(l) ==
    /\ l \in Langs
    /\ idxPhase[l] = "Running"
    /\ ~idxPipeBlocked[l]
    /\ idxPhase' = [idxPhase EXCEPT ![l] = "Idle"]
    /\ orphanAlive' = [orphanAlive EXCEPT ![l] = (BugMode = "OrphanIndexerOnCancel")]
    /\ UNCHANGED <<srcVer, scipVer, manifestVer, maxManifestVer, idxSnapVer,
                   idxLoadedMan, idxPipeBlocked, falseFreshSkip, sidecarPhase,
                   scMetaVer, scPayloadVer, sidecarMetaVer, sidecarLenVer,
                   sidecarPayVer, samePidTmpHolders, serverCachedVer>>

\* Persist manifest.json entry for language l
WriteManifest(l) ==
    /\ l \in Langs
    /\ idxPhase[l] = "WriteManifest"
    /\ LET recordedVer == IF BugMode = "PostRunManifestToctou"
                          THEN srcVer[l]
                          ELSE idxSnapVer[l]
       IN /\ IF BugMode = "ManifestLostUpdate"
             THEN manifestVer' = [k \in Langs |->
                      IF k = l THEN recordedVer ELSE idxLoadedMan[l][k]]
             ELSE manifestVer' = [manifestVer EXCEPT ![l] = recordedVer]
          /\ maxManifestVer' = [maxManifestVer EXCEPT ![l] =
                  IF recordedVer > @ THEN recordedVer ELSE @]
    /\ idxPhase' = [idxPhase EXCEPT ![l] = "Idle"]
    /\ samePidTmpHolders' = IF samePidTmpHolders > 0 THEN samePidTmpHolders - 1 ELSE 0
    /\ UNCHANGED <<srcVer, scipVer, idxSnapVer, idxLoadedMan, idxPipeBlocked,
                   orphanAlive, falseFreshSkip, sidecarPhase, scMetaVer,
                   scPayloadVer, sidecarMetaVer, sidecarLenVer, sidecarPayVer,
                   serverCachedVer>>

\* Sidecar cache Step 1: STAT #1 (mtime) on rust.scip
SidecarStat1 ==
    /\ sidecarPhase = "Idle"
    /\ scipVer["rust"] > 0
    /\ sidecarPayVer /= scipVer["rust"]
    /\ scMetaVer' = scipVer["rust"]
    /\ sidecarPhase' = "Statted"
    /\ UNCHANGED <<srcVer, scipVer, manifestVer, maxManifestVer, idxPhase,
                   idxSnapVer, idxLoadedMan, idxPipeBlocked, orphanAlive,
                   falseFreshSkip, scPayloadVer, sidecarMetaVer, sidecarLenVer,
                   sidecarPayVer, samePidTmpHolders, serverCachedVer>>

\* Sidecar cache Step 2: READ #2 (bytes); target opens one fd and reads+fstats atomically
SidecarRead2 ==
    /\ sidecarPhase = "Statted"
    /\ scPayloadVer' = IF BugMode = "SidecarStatReadStatToctou"
                       THEN scipVer["rust"]   \* Separate path lookup may read newer version!
                       ELSE scMetaVer         \* Target: single open File fd
    /\ sidecarPhase' = "ReadBytes"
    /\ UNCHANGED <<srcVer, scipVer, manifestVer, maxManifestVer, idxPhase,
                   idxSnapVer, idxLoadedMan, idxPipeBlocked, orphanAlive,
                   falseFreshSkip, scMetaVer, sidecarMetaVer, sidecarLenVer,
                   sidecarPayVer, samePidTmpHolders, serverCachedVer>>

\* Sidecar cache Step 3: write_sidecar writes temp .hcache (re-stats path #3 under TOCTOU bug)
SidecarWrite3 ==
    /\ sidecarPhase = "ReadBytes"
    /\ sidecarMetaVer' = scMetaVer
    /\ sidecarPayVer' = scPayloadVer
    /\ sidecarLenVer' = IF BugMode = "SidecarStatReadStatToctou"
                        THEN scipVer["rust"]  \* Bug (cache.rs:591): third separate stat!
                        ELSE scPayloadVer     \* Target: uses len of same read fd
    /\ sidecarPhase' = "Idle"
    /\ UNCHANGED <<srcVer, scipVer, manifestVer, maxManifestVer, idxPhase,
                   idxSnapVer, idxLoadedMan, idxPipeBlocked, orphanAlive,
                   falseFreshSkip, scMetaVer, scPayloadVer, samePidTmpHolders,
                   serverCachedVer>>

\* harness-code-server / ipc_host CodeWorkspace query loads or refreshes ScipWorkspace
ServerQueryScip ==
    /\ IF BugMode = "StickyServerCache"
       THEN IF serverCachedVer = -1
            THEN serverCachedVer' = scipVer["rust"]
            ELSE UNCHANGED serverCachedVer
       ELSE serverCachedVer' = scipVer["rust"]
    /\ UNCHANGED <<srcVer, scipVer, manifestVer, maxManifestVer, idxPhase,
                   idxSnapVer, idxLoadedMan, idxPipeBlocked, orphanAlive,
                   falseFreshSkip, sidecarPhase, scMetaVer, scPayloadVer,
                   sidecarMetaVer, sidecarLenVer, sidecarPayVer, samePidTmpHolders>>

Next ==
    \/ \E l \in Langs : EditSource(l)
    \/ \E l \in Langs : StartIndexer(l)
    \/ \E l \in Langs : FinishIndexerSubprocess(l)
    \/ \E l \in Langs : CancelIndexer(l)
    \/ \E l \in Langs : WriteManifest(l)
    \/ SidecarStat1
    \/ SidecarRead2
    \/ SidecarWrite3
    \/ ServerQueryScip

Fairness ==
    /\ \A l \in Langs : WF_vars(FinishIndexerSubprocess(l))
    /\ \A l \in Langs : WF_vars(WriteManifest(l))
    /\ WF_vars(SidecarRead2)
    /\ WF_vars(SidecarWrite3)
    /\ WF_vars(ServerQueryScip)

Spec == Init /\ [][Next]_vars /\ Fairness

-----------------------------------------------------------------------------
\* Safety Invariants (pure semantic state predicates)

\* SkippedFresh is sound: never skips indexing when on-disk .scip /= current source
SkippedFreshSound ==
    ~falseFreshSkip

\* Manifest never claims a newer source version than what .scip actually indexed
ManifestNeverAheadOfScip ==
    \A l \in Langs : manifestVer[l] <= scipVer[l]

\* Concurrent multi-language indexers never erase another language's manifest entry
NoManifestLostUpdate ==
    \A l \in Langs : manifestVer[l] >= maxManifestVer[l]

\* Dropping/cancelling an indexer future never leaves an orphan indexer process running
NoOrphanIndexerAfterCancel ==
    \A l \in Langs : ~orphanAlive[l]

\* Concurrent same-PID tasks never collide on a shared PID-only temp file
NoTmpFileCollision ==
    samePidTmpHolders <= 1

\* Sidecar .hcache header metadata (mtime & len) always matches its decoded payload version
SidecarHeaderMatchesPayload ==
    sidecarPayVer > 0 => (sidecarMetaVer = sidecarPayVer /\ sidecarLenVer = sidecarPayVer)

\* Liveness Properties

\* A started indexer subprocess always completes rather than deadlocking on full OS pipes
IndexerEventuallyCompletes ==
    \A l \in Langs : [](idxPhase[l] = "Running" => <>(idxPhase[l] /= "Running"))

\* Long-lived harness-code-server / ipc_host eventually observes updated .scip indexes
ServerEventuallySeesFreshIndex ==
    \A v \in 1..MaxVer :
        [](scipVer["rust"] = v => <>(serverCachedVer = v \/ scipVer["rust"] /= v))

=============================================================================
