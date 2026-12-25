------------------------- MODULE ContextCompaction -------------------------
(*
 * TLA+ specification of Harness's multi-round 4-tier context compaction
 * pipeline, multi-tool (Assistant(tool_calls), Tool+) atomic message grouping,
 * group-based aged_limit boundary, compaction_cooldown_until, context_tokens_stale,
 * runtime learned_context_windows monotonic downward ratchet, and single
 * provider overflow retry per round.
 *
 * Source files modeled:
 *   - crates/harness-agent/src/agent/compaction.rs (group_messages,
 *       recent_group_messages, shrink_messages_for_summary,
 *       cache_aligned_summary_messages, aged_tool_offload_pass,
 *       mask_aged_tool_observations, needs_compaction_with,
 *       compact_with_mode, request_compaction_summary, fallback_trim_messages)
 *   - crates/harness-agent/src/agent/turn.rs (compaction_cooldown_until,
 *       retried_after_overflow at L170-L194, L420-L434)
 *   - crates/harness-agent/src/agent/mod.rs (recompute_budgets,
 *       learn_context_limit_from_error, context_tokens_stale at L581-L647)
 *
 * BugMode values:
 *   - "None": target sound specification (all invariants & liveness hold).
 *   - "Tier1ReturnsSkipped": models compaction.rs:804, 839 returning Skipped
 *       after Tier 1/2 offload drops context_tokens < compact_tokens, aborting
 *       overflow recovery in turn.rs:429.
 *   - "CacheAlignedCorruptsPairing": models compaction.rs:541-548 emitting an
 *       empty Assistant ahead of a shrunk Tool message (orphaning tools).
 *   - "CacheAlignedBloat": models compaction.rs:534-553 re-inserting original
 *       unshrunk messages when shrunk_iter.peek() stops matching, so shrunk
 *       summary input is no smaller than full history.
 *   - "DuplicateSystem": models compaction.rs:250-254 + L885 appending a
 *       second System message when groups.len() <= MIN_RECENT_GROUPS.
 *   - "AgedLimitSkipsOldTools": models compaction.rs:555-568, 593-605 computing
 *       aged_limit over first recent_start messages instead of groups, missing
 *       aged Tool messages in multi-tool groups.
 *   - "StaleTokensSuppressProactive": models agent/mod.rs:588 + compaction.rs:724
 *       leaving context_tokens_stale = TRUE after shrinking context window,
 *       suppressing proactive compaction even when tokens >= compact_tokens.
 *)

EXTENDS Integers, Sequences, FiniteSets

CONSTANTS
    Window,          \* Nominal context window (e.g., 10)
    CompactThresh,   \* Compaction threshold (e.g., 7)
    MinRecentGroups, \* MIN_RECENT_GROUPS kept verbatim (e.g., 2)
    MaxRounds,       \* Multi-round budget (e.g., 2, exercising cooldown & ratchet)
    BugMode          \* "None" | "Tier1ReturnsSkipped" | "CacheAlignedCorruptsPairing"
                     \* | "CacheAlignedBloat" | "DuplicateSystem"
                     \* | "AgedLimitSkipsOldTools" | "StaleTokensSuppressProactive"

ASSUME Window \in Nat /\ Window >= 8
ASSUME CompactThresh \in Nat /\ CompactThresh >= 4 /\ CompactThresh < Window
ASSUME MinRecentGroups \in Nat /\ MinRecentGroups >= 1
ASSUME MaxRounds \in Nat /\ MaxRounds >= 2
ASSUME BugMode \in {"None", "Tier1ReturnsSkipped", "CacheAlignedCorruptsPairing",
                    "CacheAlignedBloat", "DuplicateSystem",
                    "AgedLimitSkipsOldTools", "StaleTokensSuppressProactive"}

Roles == {"Sys", "Usr", "AsstCall", "AsstEmpty", "Tool"}
Msg(r, sz, off, msk) == [role |-> r, size |-> sz, offloaded |-> off, masked |-> msk]

RECURSIVE SumSizes(_)
SumSizes(s) ==
    IF Len(s) = 0 THEN 0
    ELSE s[1].size + SumSizes(Tail(s))

