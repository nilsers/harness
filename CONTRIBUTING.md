# Contributing to `harness`

Thanks for contributing! `harness` enforces a strict verification gate so the codebase stays modular, panic-free, and backwards-compatible.

## Quick Setup

Install the repository git hooks (which run the verification gate on commit):

```sh
./scripts/setup-hooks.sh
```

## Verification Gate

Run all checks before submitting a PR:

```sh
./scripts/check.sh
```

You can also run individual stages:

```sh
./scripts/check.sh --stage rules   # architecture & ratchet rules
./scripts/check.sh --stage fmt     # cargo fmt --check
./scripts/check.sh --stage clippy  # cargo clippy --all-targets -- -D warnings
./scripts/check.sh --stage test    # cargo test
./scripts/check.sh --stage deny    # cargo deny check (advisories, licenses, bans, sources)
./scripts/check.sh --stage msrv    # check on pinned MSRV
./scripts/check.sh --stage semver  # cargo +stable semver-checks
```

## Enforced Rules (`scripts/check-rules.sh` & `Cargo.toml`)

- **MSRV pin:** `rust-version = "1.90"` (pinned in `rust-toolchain.toml` and checked in CI).
- **UI isolation:** Modules outside the UI layer (`tui`, `ui`, `markdown`, `theme`, `osc`, `herdr`, `main`, `headless`, `browser`) must not depend on `ratatui` or `crossterm` and must not print to `stdout`/`stderr`.
- **Frozen `ui -> tui` import budget:** `crates/harness-tui/src/ui` imports of `crate::tui` are frozen at the current budget in `scripts/check-rules.sh`. Never raise the budget; lower it when removing coupling. core `theme`, `osc`, and `herdr` may not import the `harness_tui` crate at all.
- **No `#[allow(dead_code)]`:** Remove dead code instead of suppressing warnings. There are no exceptions.
- **Unwrap/expect ratchet:** `unwrap_used` and `expect_used` are denied by clippy in non-test code, and `scripts/check-rules.sh` enforces a ratchet on total `.unwrap()`/`.expect(` occurrences across `src/` (including tests). Prefer `?`, `let ... else`, or explicit assertions instead of `.unwrap()`.
- **`#![forbid(unsafe_code)]`:** Unsafe code is forbidden in the library crate.
- **Two-tool design:** Do not add new built-in LLM tools without prior discussion.

## Commits & Changelog

- Use [Conventional Commits](https://www.conventionalcommits.org/) (`feat(scope): ...`, `fix(ui): ...`, `docs: ...`).
- Follow [Semantic Versioning](https://semver.org/) and [Keep a Changelog](https://keepachangelog.com/). Add user-visible changes under `## [Unreleased]` in `CHANGELOG.md` with the commit reference `[#hash]`.
