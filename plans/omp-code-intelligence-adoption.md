# Adopt omp code intelligence capabilities

> Created 2026-12-27 from static inspection of both working trees. No runtime evals were run. References prefixed with `harness/` refer to this repository; references prefixed with `omp/` refer to the oh-my-pi repository.

## Goal

Add live semantic feedback and safe code transformation while preserving harness's small built-in tool surface and its existing Tree-sitter/SCIP navigation stack.

Prioritize capabilities that are genuinely absent from harness. Do not port omp's TypeScript/N-API implementation or reproduce its entire tool surface.

## Current baseline

- Harness already provides outlines, exact AST slices, repo maps, definition-name search, definitions, references, implementations, callers/callees, transitive impact, and bundled exploration through `CodeWorkspace`, `h.code.*`, and `harness-code-server` (`harness/crates/harness-code/src/lib.rs:141-265`).
- Harness `check` reports only Tree-sitter `ERROR` and `MISSING` nodes. It does not provide semantic/type diagnostics or hover/type-at-cursor information (`harness/crates/harness-code/src/treesitter/diagnostics.rs:39-55`).
- Harness `search` ranks definition names and its Tree-sitter queries are fixed Defs/Refs/Impls categories. It has no arbitrary AST-pattern search or structural rewrite operation (`harness/crates/harness-code/src/lib.rs:169-183`, `harness/crates/harness-code/src/treesitter/queries.rs:481-520`).
- Harness analyzes blast radius but exposes no semantic rename, file rename, code-action, or guarded edit-apply API (`harness/crates/harness-code/src/lib.rs:226-265`).
- Shadow-Git snapshots provide per-turn undo, not expected-revision checks that prevent a stale edit from being applied (`harness/crates/harness-agent/src/snapshots.rs:3-10`).

## Delivery constraints

- Extend `CodeWorkspace`, `h.code.*`, and `harness-code-server`; do not add built-in LLM tools. This preserves the guardrail in `harness/AGENTS.md:25`.
- Keep Tree-sitter and SCIP as the existing navigation backends. Use LSP for live semantics and as an accuracy/freshness upgrade, not as a wholesale replacement.
- Mark query operations read-only. Give rename, code-action, and apply operations explicit approval and Plan Mode classification.
- A first-class Python method requires a `CodeWorkspace`/DTO implementation, host-IPC dispatch, and a `_CodeNamespace` wrapper. MCP-only additions do not automatically become `h.code.*` methods (`harness/crates/harness-agent/src/tool/harness_api.py:954-1096`).
- If persistent LSP lifecycle does not fit the current on-demand workspace model, use a dedicated MCP server rather than weakening the agent boundary.

## Phase 1 — Live LSP semantic reads

### Scope

Implement read-only LSP-backed operations for:

- Structured file/glob diagnostics, including push/pull diagnostic freshness.
- Hover and type-at-cursor information.
- Server status, capabilities, timeout, cancellation, and crash reporting.
- Document synchronization with `didOpen`/`didChange` and disk reconciliation before semantic queries.

Use LSP-backed definition, type-definition, reference, or implementation queries only where they improve freshness or accuracy over the existing backends. Do not create duplicate navigation APIs merely to mirror omp.

omp exposes the broader operation set in `omp/docs/tools/lsp.md:29-43` and describes document reconciliation and diagnostic handling in `omp/docs/tools/lsp.md:53-73`.

### Proof

- Mock LSP integration tests cover split JSON-RPC frames, initialization failure, server exit, cancellation, and timeouts.
- Diagnostic tests cover push and pull diagnostics, document versions, stale diagnostics, and reconciliation after external file changes.
- Hover tests cover markup variants, empty results, and server failure.
- Add an `evals/code` arm measuring whether the agent adopts live diagnostics/hover and whether they improve task outcomes over the existing Tree-sitter/SCIP baseline.

## Phase 2 — Arbitrary AST-pattern search

### Scope

Add read-only structural search using `ast-grep-core` or an equivalent Rust AST-pattern engine:

- `$NAME`, `$_`, `$$$NAME`, and `$$$` pattern semantics.
- Captured metavariables in results.
- File, directory, and glob scopes with language inference and an explicit language override.
- Gitignore-aware traversal, deterministic ordering, pagination, and parse-warning reporting.
- Initial support for harness's bundled languages; do not port omp's full dynamic-grammar stack in the first slice.

omp's pattern grammar and language behavior are documented in `omp/docs/tools/ast-grep.md:29-55`.

### Proof

- Formatting-independent matches prove that the engine compares AST shape rather than text.
- Capture tests prove repeated metavariables require identical syntax and that captures are returned correctly.
- Parse-failure tests distinguish “no matches” from “the query may be mis-scoped”; parse issues must not be presented as proof of absence.
- Scope tests cover mixed-language trees, explicit language selection, gitignore behavior, pagination, and path traversal refusal.
- Add mock and live `evals/code` cases comparing AST-pattern search with regex/bash search.

## Cross-cutting requirement — Guard every write