\* Valid OpenAI wire history supporting multi-tool groups [AsstCall, Tool+]:
\* 1. Exactly one System message, at index 1.
\* 2. Every AsstCall at i is immediately followed by at least one Tool at i+1.
\* 3. Every Tool at i is immediately preceded by AsstCall or Tool (belongs to a call group).
ValidHistory(s) ==
    /\ Len(s) >= 1
    /\ s[1].role = "Sys"
    /\ \A i \in 2..Len(s) : s[i].role /= "Sys"
    /\ \A i \in 1..Len(s) :
        s[i].role = "AsstCall" => (i < Len(s) /\ s[i + 1].role = "Tool")
    /\ \A i \in 1..Len(s) :
        s[i].role = "Tool" => (i > 1 /\ s[i - 1].role \in {"AsstCall", "Tool"})

\* Count atomic message groups: each non-Tool message opens a group
GroupCount(s) ==
    Cardinality({i \in 1..Len(s) : s[i].role /= "Tool"})

\* Correct group-based aged boundary: index of last message belonging to the first
\* (GroupCount(s) - MinRecentGroups) groups.
NonToolIndices(s) == {i \in 1..Len(s) : s[i].role /= "Tool"}

\* Index of k-th non-Tool message (1-based) in s
KthNonTool(s, k) ==
    CHOOSE idx \in 1..Len(s) :
        /\ s[idx].role /= "Tool"
        /\ Cardinality({j \in 1..idx : s[j].role /= "Tool"}) = k

CorrectAgedLimit(s) ==
    LET g == GroupCount(s)
    IN IF g <= MinRecentGroups THEN 0
       ELSE KthNonTool(s, g - MinRecentGroups + 1) - 1

\* Buggy Rust calculation (compaction.rs:555-568): takes only first recent_start *messages*
BuggyAgedLimit(s) ==
    LET g == GroupCount(s)
        recentStart == IF g > MinRecentGroups THEN g - MinRecentGroups ELSE 0
    IN IF recentStart = 0 THEN 0
       ELSE Cardinality({j \in 1..recentStart : s[j].role /= "Tool"}) + 1

\* Multi-tool conversation with 4 groups:
\*   G1: [Sys(1)]
\*   G2: [AsstCall(1), Tool(1), Tool(5)]  <- AGED group; Tool(5) is at index 4!
\*   G3: [Usr(1)]                          <- RECENT group 1
\*   G4: [AsstCall(1), Tool(1)]            <- RECENT group 2
\* Total = 11. With MinRecentGroups = 2:
\*   CorrectAgedLimit = 4 (includes Tool(5), shrinks 5->1 => total 7 < CompactThresh=8!)
\*   BuggyAgedLimit = 3 (counts messages instead of groups -> SKIPS Tool(5) at index 4!)
InitMultiToolHistory ==
    << Msg("Sys", 1, FALSE, FALSE),
       Msg("AsstCall", 1, FALSE, FALSE),
       Msg("Tool", 1, FALSE, FALSE),
       Msg("Tool", 5, FALSE, FALSE),
       Msg("Usr", 1, FALSE, FALSE),
       Msg("AsstCall", 1, FALSE, FALSE),
       Msg("Tool", 1, FALSE, FALSE) >>

\* Heavy history that escalates through Tier 1 -> Tier 2 -> Tier 3 -> Tier 4 (total = 11)
InitHeavyHistory ==
    << Msg("Sys", 1, FALSE, FALSE),
       Msg("AsstCall", 1, FALSE, FALSE),
       Msg("Tool", 3, FALSE, FALSE),
       Msg("Usr", 3, FALSE, FALSE),
       Msg("AsstCall", 1, FALSE, FALSE),
       Msg("Tool", 2, FALSE, FALSE) >>

\* Short history with <= MinRecentGroups (2 groups: Sys, Usr; total = 9)
InitShortHistory ==
    << Msg("Sys", 1, FALSE, FALSE),
       Msg("Usr", 8, FALSE, FALSE) >>

