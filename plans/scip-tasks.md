# Task Index: Unified Code Intelligence (Tree-sitter + SCIP)

Parent plan: [`plans/scip.md`](scip.md)  
Status: ready  
Created: 2026-12-17

## Global Guardrails (Apply to Every Phase)

- **No dead code:** Never add `#[allow(dead_code)]` or leave unreachable private helpers between commits.
- **Zero `.unwrap()` / `.expect()`:** Respect the `UNWRAP_BUDGET` ratchet in `scripts/check-rules.sh` across both production and test code.
- **UI & stdout isolation:** Modules under `src/code/` must never import `ratatui`/`crossterm` and must never print to stdout/stderr.
- **Frozen `ui -> tui` budget:** Never add new `crate::tui` imports inside `src/ui/` (`<= 31`).
- **Memory & UTF-8 safety:** Keep `#![forbid(unsafe_code)]` in `src/lib.rs` and slice strings only at valid UTF-8 character boundaries.
- **Two-tool design:** Do not add new built-in LLM tool schemas; expose capabilities through `harness code` (`bash`) and `h.code` (`execute_code`).
- **Phase Gate:** Finish every phase by running `./scripts/check.sh` (`rules`, `fmt`, `clippy`, `test`, `deny`, `msrv`, `semver`) and committing with the phase's Conventional Commit message.

---

## Per-Phase Task Files

| Phase | File | Tasks | Commit | Status |
|---|---|---|---|---|
| Phase 1 | [`scip/phase-1-treesitter-core.md`](scip/phase-1-treesitter-core.md) | `T1.1`–`T1.5` | `feat(code): add Tree-sitter core for file outlines, symbol slicing, and syntax checks` | `[ ]` |
| Phase 2 | [`scip/phase-2-treesitter-workspace.md`](scip/phase-2-treesitter-workspace.md) | `T2.1`–`T2.4` | `feat(code): add Tree-sitter repo map and workspace-wide structural queries` | `[ ]` |
| Phase 3 | [`scip/phase-3-code-cli-plan-mode.md`](scip/phase-3-code-cli-plan-mode.md) | `T3.1`–`T3.4` | `feat(cli): add harness code subcommands and Plan Mode read-only allowlist` | `[ ]` |
| Phase 4 | [`scip/phase-4-scip-decoder-query.md`](scip/phase-4-scip-decoder-query.md) | `T4.1`–`T4.5` | `feat(code): add pure-Rust SCIP wire decoder and multi-index query engine` | `[ ]` |
| Phase 5 | [`scip/phase-5-unified-routing-prompt.md`](scip/phase-5-unified-routing-prompt.md) | `T5.1`–`T5.4` | `feat(code): unify SCIP and Tree-sitter tiered routing and prompt guidance` | `[ ]` |
| Phase 6 | [`scip/phase-6-scip-indexer.md`](scip/phase-6-scip-indexer.md) | `T6.1`–`T6.4` | `feat(code): add pluggable language-agnostic SCIP indexer runner` | `[ ]` |
| Phase 7 | [`scip/phase-7-python-tui-auto-index.md`](scip/phase-7-python-tui-auto-index.md) | `T7.1`–`T7.4` | `feat(tui): add /code slash command, h.code Python API, and opt-in SCIP auto-index` | `[ ]` |
| Phase 8 | [`scip/phase-8-sidecar-cache-docs.md`](scip/phase-8-sidecar-cache-docs.md) | `T8.1`–`T8.3` | `perf(code): add SCIP sidecar binary cache and code intelligence docs` | `[ ]` |
