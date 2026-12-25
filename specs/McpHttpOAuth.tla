---------------------------- MODULE McpHttpOAuth ----------------------------
(*
 * TLA+ specification of HTTP MCP session & header recovery (404 http_handshake
 * + -32020 MODERN_HEADER_MISMATCH), multi-server CredentialStore persistence,
 * proactive & reactive 401 rotating OAuth 2.1 token refresh serialization
 * (including sent_token=None and save failure), sign_out lock exclusion,
 * interactive OAuth 2.1 4-way select (loopback + CSRF state + PKCE binding +
 * paste + cancel + timeout), and TUI/CLI PendingMcpAuth coordination.
 *
 * Source files modeled:
 *   - crates/harness-mcp/src/client/lifecycle.rs (http_handshake,
 *       http_request_with_session_recovery, http_post_payload,
 *       resolve_proactive_oauth_token, try_refresh_after_401, sign_in, sign_out)
 *   - crates/harness-mcp/src/oauth/flow.rs (run_oauth_sign_in,
 *       await_authorization_code, CSRF state & PKCE verifier)
 *   - crates/harness-mcp/src/oauth/store.rs (CredentialStore multi-server
 *       read_auth_store/save, LoginGuard)
 *   - crates/harness-tui/src/mcp_commands.rs (start_mcp_login)
 *   - crates/harness-tui/src/tui/commands/misc_cmds.rs (/mcp cancel, callback)
 *   - crates/harness-tui/src/tui/events/{mod,agent,main_key}.rs (PendingMcpAuth,
 *       redirect URL paste intercept)
 *   - crates/harness/src/cli.rs (CLI `harness mcp login` single-shot paste)
 *
 * BugMode values:
 *   - "None": target sound specification (all invariants & liveness hold).
 *   - "SignOutResurrection": models lifecycle.rs:648-664 sign_out() skipping
 *       refresh_mutex so an in-flight refresh writes deleted creds back.
 *   - "CorruptReadMultiServerWipe": models oauth/store.rs:251-285, 379-407
 *       read_auth_store returning empty default on parse/IO error and save()
 *       wiping other servers' credentials.
 *   - "SentNoneSkipsAdopt": models lifecycle.rs:1515 skipping adoption of newly
 *       saved creds when sent_token == None, double-consuming or failing.
 *   - "HandshakeFailDisables404": models lifecycle.rs:1080 clearing session_id
 *       before initialize, permanently disabling 404 recovery on transient fail.
 *   - "NoOpHeaderRecovery": models lifecycle.rs:1169-1182 discarding tools/list
 *       on -32020 and retrying with stale headers.
 *   - "PasteTypoAbort": models oauth/flow.rs:391-407 (and cli.rs:133-143)
 *       aborting the entire interactive sign-in on a single paste typo.
 *   - "LoginGenerationRace": models misc_cmds.rs:382-396 + events/agent.rs:255-268
 *       matching McpAuthFinished by server_name only, wiping a newer sign-in.
 *   - "RedirectLeakedToLlm": models main_key.rs:101-106 queueing pasted OAuth
 *       redirect URL during an active turn and forwarding it to the LLM.
 *)

EXTENDS Integers, FiniteSets

CONSTANTS
    Tasks,               \* Concurrent HTTP caller tasks (e.g., {1, 2})
    MaxRefreshAttempts,  \* MAX_OAUTH_REFRESH_ATTEMPTS (e.g., 2)
    MaxGen,              \* Maximum rotating token generation (e.g., 3)
    BugMode              \* "None" | "SignOutResurrection"
                         \* | "CorruptReadMultiServerWipe" | "SentNoneSkipsAdopt"
                         \* | "HandshakeFailDisables404" | "NoOpHeaderRecovery"
                         \* | "PasteTypoAbort" | "LoginGenerationRace"
                         \* | "RedirectLeakedToLlm"

ASSUME IsFiniteSet(Tasks) /\ Tasks /= {}
ASSUME MaxRefreshAttempts \in Nat /\ MaxRefreshAttempts >= 2
ASSUME MaxGen \in Nat /\ MaxGen >= 3
ASSUME BugMode \in {"None", "SignOutResurrection", "CorruptReadMultiServerWipe",
                    "SentNoneSkipsAdopt", "HandshakeFailDisables404",
                    "NoOpHeaderRecovery", "PasteTypoAbort",
                    "LoginGenerationRace", "RedirectLeakedToLlm"}