\* Helper: extract the final atomic group from s (never splits AsstCall/Tool, never returns Sys)
LastGroup(s) ==
    IF Len(s) <= 1 THEN <<>>
    ELSE IF s[Len(s)].role = "Tool"
    THEN LET startIdx == CHOOSE i \in 2..Len(s) :
                            s[i].role = "AsstCall" /\ \A j \in (i + 1)..Len(s) : s[j].role = "Tool"
         IN SubSeq(s, startIdx, Len(s))
    ELSE << s[Len(s)] >>

VARIABLES
    phase,               \* "Ready" | "Tier1" | "Tier2" | "Tier3Full"
                         \* | "Tier3Shrunk" | "Tier4Fallback" | "RetryLlm"
                         \* | "RoundEnd" | "Aborted" | "Done"
    round,               \* 1..MaxRounds
    msgs,                \* Sequence of message records
    summaryInput,        \* Sequence passed to request_compaction_summary
    summaryOrigTokens,   \* Token count of msgs when Tier3Shrunk ran (0 if not run)
    learnedWindow,       \* Runtime-learned context window (ratchets downward)
    prevLearnedWindow,   \* Previous learnedWindow
    contextTokensStale,  \* context_tokens_stale flag after window change
    proactiveSkippedDueStale, \* Proactive compaction skipped when Tokens >= thresh due to stale flag
    cooldownUntil,       \* compaction_cooldown_until (0 if inactive)
    fromOverflow,        \* Compaction triggered by context_length_exceeded
    retriedOverflow,     \* retried_after_overflow (at most 1 retry per round)
    historyMutated,      \* Any tier reduced history during current compaction
    agedToolMissed,      \* Tier 1 ran with an aged offloadable Tool (>=4) but missed it
    outcome,             \* "None" | "Skipped" | "Compacted" | "FallbackTrimmed"
    summaryLlmCalls      \* 0..2 per compaction

vars == <<
    phase, round, msgs, summaryInput, summaryOrigTokens,
    learnedWindow, prevLearnedWindow, contextTokensStale,
    proactiveSkippedDueStale, cooldownUntil, fromOverflow, retriedOverflow,
    historyMutated, agedToolMissed, outcome, summaryLlmCalls
>>

TypeOK ==
    /\ phase \in {"Ready", "Tier1", "Tier2", "Tier3Full", "Tier3Shrunk",
                  "Tier4Fallback", "RetryLlm", "RoundEnd", "Aborted", "Done"}
    /\ round \in 1..MaxRounds
    /\ Len(msgs) >= 1 /\ Len(msgs) <= 9
    /\ \A i \in 1..Len(msgs) :
        /\ msgs[i].role \in Roles
        /\ msgs[i].size \in 1..8
        /\ msgs[i].offloaded \in BOOLEAN
        /\ msgs[i].masked \in BOOLEAN
    /\ Len(summaryInput) <= 9
    /\ summaryOrigTokens \in 0..20
    /\ learnedWindow \in 4..Window
    /\ prevLearnedWindow \in 4..Window
    /\ contextTokensStale \in BOOLEAN
    /\ proactiveSkippedDueStale \in BOOLEAN
    /\ cooldownUntil \in 0..24
    /\ fromOverflow \in BOOLEAN
    /\ retriedOverflow \in BOOLEAN
    /\ historyMutated \in BOOLEAN
    /\ agedToolMissed \in BOOLEAN
    /\ outcome \in {"None", "Skipped", "Compacted", "FallbackTrimmed"}
    /\ summaryLlmCalls \in 0..2

Init ==
    /\ phase = "Ready"
    /\ round = 1
    /\ msgs \in {InitMultiToolHistory, InitHeavyHistory, InitShortHistory}
    /\ summaryInput = <<>>
    /\ summaryOrigTokens = 0
    /\ learnedWindow = Window
    /\ prevLearnedWindow = Window
    /\ contextTokensStale = FALSE
    /\ proactiveSkippedDueStale = FALSE
    /\ cooldownUntil = 0
    /\ fromOverflow = FALSE
    /\ retriedOverflow = FALSE
    /\ historyMutated = FALSE
    /\ agedToolMissed = FALSE
    /\ outcome = "None"
    /\ summaryLlmCalls = 0

