# AI Engineering Decision Log

## Status

Proposed

## Purpose

Create a shared, append-only audit trail for the AI and human reviewers. The log captures taste and design judgments that were not explicitly specified in the user's prompt, including the alternatives considered and the reasons for choosing one option over another.

The AI can consult the log when planning or resuming work to avoid repeating rejected approaches or contradicting earlier decisions. A human can use it to review assumptions, challenge trade-offs, and overrule decisions.

## Scope

### In scope

- Material decisions affecting behavior, architecture, user experience, security, compatibility, or maintainability.
- Taste decisions such as naming, API shape, interaction design, and presentation when the prompt does not prescribe them.
- Alternatives considered, including their relevant trade-offs.
- Assumptions, risks, reversibility, approval requirements, and subsequent outcomes.

### Out of scope

- Private chain-of-thought or a transcript of the model's internal reasoning.
- Secrets, credentials, API keys, tokens, or other sensitive values.
- Routine syntax, formatting, and implementation details that do not represent a meaningful judgment call.
- A duplicate of every ordinary tool call; existing tool and session logs remain the record for routine actions.
- Rationalizations invented after the fact. Entries must be recorded when the decision is made.

## Required behavior

1. While implementing, maintain a running log of material taste and design decisions not specified in the prompt.
2. Record each decision when it is encountered, including the context that made the decision necessary.
3. Record the chosen option and genuine alternatives considered. Explain the relevant trade-offs rather than only stating a preference.
4. Record assumptions, risks, whether the decision is reversible, and whether human approval is required.
5. Append outcomes, corrections, and superseding decisions as new entries. Do not rewrite history.
6. Before planning or resuming related work, consult relevant prior entries.
7. At the end of the implementation, output the complete judgment-call log and clearly flag decisions that need human approval.

## Entry fields

Each entry must contain enough information to audit the decision without requiring the reviewer to reconstruct the conversation.

| Field | Requirement |
| --- | --- |
| ID | Stable identifier unique within the session or task. |
| Context | The situation or requirement that prompted the decision. |
| Decision | The option selected and a short description of what will be done. |
| Alternatives | Genuine options considered, with relevant advantages and disadvantages. |
| Rationale | Concise evidence-based explanation for the selection and its trade-offs. |
| Assumptions and risks | Unknowns, dependencies, failure modes, or security/privacy concerns. |
| Reversibility | Whether the decision is reversible, costly to reverse, or effectively irreversible. |
| Approval | Whether the decision is autonomous, pending human approval, approved, or rejected. |
| Related actions | Links to relevant tasks, files, tool actions, or commits where available. |
| Outcome | Pending, implemented, verified, failed, reverted, or superseded; append updates as new entries. |

The storage format is an implementation choice. The format must preserve append-only history and allow entries to be associated with a session, task, and related actions.

## End-of-task report

The final report must list every material unprompted decision made during the work. For each decision, include:

- the chosen option;
- the alternatives considered;
- the rationale and trade-offs;
- assumptions or risks; and
- any approval or follow-up required from the human.

Routine implementation details may be omitted. The report must not claim that an option was considered if it was not actually evaluated.

## Prompt-ready rule

> While implementing, keep a running log of taste and design decisions that were not specified in my prompt. For each decision, record the context, chosen option, genuine alternatives considered, rationale and trade-offs, assumptions or risks, and whether the choice is reversible. Focus on choices affecting behavior, architecture, UX, security, compatibility, or maintainability; omit routine formatting details and secrets. At the end, output the complete log and flag any decision that needs my approval.

## Acceptance criteria

- A material decision not covered by the prompt produces an entry at decision time.
- Every entry identifies the chosen option and the alternatives actually considered.
- The final report contains all such entries and flags decisions requiring human approval.
- Outcomes and corrections preserve the original entry through append-only updates.
- The log contains no secrets, private chain-of-thought, or routine tool-call duplication.
- Relevant prior decisions are available to the AI when planning or resuming work.