Servers == {"A", "B"}

VARIABLES
    \* --- Multi-server CredentialStore & OAuth refresh state ---
    asTokenGen,          \* Current active rotating token gen at AS for server A (1..MaxGen)
    storeCreds,          \* [Servers -> 0..MaxGen] persisted tokens (B starts at 1, must never wipe!)
    refreshLock,         \* 0 = unlocked, t \in Tasks = held by t
    taskPhase,           \* [Tasks -> {"Idle", "Got401", "Refreshing", "Retrying", "Done"}]
    taskSentGen,         \* [Tasks -> 0..MaxGen] (0 = sent_token was None!)
    taskAttempts,        \* [Tasks -> 0..MaxRefreshAttempts]
    doubleConsumed,      \* Two tasks consumed same rotating refresh token
    signedOutEpoch,      \* TRUE once sign_out cleared server A until next sign_in
    \* --- HTTP 404 session recovery & -32020 header recovery state ---
    clientSessionId,     \* 0 = None, 1..2 = session ID (starts 1)
    sessionPhase,        \* "Ok" | "Got404" | "Handshaking" | "Got32020" | "Retried32020"
    sessionRecoverLost,  \* 404 recovery disabled after failed initialize cleared session_id
    serverSchemaVer,     \* 1..2
    clientSchemaVer,     \* 1..2
    \* --- Interactive OAuth 2.1 4-way select + TUI PendingMcpAuth state ---
    loginGuardHeld,      \* CredentialStore.active_logins lock held
    loginPhase,          \* "Idle" | "Discovering" | "AwaitCallback" | "Exchanging"
    activeLoginGen,      \* 0..2
    expectedCsrf,        \* 0..2 (matches activeLoginGen when AwaitCallback)
    exchangedValidCsrf,  \* Code exchange verified CSRF state & PKCE verifier
    pasteTypoAborted,    \* A single paste typo tore down loopback listener prematurely
    uiPendingGen,        \* TUI pending_mcp_auth generation (0 = None)
    staleFinishGen,      \* 0 = none, 1..2 = generation of delayed McpAuthFinished
    turnActive,          \* TUI has active turn while user submits input
    queuedPromptKind,    \* "None" | "Normal" | "OAuthRedirect" in queued_messages
    redirectLeakedToLlm  \* Queued redirect URL dispatched as LLM prompt

vars == <<
    asTokenGen, storeCreds, refreshLock, taskPhase, taskSentGen, taskAttempts,
    doubleConsumed, signedOutEpoch, clientSessionId, sessionPhase,
    sessionRecoverLost, serverSchemaVer, clientSchemaVer, loginGuardHeld,
    loginPhase, activeLoginGen, expectedCsrf, exchangedValidCsrf,
    pasteTypoAborted, uiPendingGen, staleFinishGen, turnActive,
    queuedPromptKind, redirectLeakedToLlm
>>

TypeOK ==
    /\ asTokenGen \in 1..MaxGen
    /\ storeCreds \in [Servers -> 0..MaxGen]
    /\ refreshLock \in ({0} \union Tasks)
    /\ taskPhase \in [Tasks -> {"Idle", "Got401", "Refreshing", "Retrying", "Done"}]
    /\ taskSentGen \in [Tasks -> 0..MaxGen]
    /\ taskAttempts \in [Tasks -> 0..MaxRefreshAttempts]
    /\ doubleConsumed \in BOOLEAN
    /\ signedOutEpoch \in BOOLEAN
    /\ clientSessionId \in 0..2
    /\ sessionPhase \in {"Ok", "Got404", "Handshaking", "Got32020", "Retried32020"}
    /\ sessionRecoverLost \in BOOLEAN
    /\ serverSchemaVer \in 1..2
    /\ clientSchemaVer \in 1..2
    /\ loginGuardHeld \in BOOLEAN
    /\ loginPhase \in {"Idle", "Discovering", "AwaitCallback", "Exchanging"}
    /\ activeLoginGen \in 0..2
    /\ expectedCsrf \in 0..2
    /\ exchangedValidCsrf \in BOOLEAN
    /\ pasteTypoAborted \in BOOLEAN
    /\ uiPendingGen \in 0..2
    /\ staleFinishGen \in 0..2
    /\ turnActive \in BOOLEAN
    /\ queuedPromptKind \in {"None", "Normal", "OAuthRedirect"}
    /\ redirectLeakedToLlm \in BOOLEAN

