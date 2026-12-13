#!/usr/bin/env bash
set -euo pipefail

# Enforces machine-checkable rules from AGENTS.md.
# Runs in both hooks/pre-commit and .github/workflows/ci.yml.

FAILED=0

search_pattern() {
  local pattern="$1"
  shift
  if command -v rg >/dev/null 2>&1; then
    rg -n "$pattern" "$@"
  else
    grep -rnE "$pattern" "$@"
  fi
}

echo "check-rules: verifying core modules are independent of ratatui/crossterm ..."
if search_pattern '\b(ratatui|crossterm)\b' src/agent src/llm src/tool src/goal.rs src/upgrade.rs; then
  echo "ERROR: Core modules (agent, llm, tool, goal, upgrade) must not depend on ratatui or crossterm."
  FAILED=1
fi

echo "check-rules: verifying no #[allow(dead_code)] suppressions ..."
if command -v rg >/dev/null 2>&1; then
  if rg -n '#\[(allow|expect)\([^)]*dead_code' src/ --glob '!src/agent/mod.rs'; then
    echo "ERROR: Remove dead code instead of suppressing with #[allow(dead_code)]."
    FAILED=1
  fi
else
  if grep -rnE '#\[(allow|expect)\([^)]*dead_code' src/ --exclude='mod.rs'; then
    echo "ERROR: Remove dead code instead of suppressing with #[allow(dead_code)]."
    FAILED=1
  fi
fi

if [ "$FAILED" -ne 0 ]; then
  exit 1
fi

echo "check-rules: all rules passed."