Tokens == SumSizes(msgs)
EffectiveThresh == IF learnedWindow - 2 < CompactThresh THEN learnedWindow - 2 ELSE CompactThresh

\* Model switch shrinks context window: target recomputes tokens (stale=FALSE);
\* BugMode StaleTokensSuppressProactive sets context_tokens_stale=TRUE without recounting.
ShrinkContextWindow ==
    /\ phase = "Ready"
    /\ learnedWindow > CompactThresh
    /\ prevLearnedWindow' = learnedWindow
    /\ learnedWindow' = learnedWindow - 1
    /\ contextTokensStale' = (BugMode = "StaleTokensSuppressProactive")
    /\ UNCHANGED <<phase, round, msgs, summaryInput, summaryOrigTokens,
                   proactiveSkippedDueStale, cooldownUntil, fromOverflow,
                   retriedOverflow, historyMutated, agedToolMissed, outcome,
                   summaryLlmCalls>>

\* Trigger compaction proactively (>= EffectiveThresh and past cooldown) or reactively on overflow
TriggerCompaction(overflow) ==
    /\ phase = "Ready"
    /\ overflow \in BOOLEAN
    /\ IF overflow
       THEN /\ ~retriedOverflow
            /\ fromOverflow' = TRUE
            /\ retriedOverflow' = TRUE
            /\ prevLearnedWindow' = learnedWindow
            /\ learnedWindow' = IF learnedWindow > 6 THEN learnedWindow - 1 ELSE learnedWindow
            /\ historyMutated' = FALSE
            /\ outcome' = "None"
            /\ summaryLlmCalls' = 0
            /\ summaryInput' = <<>>
            /\ summaryOrigTokens' = 0
            /\ phase' = "Tier1"
            /\ UNCHANGED proactiveSkippedDueStale
       ELSE /\ Tokens >= EffectiveThresh
            /\ (cooldownUntil = 0 \/ Tokens >= cooldownUntil)
            /\ IF contextTokensStale
               THEN \* Bug (mod.rs:588 + compaction.rs:724): stale flag suppresses proactive compaction!
                    /\ proactiveSkippedDueStale' = TRUE
                    /\ phase' = "RoundEnd"
                    /\ UNCHANGED <<fromOverflow, retriedOverflow, prevLearnedWindow,
                                   learnedWindow, historyMutated, outcome,
                                   summaryLlmCalls, summaryInput, summaryOrigTokens>>
               ELSE /\ fromOverflow' = FALSE
                    /\ prevLearnedWindow' = learnedWindow
                    /\ historyMutated' = FALSE
                    /\ outcome' = "None"
                    /\ summaryLlmCalls' = 0
                    /\ summaryInput' = <<>>
                    /\ summaryOrigTokens' = 0
                    /\ phase' = "Tier1"
                    /\ UNCHANGED <<retriedOverflow, learnedWindow, proactiveSkippedDueStale>>
    /\ UNCHANGED <<round, msgs, contextTokensStale, cooldownUntil, agedToolMissed>>