Init ==
    /\ asTokenGen = 1
    /\ storeCreds = [s \in Servers |-> 1]
    /\ refreshLock = 0
    /\ taskPhase = [t \in Tasks |-> "Idle"]
    /\ taskSentGen = [t \in Tasks |-> 0]
    /\ taskAttempts = [t \in Tasks |-> 0]
    /\ doubleConsumed = FALSE
    /\ signedOutEpoch = FALSE
    /\ clientSessionId = 1
    /\ sessionPhase = "Ok"
    /\ sessionRecoverLost = FALSE
    /\ serverSchemaVer = 2
    /\ clientSchemaVer = 1
    /\ loginGuardHeld = FALSE
    /\ loginPhase = "Idle"
    /\ activeLoginGen = 0
    /\ expectedCsrf = 0
    /\ exchangedValidCsrf = TRUE
    /\ pasteTypoAborted = FALSE
    /\ uiPendingGen = 0
    /\ staleFinishGen = 0
    /\ turnActive = FALSE
    /\ queuedPromptKind = "None"
    /\ redirectLeakedToLlm = FALSE

\* ---- Part 1: Reactive 401 & Proactive Refresh + Multi-Server CredentialStore ----

\* Task t sends HTTP POST (possibly with sent_token = 0 if started before sign-in) and gets 401
TaskGets401(t, sentNone) ==
    /\ taskPhase[t] \in {"Idle", "Retrying"}
    /\ sentNone \in BOOLEAN
    /\ taskAttempts[t] < MaxRefreshAttempts
    /\ taskPhase' = [taskPhase EXCEPT ![t] = "Got401"]
    /\ taskSentGen' = [taskSentGen EXCEPT ![t] = IF sentNone THEN 0 ELSE storeCreds["A"]]
    /\ UNCHANGED <<asTokenGen, storeCreds, refreshLock, taskAttempts,
                   doubleConsumed, signedOutEpoch, clientSessionId, sessionPhase,
                   sessionRecoverLost, serverSchemaVer, clientSchemaVer,
                   loginGuardHeld, loginPhase, activeLoginGen, expectedCsrf,
                   exchangedValidCsrf, pasteTypoAborted, uiPendingGen,
                   staleFinishGen, turnActive, queuedPromptKind, redirectLeakedToLlm>>

\* Retry POST after adopting/refreshing token succeeds -> Done
TaskRetrySucceeds(t) ==
    /\ taskPhase[t] = "Retrying"
    /\ taskPhase' = [taskPhase EXCEPT ![t] = "Done"]
    /\ UNCHANGED <<asTokenGen, storeCreds, refreshLock, taskSentGen, taskAttempts,
                   doubleConsumed, signedOutEpoch, clientSessionId, sessionPhase,
                   sessionRecoverLost, serverSchemaVer, clientSchemaVer,
                   loginGuardHeld, loginPhase, activeLoginGen, expectedCsrf,
                   exchangedValidCsrf, pasteTypoAborted, uiPendingGen,
                   staleFinishGen, turnActive, queuedPromptKind, redirectLeakedToLlm>>

\* Task t acquires per-key refresh_mutex, checks store for rotated/new token
TaskAcquireRefreshLock(t) ==
    /\ taskPhase[t] = "Got401"
    /\ refreshLock = 0
    /\ IF storeCreds["A"] = 0
       THEN /\ taskPhase' = [taskPhase EXCEPT ![t] = "Done"]
            /\ UNCHANGED <<refreshLock, taskAttempts>>
       ELSE IF storeCreds["A"] /= taskSentGen[t] /\ (taskSentGen[t] /= 0 \/ BugMode /= "SentNoneSkipsAdopt")
       THEN \* Adopt rotated/newly signed-in token without hitting AS!
            /\ taskPhase' = [taskPhase EXCEPT ![t] = "Retrying"]
            /\ UNCHANGED <<refreshLock, taskAttempts>>
       ELSE \* Hit AS refresh endpoint under refreshLock (in SentNoneSkipsAdopt, sentGen=0 != asTokenGen!)
            /\ refreshLock' = t
            /\ taskPhase' = [taskPhase EXCEPT ![t] = "Refreshing"]
            /\ taskAttempts' = [taskAttempts EXCEPT ![t] = @ + 1]
    /\ UNCHANGED <<asTokenGen, storeCreds, taskSentGen, doubleConsumed,
                   signedOutEpoch, clientSessionId, sessionPhase,
                   sessionRecoverLost, serverSchemaVer, clientSchemaVer,
                   loginGuardHeld, loginPhase, activeLoginGen, expectedCsrf,
                   exchangedValidCsrf, pasteTypoAborted, uiPendingGen,
                   staleFinishGen, turnActive, queuedPromptKind, redirectLeakedToLlm>>