Phases 3 and 4 must share one edit-safety contract:

1. Every preview records expected content hashes for every affected file.
2. Apply rejects any stale file before the first write.
3. Every target is preflighted before mutation; overlapping or invalid edits abort the operation.
4. Multi-file application is journaled and rolled back on write failure or cancellation where the filesystem permits it.
5. Multi-server LSP edit conflicts are explicit and fail closed; overlapping edits are never silently discarded.
6. Successful writes return structured semantic diagnostics when a backend is available.
7. Preview is the default. Apply requires a separate, explicitly approved operation and is rejected in Plan Mode.

Adopt the expected-snapshot and conservative stale-recovery ideas from omp hashline, not its complete editing tool or prompt system (`omp/docs/tools/edit.md:55-63`, `omp/docs/tools/edit.md:220-226`).

Do not copy omp `ast_edit` safety checks verbatim. Its documented stale check compares replacement counts rather than replacement payloads, and write-loop failures can leave earlier writes applied (`omp/docs/tools/ast-edit.md:72`, `omp/docs/tools/ast-edit.md:89`, `omp/docs/tools/ast-edit.md:134`). Harness should use byte-for-byte expected-content validation and rollback rather than count-only parity.

## Phase 3 — Previewed semantic transformations

### Scope

Build on Phase 1 to add:

- Symbol rename with `WorkspaceEdit` preview and explicit apply.
- File/directory rename with reference updates, `workspace/willRenameFiles`, and `workspace/didRenameFiles`.
- Code-action listing and explicit application of quick fixes, refactors, and source actions.
- Workspace-edit validation, multi-server conflict handling, filesystem-rename rollback, and post-edit diagnostics.

omp's semantic transformation implementations are in `omp/packages/coding-agent/src/lsp/tool.ts:906-1081` and `omp/packages/coding-agent/src/lsp/tool.ts:1786-2037`.

### Proof

- A stale preview performs zero writes.
- Conflicting multi-server edits perform zero writes and return an actionable conflict.
- Filesystem rename failure rolls back reference edits.
- Approval and Plan Mode tests prove that preview/read operations and mutating apply operations follow different policies.
- Cancellation during apply leaves either the complete intended change or a rolled-back change, never an unreported partial change.
- Post-edit diagnostics are returned when available and backend failure is reported explicitly.

## Phase 4 — Preview-first structural codemods

### Scope

Build on Phase 2 to add structural rewrite rules:

- Multiple `{ pattern, replacement }` rules with capture substitution and node deletion.
- Dry-run preview by default and separate explicit apply.
- Per-file and per-operation limits, overlap detection, and syntax-error skipping.
- The shared write-safety contract above, including all-target preflight and content-hash validation.

omp's rewrite shape and preview flow are documented in `omp/docs/tools/ast-edit.md:29-63`.

### Proof

- Byte-for-byte stale detection rejects changed content even when replacement counts still match.
- Overlap and invalid-range failures perform zero writes.
- Write failure and cancellation exercise rollback and report the final state.
- Files containing syntax-error trees are skipped rather than partially rewritten.
- Eval cases cover repeatable API migrations and compare structural codemods with Python/regex transformations.

## Explicitly deferred

- **DAP debugging.** It addresses runtime state rather than static code intelligence and adds adapter lifecycle, breakpoints, stop events, child sessions, and memory-write risks (`omp/docs/tools/debug.md:29-66`).
- **Model-judged semantic `find`.** It introduces nondeterminism, model cost, and calibration requirements; existing `explore` already covers symbol/call-graph discovery.
- **Automatic structural read folding.** Reconsider only if evals demonstrate context overflow from whole-file reads. Existing `outline`, `show`, repo maps, and budgeted `explore` already reduce context.
- **Duplicate navigation and generic search tools.** Do not re-port definitions, references, implementations, outlines, slices, repo maps, callers/callees, impact, exploration, or generic grep pagination.

## Verification and rollout

- Ship Phases 1 and 2 independently before introducing any mutating capability.
- Run focused crate tests and `./scripts/check.sh` for each implementation phase.
- Extend `evals/code` with deterministic mock-server tiers and live A/B runs. Report run count, spread, adoption, limiters, and whether the work actually ran before claiming improvement.
- Add TLA+ targets and bug witnesses for LSP lifecycle, document-version handling, preview/apply state, cancellation, and rollback. Wire them into the existing specs runner and CI coverage.
- Update user documentation and `CHANGELOG.md` when each capability is implemented; do not mark planned behavior as available in this plan.

## Success criteria

- Semantic diagnostics and hover work without requiring a SCIP index.
- AST-pattern search finds formatting-independent syntax shapes and returns captures with actionable parse warnings.
- Semantic rename/code actions and structural codemods preview by default and perform zero writes on stale input.
- No new built-in LLM tools are introduced and existing Tree-sitter/SCIP navigation remains available.
- Measured evals demonstrate adoption and consumer-visible benefit before any performance or quality improvement is claimed.
