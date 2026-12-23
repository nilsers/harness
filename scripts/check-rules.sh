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

CORE="crates/harness-agent/src"
TUI="crates/harness-tui/src"

echo "check-rules: verifying harness-agent is independent of ratatui/crossterm ..."
if search_pattern '\b(ratatui|crossterm)\b' "$CORE"; then
  echo "ERROR: harness-agent must not depend on ratatui or crossterm. The TUI layer owns the terminal."
  FAILED=1
fi

echo "check-rules: verifying harness-agent does not print to stdout/stderr ..."
if search_pattern '\b(println!|print!|eprintln!|eprint!)' "$CORE" \
  --glob '!**/headless/**' --glob '!**/tests.rs' --glob '!tests.rs' --glob '!lib.rs'; then
  echo "ERROR: Non-UI modules in harness-agent must not print to stdout/stderr. The TUI owns the terminal."
  FAILED=1
fi

echo "check-rules: verifying core theme/osc/herdr stay independent of the tui layer ..."
if search_pattern '\bcrate::tui\b|harness_tui' "$CORE/theme.rs" "$CORE/osc.rs" "$CORE/herdr"; then
  echo "ERROR: Core theme/osc/herdr must not import the tui crate. Core stays frontend-independent."
  FAILED=1
fi

echo "check-rules: verifying ui does not grow new crate::tui imports (freeze ratchet) ..."
# ui depends on tui state types today; this ratchet freezes that coupling so
# no NEW crate::tui import can be added to the ui layer. Lower the budget when
# removing coupling; never raise it.
UI_TUI_BUDGET=0
UI_TUI_COUNT=$( (rg -n '\bcrate::tui\b' "$TUI/ui" 2>/dev/null || true) | wc -l | tr -d ' ' )
if [ "$UI_TUI_COUNT" -gt "$UI_TUI_BUDGET" ]; then
  echo "ERROR: ui crate::tui import count $UI_TUI_COUNT exceeds frozen budget $UI_TUI_BUDGET. Do not add new ui -> tui coupling."
  FAILED=1
else
  echo "check-rules: ui -> tui import count $UI_TUI_COUNT / frozen budget $UI_TUI_BUDGET."
fi

echo "check-rules: verifying no #[allow(dead_code)] suppressions ..."
if command -v rg >/dev/null 2>&1; then
  if rg -n '#\[(allow|expect)\([^)]*dead_code' crates/; then
    echo "ERROR: Remove dead code instead of suppressing with #[allow(dead_code)]."
    FAILED=1
  fi
else
  if grep -rnE '#\[(allow|expect)\([^)]*dead_code' crates/; then
    echo "ERROR: Remove dead code instead of suppressing with #[allow(dead_code)]."
    FAILED=1
  fi
fi

echo "check-rules: verifying unwrap/expect ratchet ..."
UNWRAP_BUDGET=502
UNWRAP_COUNT=$(rg -c '\.unwrap\(\)|\.expect\(' crates -g '*.rs' 2>/dev/null | awk -F: '{s+=$2} END {print s+0}')
if [ "$UNWRAP_COUNT" -gt "$UNWRAP_BUDGET" ]; then
  echo "ERROR: unwrap/expect count $UNWRAP_COUNT exceeds budget $UNWRAP_BUDGET. Reduce panicking call sites (or lower the budget after replacing them with error handling)."
  FAILED=1
else
  echo "check-rules: unwrap/expect count $UNWRAP_COUNT / budget $UNWRAP_BUDGET."
fi

echo "check-rules: verifying no new #[allow(...)] suppressions (frozen ratchet) ..."
# Existing suppressions are grandfathered; the ratchet fails on any NEW one so
# each addition forces a conversation first. Remove or justify before adding.
ALLOW_BUDGET=17
ALLOW_COUNT=$(rg -n '#\[(allow|expect)\(' crates --type rust 2>/dev/null | wc -l | tr -d ' ')
if [ "$ALLOW_COUNT" -gt "$ALLOW_BUDGET" ]; then
  echo "ERROR: #[allow/expect] count $ALLOW_COUNT exceeds frozen budget $ALLOW_BUDGET. Do not add new suppressions; remove or justify existing ones first."
  FAILED=1
else
  echo "check-rules: #[allow/expect] count $ALLOW_COUNT / frozen budget $ALLOW_BUDGET."
fi

if [ "$FAILED" -ne 0 ]; then
  exit 1
fi

echo "check-rules: all rules passed."