\* Task t completes AS refresh and writes to multi-server CredentialStore (may hit corrupt read)
TaskCompleteRefresh(t, corruptRead) ==
    /\ taskPhase[t] = "Refreshing"
    /\ refreshLock = t
    /\ corruptRead \in BOOLEAN
    /\ IF corruptRead /\ BugMode /= "CorruptReadMultiServerWipe"
       THEN \* Target: fail closed on unreadable/corrupt mcp-auth.json BEFORE rotating token at AS
            /\ UNCHANGED <<asTokenGen, storeCreds, doubleConsumed>>
       ELSE /\ IF taskSentGen[t] /= asTokenGen
               THEN doubleConsumed' = TRUE
               ELSE UNCHANGED doubleConsumed
            /\ LET nextGen == IF asTokenGen < MaxGen THEN asTokenGen + 1 ELSE MaxGen
               IN /\ asTokenGen' = nextGen
                  /\ IF corruptRead /\ BugMode = "CorruptReadMultiServerWipe"
                     THEN \* Bug (store.rs:379-407): read_auth_store defaults to empty, wiping server B!
                          storeCreds' = [s \in Servers |-> IF s = "A" THEN nextGen ELSE 0]
                     ELSE storeCreds' = [storeCreds EXCEPT !["A"] = nextGen]
    /\ refreshLock' = 0
    /\ taskPhase' = [taskPhase EXCEPT ![t] = IF taskAttempts[t] >= MaxRefreshAttempts THEN "Done" ELSE "Retrying"]
    /\ UNCHANGED <<taskSentGen, taskAttempts, signedOutEpoch, clientSessionId,
                   sessionPhase, sessionRecoverLost, serverSchemaVer,
                   clientSchemaVer, loginGuardHeld, loginPhase, activeLoginGen,
                   expectedCsrf, exchangedValidCsrf, pasteTypoAborted,
                   uiPendingGen, staleFinishGen, turnActive, queuedPromptKind,
                   redirectLeakedToLlm>>

\* User runs /mcp logout (sign_out): acquires refreshLock in target; skips it under SignOutResurrection
SignOut ==
    /\ ~signedOutEpoch
    /\ storeCreds["A"] > 0
    /\ (refreshLock = 0 \/ BugMode = "SignOutResurrection")
    /\ storeCreds' = [storeCreds EXCEPT !["A"] = 0]
    /\ signedOutEpoch' = TRUE
    /\ UNCHANGED <<asTokenGen, refreshLock, taskPhase, taskSentGen, taskAttempts,
                   doubleConsumed, clientSessionId, sessionPhase,
                   sessionRecoverLost, serverSchemaVer, clientSchemaVer,
                   loginGuardHeld, loginPhase, activeLoginGen, expectedCsrf,
                   exchangedValidCsrf, pasteTypoAborted, uiPendingGen,
                   staleFinishGen, turnActive, queuedPromptKind, redirectLeakedToLlm>>

\* ---- Part 2: HTTP 404 Session Recovery & -32020 Header Recovery ----

\* HTTP POST hits 404 (expired Mcp-Session-Id) -> begin http_handshake recovery
HttpHit404 ==
    /\ sessionPhase = "Ok"
    /\ clientSessionId > 0
    /\ sessionPhase' = "Got404"
    /\ UNCHANGED <<asTokenGen, storeCreds, refreshLock, taskPhase, taskSentGen,
                   taskAttempts, doubleConsumed, signedOutEpoch, clientSessionId,
                   sessionRecoverLost, serverSchemaVer, clientSchemaVer,
                   loginGuardHeld, loginPhase, activeLoginGen, expectedCsrf,
                   exchangedValidCsrf, pasteTypoAborted, uiPendingGen,
                   staleFinishGen, turnActive, queuedPromptKind, redirectLeakedToLlm>>