\* Tier 1: aged_tool_offload_pass scans up to agedLimit for aged Tool with size >= 4
RunTier1 ==
    /\ phase = "Tier1"
    /\ LET lim == IF BugMode = "AgedLimitSkipsOldTools"
                  THEN BuggyAgedLimit(msgs)
                  ELSE CorrectAgedLimit(msgs)
           correctLim == CorrectAgedLimit(msgs)
           hasTrueAged == \E i \in 1..correctLim :
                              msgs[i].role = "Tool" /\ msgs[i].size >= 4 /\ ~msgs[i].offloaded
           offloadIdx == {i \in 1..lim :
                              msgs[i].role = "Tool" /\ msgs[i].size >= 4 /\ ~msgs[i].offloaded}
       IN IF offloadIdx /= {}
          THEN LET idx == CHOOSE i \in offloadIdx : TRUE
                   newMsgs == [msgs EXCEPT ![idx] = Msg("Tool", 1, TRUE, FALSE)]
                   newToks == SumSizes(newMsgs)
               IN /\ msgs' = newMsgs
                  /\ historyMutated' = TRUE
                  /\ UNCHANGED agedToolMissed
                  /\ IF newToks < EffectiveThresh
                     THEN /\ outcome' = IF BugMode = "Tier1ReturnsSkipped"
                                        THEN "Skipped"
                                        ELSE "Compacted"
                          /\ phase' = IF fromOverflow THEN "RetryLlm" ELSE "RoundEnd"
                     ELSE /\ outcome' = outcome
                          /\ phase' = "Tier2"
          ELSE /\ agedToolMissed' = (agedToolMissed \/ hasTrueAged)
               /\ phase' = "Tier2"
               /\ UNCHANGED <<msgs, historyMutated, outcome>>
    /\ UNCHANGED <<round, summaryInput, summaryOrigTokens, learnedWindow,
                   prevLearnedWindow, contextTokensStale, proactiveSkippedDueStale,
                   cooldownUntil, fromOverflow, retriedOverflow, summaryLlmCalls>>

\* Tier 2: mask_aged_tool_observations scans up to agedLimit for aged Tool with size >= 3
RunTier2 ==
    /\ phase = "Tier2"
    /\ LET lim == IF BugMode = "AgedLimitSkipsOldTools"
                  THEN BuggyAgedLimit(msgs)
                  ELSE CorrectAgedLimit(msgs)
           maskIdx == {i \in 1..lim :
                           msgs[i].role = "Tool" /\ msgs[i].size >= 3 /\ ~msgs[i].masked}
       IN IF maskIdx /= {}
          THEN LET idx == CHOOSE i \in maskIdx : TRUE
                   newMsgs == [msgs EXCEPT ![idx] = Msg("Tool", 1, msgs[idx].offloaded, TRUE)]
                   newToks == SumSizes(newMsgs)
               IN /\ msgs' = newMsgs
                  /\ historyMutated' = TRUE
                  /\ IF newToks < EffectiveThresh
                     THEN /\ outcome' = IF BugMode = "Tier1ReturnsSkipped"
                                        THEN "Skipped"
                                        ELSE "Compacted"
                          /\ phase' = IF fromOverflow THEN "RetryLlm" ELSE "RoundEnd"
                     ELSE /\ outcome' = outcome
                          /\ phase' = "Tier3Full"
          ELSE /\ phase' = "Tier3Full"
               /\ UNCHANGED <<msgs, historyMutated, outcome>>
    /\ UNCHANGED <<round, summaryInput, summaryOrigTokens, learnedWindow,
                   prevLearnedWindow, contextTokensStale, proactiveSkippedDueStale,
                   cooldownUntil, fromOverflow, retriedOverflow, agedToolMissed,
                   summaryLlmCalls>>

\* Tier 3a: request_compaction_summary on full history
RunTier3Full(succeeds) ==
    /\ phase = "Tier3Full"
    /\ succeeds \in BOOLEAN
    /\ summaryLlmCalls' = summaryLlmCalls + 1
    /\ summaryInput' = msgs
    /\ IF succeeds
       THEN LET tailKeep == IF GroupCount(msgs) <= MinRecentGroups /\ BugMode = "DuplicateSystem"
                            THEN msgs
                            ELSE LastGroup(msgs)
                rebuilt == << Msg("Sys", 1, FALSE, FALSE),
                              Msg("Usr", 1, FALSE, FALSE) >> \o tailKeep
            IN /\ msgs' = rebuilt
               /\ historyMutated' = TRUE
               /\ outcome' = "Compacted"
               /\ phase' = IF fromOverflow THEN "RetryLlm" ELSE "RoundEnd"
       ELSE /\ phase' = "Tier3Shrunk"
            /\ UNCHANGED <<msgs, historyMutated, outcome>>
    /\ UNCHANGED <<round, summaryOrigTokens, learnedWindow, prevLearnedWindow,
                   contextTokensStale, proactiveSkippedDueStale, cooldownUntil,
                   fromOverflow, retriedOverflow, agedToolMissed>>

