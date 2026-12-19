# Adopt pstack principles into harness

Source: scan of `/Users/nisse/workspace/github/cursor-plugins/pstack/skills` (~60 skills).
Date: 2026-05-31

## Already aligned — keep as-is

- Laziness protocol / subtract-before-add (base prompt)
- Illegal states unrepresentable (base prompt)
- Dead-code ban via the `#[allow(dead_code)]` prohibition
- ASD-STE100 output discipline

## 1. Extend `BASE_PROMPT_BODY` in `src/config/prompt.rs`

Highest leverage, no new code. Add rules:

- [x] **Prove it works:** verify against the real artifact (run it, inspect the diff); "it compiles" and self-reports don't count; INCONCLUSIVE is not a pass.
- [x] **Fix root causes:** trace symptom to the first wrong decision; guards, retries, and clamps that hide invalid state are bug cover-ups; fix the pattern, not the instance.
- [x] **Attack the premise:** after two fixes sharing one premise fail, write the premise down and test it before fix #3.
- [x] **Test behavior, not implementation:** test must fail when behavior breaks, survive when only internals change.
- [x] **Sequence verifiable units:** small units, each green before the next; failing test first, then fix.
- [x] **Redesign from first principles:** when integrating a requirement, reshape the surrounding design as if the requirement existed from the start; propagate through types, docs, examples; deliver incrementally. A change that only adds a branch or a sync-keeper bool is bolt-on. (Tension: whole-design thinking, smallest-diff delivery.)

Candidates to move to AGENTS.md if the base prompt bloats:

- [x] **Never block on the human:** reversible work proceeds, then present; only irreversible actions ask first.
- [x] **Explain the number:** no perf/eval number without run count, spread, limiter, and "did the work even run?"
- [x] **Boundary discipline:** validate and parse at boundaries; trust types inside; keep business logic pure.
- [x] **Separate before serializing:** each actor gets its own state; "we need a lock" is a smell.

## 2. Grow `check-rules.sh`

Encode repeated corrections as checks, not prose (dogfooding encode-lessons-in-structure).

- [ ] Ban new `#[allow(...)]` without reason + expiry date.
- [x] Candidate: ban `unwrap()` outside tests. Covered by the existing unwrap/expect count ratchet (budget 481, currently 480).
- [x] Every new check must be proven to fail on a real past mistake before it stays. The allow ratchet was probed: adding one `#[allow(clippy::all)]` makes it exit 1.

## 3. Add a `verify` project component

Reuse the existing `ComponentRegistry`; no new code.

- [x] AGENTS.md convention: each repo carries a "how to prove a change works" section (build, run, key predicate). Documented under Conventions.

## 4. `--goal` trail contract (stripped show-me-your-work)

- [x] End each headless run with a short trail: per phase — decision, why, evidence (commit SHA or check output), result (`green` / `reverted` / `INCONCLUSIVE` / `open`). Goal prompt instructs the trail; headless mode prints rendered `[trail]` entries at the end of the run.
- [x] Append-only rule: a wrong call gets a new entry; history isn't edited. Prompt states this; the renderer never rewrites earlier entries.

Dropped deliberately: TSV file, log.sh, transcript audit, cross-model review — commits + CHANGELOG already own the trail.

## 5. UNSLOP subset for repo output

A few AGENTS.md bullets for changelogs and commits:

- [x] Name the source; no "not just X but Y"; no abstract metaphor nouns; active voice; one idea per sentence. Added as an AGENTS.md Output style bullet covering commits and changelogs.

## 6. CHANGELOG evidence rule

- [x] Extend the `[#hash]` convention: each entry names the check that proves it (`tests green`, `clippy clean`). AGENTS.md convention updated; `scripts/check.sh` gained a `changelog` stage that fails on uncommitted CHANGELOG edits.

## Not adopting

- The skills/playbooks system (arena, figure-it-out, poteto-mode) — assumes Cursor subagents and multi-model fan-out harness doesn't have.
- Full show-me-your-work machinery — wrong complexity tier; only the reply-shape contract applies.
- no-prose ablation evals, formal-verification skills — overkill for this repo's scale.