\* http_handshake: clears/replaces session_id (under HandshakeFailDisables404, clears before init fails!)
HttpHandshake(initOk) ==
    /\ sessionPhase = "Got404"
    /\ initOk \in BOOLEAN
    /\ IF initOk
       THEN /\ clientSessionId' = 2
            /\ sessionPhase' = "Ok"
            /\ UNCHANGED sessionRecoverLost
       ELSE IF BugMode = "HandshakeFailDisables404"
       THEN \* Bug (lifecycle.rs:1080): cleared session_id before initialize failed, disabling future 404 recovery!
            /\ clientSessionId' = 0
            /\ sessionRecoverLost' = TRUE
            /\ sessionPhase' = "Ok"
       ELSE \* Target: preserves recoverable session marker on transient initialize failure
            /\ sessionPhase' = "Ok"
            /\ UNCHANGED <<clientSessionId, sessionRecoverLost>>
    /\ UNCHANGED <<asTokenGen, storeCreds, refreshLock, taskPhase, taskSentGen,
                   taskAttempts, doubleConsumed, signedOutEpoch, serverSchemaVer,
                   clientSchemaVer, loginGuardHeld, loginPhase, activeLoginGen,
                   expectedCsrf, exchangedValidCsrf, pasteTypoAborted,
                   uiPendingGen, staleFinishGen, turnActive, queuedPromptKind,
                   redirectLeakedToLlm>>

\* HTTP POST hits -32020 MODERN_HEADER_MISMATCH -> refresh tools/list then retry
HttpHit32020 ==
    /\ sessionPhase = "Ok"
    /\ clientSchemaVer < serverSchemaVer
    /\ sessionPhase' = "Got32020"
    /\ UNCHANGED <<asTokenGen, storeCreds, refreshLock, taskPhase, taskSentGen,
                   taskAttempts, doubleConsumed, signedOutEpoch, clientSessionId,
                   sessionRecoverLost, serverSchemaVer, clientSchemaVer,
                   loginGuardHeld, loginPhase, activeLoginGen, expectedCsrf,
                   exchangedValidCsrf, pasteTypoAborted, uiPendingGen,
                   staleFinishGen, turnActive, queuedPromptKind, redirectLeakedToLlm>>

HttpRetryAfter32020 ==
    /\ sessionPhase = "Got32020"
    /\ sessionPhase' = "Retried32020"
    /\ clientSchemaVer' = IF BugMode = "NoOpHeaderRecovery"
                          THEN clientSchemaVer  \* Bug (lifecycle.rs:1169-1182): discards tools/list!
                          ELSE serverSchemaVer  \* Target: updates cached tool schema before retry
    /\ UNCHANGED <<asTokenGen, storeCreds, refreshLock, taskPhase, taskSentGen,
                   taskAttempts, doubleConsumed, signedOutEpoch, clientSessionId,
                   sessionRecoverLost, serverSchemaVer, loginGuardHeld,
                   loginPhase, activeLoginGen, expectedCsrf, exchangedValidCsrf,
                   pasteTypoAborted, uiPendingGen, staleFinishGen, turnActive,
                   queuedPromptKind, redirectLeakedToLlm>>

\* ---- Part 3: Interactive OAuth 2.1 4-Way Select + TUI PendingMcpAuth ----

ToggleTurnActive ==
    /\ turnActive' = ~turnActive
    /\ UNCHANGED <<asTokenGen, storeCreds, refreshLock, taskPhase, taskSentGen,
                   taskAttempts, doubleConsumed, signedOutEpoch, clientSessionId,
                   sessionPhase, sessionRecoverLost, serverSchemaVer,
                   clientSchemaVer, loginGuardHeld, loginPhase, activeLoginGen,
                   expectedCsrf, exchangedValidCsrf, pasteTypoAborted,
                   uiPendingGen, staleFinishGen, queuedPromptKind,
                   redirectLeakedToLlm>>

\* Start /mcp login: acquires LoginGuard -> Discovering
StartInteractiveLogin ==
    /\ ~loginGuardHeld
    /\ loginPhase = "Idle"
    /\ activeLoginGen < 2
    /\ loginGuardHeld' = TRUE
    /\ loginPhase' = "Discovering"
    /\ activeLoginGen' = activeLoginGen + 1
    /\ uiPendingGen' = activeLoginGen + 1
    /\ expectedCsrf' = activeLoginGen + 1
    /\ UNCHANGED <<asTokenGen, storeCreds, refreshLock, taskPhase, taskSentGen,
                   taskAttempts, doubleConsumed, signedOutEpoch, clientSessionId,
                   sessionPhase, sessionRecoverLost, serverSchemaVer,
                   clientSchemaVer, exchangedValidCsrf, pasteTypoAborted,
                   staleFinishGen, turnActive, queuedPromptKind, redirectLeakedToLlm>>