\* Tier 3b: shrunk retry via cache_aligned_summary_messages
RunTier3Shrunk(succeeds) ==
    /\ phase = "Tier3Shrunk"
    /\ succeeds \in BOOLEAN
    /\ summaryLlmCalls' = summaryLlmCalls + 1
    /\ summaryOrigTokens' = Tokens
    /\ summaryInput' =
        IF BugMode = "CacheAlignedCorruptsPairing" /\ Len(msgs) >= 5
        THEN \* Bug (compaction.rs:541-548): emits AsstEmpty + Tool!
             << Msg("Sys", 1, FALSE, FALSE),
                Msg("Usr", 1, FALSE, FALSE),
                Msg("AsstEmpty", 1, FALSE, FALSE),
                Msg("Tool", 1, TRUE, TRUE) >>
        ELSE IF BugMode = "CacheAlignedBloat"
        THEN \* Bug (compaction.rs:534-553): falls back to re-inserting unshrunk msgs!
             msgs
        ELSE \* Sound shrinking strictly reduces tokens while keeping valid pairing
             IF Len(msgs) >= 5
             THEN << Msg("Sys", 1, FALSE, FALSE),
                     Msg("Usr", 1, FALSE, FALSE),
                     Msg("AsstCall", 1, FALSE, FALSE),
                     Msg("Tool", 1, TRUE, TRUE) >>
             ELSE << Msg("Sys", 1, FALSE, FALSE),
                     Msg("Usr", 2, FALSE, FALSE) >>
    /\ IF succeeds
       THEN LET tailKeep == IF GroupCount(msgs) <= MinRecentGroups /\ BugMode = "DuplicateSystem"
                            THEN msgs
                            ELSE LastGroup(msgs)
                rebuilt == << Msg("Sys", 1, FALSE, FALSE),
                              Msg("Usr", 1, FALSE, FALSE) >> \o tailKeep
            IN /\ msgs' = rebuilt
               /\ historyMutated' = TRUE
               /\ outcome' = "Compacted"
               /\ phase' = IF fromOverflow THEN "RetryLlm" ELSE "RoundEnd"
       ELSE /\ phase' = "Tier4Fallback"
            /\ UNCHANGED <<msgs, historyMutated, outcome>>
    /\ UNCHANGED <<round, learnedWindow, prevLearnedWindow, contextTokensStale,
                   proactiveSkippedDueStale, cooldownUntil, fromOverflow,
                   retriedOverflow, agedToolMissed>>

\* Tier 4: deterministic fallback_trim_messages drops oldest groups / caps bytes
RunTier4Fallback ==
    /\ phase = "Tier4Fallback"
    /\ LET trimmed == IF GroupCount(msgs) > 2
                      THEN << Msg("Sys", 1, FALSE, FALSE) >> \o LastGroup(msgs)
                      ELSE << Msg("Sys", 1, FALSE, FALSE),
                              Msg("Usr", 2, FALSE, FALSE) >>
       IN /\ msgs' = trimmed
          /\ historyMutated' = TRUE
          /\ outcome' = "FallbackTrimmed"
          /\ phase' = IF fromOverflow THEN "RetryLlm" ELSE "RoundEnd"
    /\ UNCHANGED <<round, summaryInput, summaryOrigTokens, learnedWindow,
                   prevLearnedWindow, contextTokensStale, proactiveSkippedDueStale,
                   cooldownUntil, fromOverflow, retriedOverflow, agedToolMissed,
                   summaryLlmCalls>>

\* Overflow handler inspects outcome.did_compact() (turn.rs:429)
ResolveOverflowRetry ==
    /\ phase = "RetryLlm"
    /\ IF outcome \in {"Compacted", "FallbackTrimmed"}
       THEN /\ phase' = "RoundEnd"
            /\ cooldownUntil' = IF Tokens >= EffectiveThresh THEN Tokens + 2 ELSE 0
       ELSE /\ phase' = "Aborted"
            /\ UNCHANGED cooldownUntil
    /\ UNCHANGED <<round, msgs, summaryInput, summaryOrigTokens, learnedWindow,
                   prevLearnedWindow, contextTokensStale, proactiveSkippedDueStale,
                   fromOverflow, retriedOverflow, historyMutated, agedToolMissed,
                   outcome, summaryLlmCalls>>

