#!/usr/bin/env bash
set -euo pipefail

# Full verification gate: fmt, clippy, tests, repo rules, and semver checks.
# Run before finishing any change. CI and git hooks call this script too.
#
# Usage:
#   ./scripts/check.sh              # all stages
#   ./scripts/check.sh --stage X    # one stage: rules | fmt | clippy | test | semver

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
    semver)
      if cargo metadata --no-deps --format-version 1 | grep -q '"lib"'; then
        cargo semver-checks
      else
        echo "check: no library target; semver-checks not applicable (binary-only crate)."
      fi
      ;;
    "")     run_stage rules; run_stage fmt; run_stage clippy; run_stage test; run_stage semver ;;
    *)      echo "check: unknown stage '$1' (expected rules, fmt, clippy, test, semver)"; exit 2 ;;
  esac
}

run_stage "$stage"

echo "check: all checks passed."