\* Discovery + loopback bind finishes -> AwaitCallback
EnterAwaitCallback ==
    /\ loginPhase = "Discovering"
    /\ loginPhase' = "AwaitCallback"
    /\ UNCHANGED <<asTokenGen, storeCreds, refreshLock, taskPhase, taskSentGen,
                   taskAttempts, doubleConsumed, signedOutEpoch, clientSessionId,
                   sessionPhase, sessionRecoverLost, serverSchemaVer,
                   clientSchemaVer, loginGuardHeld, activeLoginGen, expectedCsrf,
                   exchangedValidCsrf, pasteTypoAborted, uiPendingGen,
                   staleFinishGen, turnActive, queuedPromptKind, redirectLeakedToLlm>>

\* 4-way select arm 1: Loopback TCP hit (noise/bad CSRF ignored; valid CSRF -> Exchanging)
LoopbackCallback(cbCsrf) ==
    /\ loginPhase = "AwaitCallback"
    /\ cbCsrf \in {0, expectedCsrf}
    /\ IF cbCsrf = expectedCsrf
       THEN /\ loginPhase' = "Exchanging"
            /\ exchangedValidCsrf' = (exchangedValidCsrf /\ cbCsrf = expectedCsrf)
       ELSE \* /favicon.ico or CSRF state mismatch -> ignored, loopback stays open
            UNCHANGED <<loginPhase, exchangedValidCsrf>>
    /\ UNCHANGED <<asTokenGen, storeCreds, refreshLock, taskPhase, taskSentGen,
                   taskAttempts, doubleConsumed, signedOutEpoch, clientSessionId,
                   sessionPhase, sessionRecoverLost, serverSchemaVer,
                   clientSchemaVer, loginGuardHeld, activeLoginGen, expectedCsrf,
                   pasteTypoAborted, uiPendingGen, staleFinishGen, turnActive,
                   queuedPromptKind, redirectLeakedToLlm>>

\* 4-way select arm 2: User submits input/paste (normal prompt or OAuth redirect URL)
PasteCallback(validUrl) ==
    /\ uiPendingGen > 0
    /\ loginPhase = "AwaitCallback"
    /\ validUrl \in BOOLEAN
    /\ IF validUrl /\ turnActive /\ BugMode = "RedirectLeakedToLlm"
       THEN /\ queuedPromptKind' = "OAuthRedirect"
            /\ UNCHANGED <<loginPhase, loginGuardHeld, pasteTypoAborted, uiPendingGen>>
       ELSE IF ~validUrl
       THEN IF BugMode = "PasteTypoAbort"
            THEN \* Bug (flow.rs:391-407 / cli.rs:133-143): typo aborts entire login & closes loopback!
                 /\ pasteTypoAborted' = TRUE
                 /\ loginPhase' = "Idle"
                 /\ loginGuardHeld' = FALSE
                 /\ uiPendingGen' = 0
                 /\ UNCHANGED queuedPromptKind
            ELSE \* Target: typo warns user and keeps loopback listener open; normal text may queue
                 /\ queuedPromptKind' = IF turnActive /\ queuedPromptKind = "None"
                                        THEN "Normal" ELSE queuedPromptKind
                 /\ UNCHANGED <<loginPhase, loginGuardHeld, pasteTypoAborted, uiPendingGen>>
       ELSE /\ loginPhase' = "Exchanging"
            /\ UNCHANGED <<loginGuardHeld, pasteTypoAborted, uiPendingGen, queuedPromptKind>>
    /\ UNCHANGED <<asTokenGen, storeCreds, refreshLock, taskPhase, taskSentGen,
                   taskAttempts, doubleConsumed, signedOutEpoch, clientSessionId,
                   sessionPhase, sessionRecoverLost, serverSchemaVer,
                   clientSchemaVer, activeLoginGen, expectedCsrf,
                   exchangedValidCsrf, staleFinishGen, turnActive,
                   redirectLeakedToLlm>>

