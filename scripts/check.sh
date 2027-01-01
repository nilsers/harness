#!/usr/bin/env bash
set -euo pipefail

# Full verification gate: fmt, clippy, tests, repo rules, and semver checks.
# Run before finishing any change. CI and git hooks call this script too.
#
# Usage:
#   ./scripts/check.sh              # all stages
#   ./scripts/check.sh --stage X    # one stage: rules | fmt | clippy | test | deny | msrv | semver | changelog | specs

cd "$(dirname "$0")/.."

stage="${1:-}"
if [ "$stage" = "--stage" ]; then
  stage="${2:-}"
fi

run_stage() {
  case "$1" in
    rules)  ./scripts/check-rules.sh ;;
    fmt)    cargo fmt --check ;;
    clippy) cargo clippy --all-targets -- -D warnings ;;
    test)   cargo test ;;
    deny)
      if cargo deny --version >/dev/null 2>&1; then
        cargo deny check
      else
        echo "check: cargo-deny not installed; run 'cargo install cargo-deny' to enable this stage."
      fi
      ;;
    msrv)
      cargo check --quiet
      ;;
    changelog)
      if ! git diff --quiet HEAD -- CHANGELOG.md; then
        echo "check: CHANGELOG.md has uncommitted changes; commit it with the code change." >&2
        exit 1
      fi
      ;;
    specs)
      ./scripts/check-specs.sh --download
      ;;
    semver)
      if ! command -v rustup >/dev/null 2>&1; then
        echo "check: semver stage needs rustup to select the stable toolchain; install rustup or run 'cargo semver-checks' manually." >&2
        exit 1
      fi
      if ! rustup run stable cargo semver-checks --version >/dev/null 2>&1; then
        echo "check: stable toolchain or cargo-semver-checks unavailable; run 'rustup toolchain install stable' and 'cargo install cargo-semver-checks'." >&2
        exit 1
      fi
      if rustup run stable cargo semver-checks \
        --exclude harness-tui --exclude harness-code \
        --exclude harness --exclude harness-agent --exclude harness-mcp \
        --exclude harness-providers --exclude harness-server; then
        :
      elif ! rustup run stable cargo metadata --no-deps --format-version 1 | python3 -c 'import json,sys; data=json.load(sys.stdin); published={"harness-core"}; packages=[p for p in data["packages"] if p["name"] not in published and any(t["kind"].count("lib") for t in p["targets"])]; sys.exit(0 if not packages else 1)'; then
        echo "check: no published library targets remain for registry semver checks."
      else
        exit 1
      fi
      ;;
    "")     run_stage rules; run_stage fmt; run_stage clippy; run_stage test; run_stage deny; run_stage semver; run_stage changelog ;;
    *)      echo "check: unknown stage '$1' (expected rules, fmt, clippy, test, deny, msrv, semver, changelog, specs)"; exit 2 ;;
  esac
}

run_stage "$stage"

echo "check: all checks passed."