\* Advance to next round (history grows again, resetting retriedOverflow, respecting cooldown)
AdvanceToNextRound ==
    /\ phase = "RoundEnd"
    /\ IF round < MaxRounds
       THEN /\ round' = round + 1
            /\ retriedOverflow' = FALSE
            /\ cooldownUntil' = IF Tokens >= EffectiveThresh THEN Tokens + 2 ELSE 0
            \* Append a new user/tool round if space allows, growing history past cooldown
            /\ msgs' = IF Len(msgs) <= 7
                       THEN msgs \o << Msg("AsstCall", 1, FALSE, FALSE), Msg("Tool", 4, FALSE, FALSE) >>
                       ELSE msgs
            /\ phase' = "Ready"
       ELSE /\ phase' = "Done"
            /\ UNCHANGED <<round, retriedOverflow, cooldownUntil, msgs>>
    /\ UNCHANGED <<summaryInput, summaryOrigTokens, learnedWindow, prevLearnedWindow,
                   contextTokensStale, proactiveSkippedDueStale, fromOverflow,
                   historyMutated, agedToolMissed, outcome, summaryLlmCalls>>

Quiescent ==
    /\ phase \in {"Done", "Aborted"}
    /\ UNCHANGED vars

Next ==
    \/ ShrinkContextWindow
    \/ \E ov \in BOOLEAN : TriggerCompaction(ov)
    \/ RunTier1
    \/ RunTier2
    \/ \E ok \in BOOLEAN : RunTier3Full(ok)
    \/ \E ok \in BOOLEAN : RunTier3Shrunk(ok)
    \/ RunTier4Fallback
    \/ ResolveOverflowRetry
    \/ AdvanceToNextRound
    \/ Quiescent

Fairness ==
    /\ WF_vars(TriggerCompaction(TRUE) \/ TriggerCompaction(FALSE))
    /\ WF_vars(RunTier1)
    /\ WF_vars(RunTier2)
    /\ WF_vars(RunTier3Full(TRUE) \/ RunTier3Full(FALSE))
    /\ WF_vars(RunTier3Shrunk(TRUE) \/ RunTier3Shrunk(FALSE))
    /\ WF_vars(RunTier4Fallback)
    /\ WF_vars(ResolveOverflowRetry)
    /\ WF_vars(AdvanceToNextRound)

Spec == Init /\ [][Next]_vars /\ Fairness

-----------------------------------------------------------------------------
\* Safety Invariants

\* Primary conversation history always stays valid for OpenAI Chat Completions
HistoryAlwaysValid ==
    ValidHistory(msgs)

\* Messages sent to request_compaction_summary also obey OpenAI tool-call pairing
SummaryInputValid ==
    Len(summaryInput) > 0 => ValidHistory(summaryInput)

\* Shrunk summary input must strictly reduce token count compared to original history
ShrunkSummaryStrictlySmaller ==
    summaryOrigTokens > 0 => SumSizes(summaryInput) < summaryOrigTokens

\* Group-based aged_limit never skips aged offloadable Tool messages
AgedLimitCoversOldTools ==
    ~agedToolMissed

\* Runtime-learned context window only ratchets downward
LearnedWindowMonotonic ==
    learnedWindow <= prevLearnedWindow

\* Summary request issues at most 2 LLM calls (full + shrunk retry)
SummaryCallsBounded ==
    summaryLlmCalls <= 2

\* If compaction mutated history during overflow recovery, turn must NOT abort
OverflowMutationNeverAborts ==
    (fromOverflow /\ historyMutated) => phase /= "Aborted"

\* Shrinking context window never leaves context_tokens_stale blocking proactive compaction
NoStaleProactiveSuppression ==
    ~proactiveSkippedDueStale

\* Liveness Properties

\* Every triggered compaction terminates cleanly without thrashing
CompactionTerminates ==
    [](phase = "Tier1" => <>(phase \in {"RoundEnd", "Aborted", "Done"}))

=============================================================================