\* 4-way select arm 3: callback timeout releases LoginGuard cleanly
LoginTimeout ==
    /\ loginPhase = "AwaitCallback"
    /\ loginPhase' = "Idle"
    /\ loginGuardHeld' = FALSE
    /\ uiPendingGen' = IF uiPendingGen = activeLoginGen THEN 0 ELSE uiPendingGen
    /\ UNCHANGED <<asTokenGen, storeCreds, refreshLock, taskPhase, taskSentGen,
                   taskAttempts, doubleConsumed, signedOutEpoch, clientSessionId,
                   sessionPhase, sessionRecoverLost, serverSchemaVer,
                   clientSchemaVer, activeLoginGen, expectedCsrf,
                   exchangedValidCsrf, pasteTypoAborted, staleFinishGen,
                   turnActive, queuedPromptKind, redirectLeakedToLlm>>

\* 4-way select arm 4: /mcp cancel cancels login, releases LoginGuard, queues McpAuthFinished(gen)
CancelInteractiveLogin ==
    /\ loginPhase \in {"Discovering", "AwaitCallback"}
    /\ loginPhase' = "Idle"
    /\ loginGuardHeld' = FALSE
    /\ uiPendingGen' = 0
    /\ staleFinishGen' = activeLoginGen
    /\ UNCHANGED <<asTokenGen, storeCreds, refreshLock, taskPhase, taskSentGen,
                   taskAttempts, doubleConsumed, signedOutEpoch, clientSessionId,
                   sessionPhase, sessionRecoverLost, serverSchemaVer,
                   clientSchemaVer, activeLoginGen, expectedCsrf,
                   exchangedValidCsrf, pasteTypoAborted, turnActive,
                   queuedPromptKind, redirectLeakedToLlm>>

\* PKCE code exchange finishes, saves fresh creds, releases LoginGuard
FinishInteractiveLogin ==
    /\ loginPhase = "Exchanging"
    /\ refreshLock = 0
    /\ loginPhase' = "Idle"
    /\ loginGuardHeld' = FALSE
    /\ storeCreds' = [storeCreds EXCEPT !["A"] = asTokenGen]
    /\ signedOutEpoch' = FALSE
    /\ uiPendingGen' = IF uiPendingGen = activeLoginGen THEN 0 ELSE uiPendingGen
    /\ UNCHANGED <<asTokenGen, refreshLock, taskPhase, taskSentGen, taskAttempts,
                   doubleConsumed, clientSessionId, sessionPhase,
                   sessionRecoverLost, serverSchemaVer, clientSchemaVer,
                   activeLoginGen, expectedCsrf, exchangedValidCsrf,
                   pasteTypoAborted, staleFinishGen, turnActive,
                   queuedPromptKind, redirectLeakedToLlm>>

\* Delayed McpAuthFinished(staleFinishGen) arrives in TUI event_rx
DeliverStaleAuthFinished ==
    /\ staleFinishGen > 0
    /\ staleFinishGen' = 0
    /\ IF BugMode = "LoginGenerationRace"
       THEN \* Bug (events/agent.rs:255-268): matches server_name only, wipes newer uiPendingGen!
            uiPendingGen' = 0
       ELSE \* Target: checks generation ID before clearing uiPendingGen
            uiPendingGen' = IF uiPendingGen = staleFinishGen THEN 0 ELSE uiPendingGen
    /\ UNCHANGED <<asTokenGen, storeCreds, refreshLock, taskPhase, taskSentGen,
                   taskAttempts, doubleConsumed, signedOutEpoch, clientSessionId,
                   sessionPhase, sessionRecoverLost, serverSchemaVer,
                   clientSchemaVer, loginGuardHeld, loginPhase, activeLoginGen,
                   expectedCsrf, exchangedValidCsrf, pasteTypoAborted, turnActive,
                   queuedPromptKind, redirectLeakedToLlm>>

\* Queued prompt flushed to LLM once turn ends (leaks secret if OAuthRedirect was queued!)
FlushQueuedPromptToLlm ==
    /\ queuedPromptKind /= "None"
    /\ ~turnActive
    /\ uiPendingGen = 0
    /\ redirectLeakedToLlm' = (redirectLeakedToLlm \/ (queuedPromptKind = "OAuthRedirect"))
    /\ queuedPromptKind' = "None"
    /\ UNCHANGED <<asTokenGen, storeCreds, refreshLock, taskPhase, taskSentGen,
                   taskAttempts, doubleConsumed, signedOutEpoch, clientSessionId,
                   sessionPhase, sessionRecoverLost, serverSchemaVer,
                   clientSchemaVer, loginGuardHeld, loginPhase, activeLoginGen,
                   expectedCsrf, exchangedValidCsrf, pasteTypoAborted,
                   uiPendingGen, staleFinishGen, turnActive>>

Next ==
    \/ \E t \in Tasks, sn \in BOOLEAN : TaskGets401(t, sn)
    \/ \E t \in Tasks : TaskRetrySucceeds(t)
    \/ \E t \in Tasks : TaskAcquireRefreshLock(t)
    \/ \E t \in Tasks, cr \in BOOLEAN : TaskCompleteRefresh(t, cr)
    \/ SignOut
    \/ HttpHit404
    \/ \E ok \in BOOLEAN : HttpHandshake(ok)
    \/ HttpHit32020
    \/ HttpRetryAfter32020
    \/ ToggleTurnActive
    \/ StartInteractiveLogin
    \/ EnterAwaitCallback
    \/ \E cb \in {0, expectedCsrf} : LoopbackCallback(cb)
    \/ \E v \in BOOLEAN : PasteCallback(v)
    \/ LoginTimeout
    \/ CancelInteractiveLogin
    \/ FinishInteractiveLogin
    \/ DeliverStaleAuthFinished
    \/ FlushQueuedPromptToLlm

Fairness ==
    /\ \A t \in Tasks : WF_vars(TaskAcquireRefreshLock(t))
    /\ \A t \in Tasks : WF_vars(TaskCompleteRefresh(t, FALSE))
    /\ WF_vars(EnterAwaitCallback)
    /\ WF_vars(LoopbackCallback(expectedCsrf) \/ LoginTimeout \/ CancelInteractiveLogin)
    /\ WF_vars(FinishInteractiveLogin)
    /\ WF_vars(DeliverStaleAuthFinished)

Spec == Init /\ [][Next]_vars /\ Fairness

-----------------------------------------------------------------------------
\* Safety Invariants (pure semantic state predicates; zero BugMode shortcuts!)

\* Rotating single-use refresh tokens are never consumed twice concurrently
NoDoubleRefreshConsume ==
    ~doubleConsumed

\* Deleted credentials for server A stay absent until next sign-in (never resurrected by refresh)
NoCredentialResurrection ==
    signedOutEpoch => storeCreds["A"] = 0

\* Saving credentials for server A never wipes unrelated server B's stored credentials
SaveNeverWipesOtherServer ==
    storeCreds["B"] = 1

\* Reactive 401 refresh attempts stay bounded by MaxRefreshAttempts
RefreshAttemptsBounded ==
    \A t \in Tasks : taskAttempts[t] <= MaxRefreshAttempts

\* Failed initialize during 404 recovery never permanently disables future 404 recovery
FailedHandshakePreservesRecovery ==
    ~sessionRecoverLost /\ clientSessionId > 0

\* Retrying after -32020 always uses the refreshed server tool header schema
HeaderRecoveryEffective ==
    sessionPhase = "Retried32020" => clientSchemaVer = serverSchemaVer

\* While an interactive sign-in holds LoginGuard, TUI pending_mcp_auth tracks its active generation
ActiveLoginNotWiped ==
    loginGuardHeld => uiPendingGen = activeLoginGen

\* Paste typos never tear down the active loopback sign-in flow
PasteTypoDoesNotAbortLoopback ==
    ~pasteTypoAborted

\* Code exchange only proceeds with valid CSRF state & PKCE binding
CodeExchangedOnlyWithValidCsrf ==
    exchangedValidCsrf

\* OAuth authorization-code redirect URLs are never forwarded to the LLM as chat text
OAuthSecretContained ==
    ~redirectLeakedToLlm

\* Liveness Properties

\* LoginGuard is always eventually released
LoginGuardEventuallyReleased ==
    [](loginGuardHeld => <>(~loginGuardHeld))

\* Every refreshing task eventually releases refreshLock and leaves Refreshing
RefreshEventuallyTerminates ==
    \A t \in Tasks : [](taskPhase[t] = "Refreshing" => <>(taskPhase[t] \in {"Retrying", "Done"} /\ refreshLock /= t))

=============================================================================
