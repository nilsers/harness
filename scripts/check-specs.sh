#!/usr/bin/env bash
set -euo pipefail

# Exhaustively model-check all Harness TLA+ specifications and bug-witness configs with TLC.
#
# Usage:
#   ./scripts/check-specs.sh                      # check all target specs + bug witnesses
#   ./scripts/check-specs.sh --targets-only       # check only sound target specs
#   ./scripts/check-specs.sh --witnesses-only     # check only bug-witness configs
#   TLA2TOOLS_JAR=/path/to/tla2tools.jar ./scripts/check-specs.sh
#   ./scripts/check-specs.sh --download           # download tla2tools.jar to cache if missing

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$REPO_ROOT"

MODE="all"
AUTO_DOWNLOAD=0
for arg in "$@"; do
  case "$arg" in
    --targets-only) MODE="targets" ;;
    --witnesses-only) MODE="witnesses" ;;
    --download) AUTO_DOWNLOAD=1 ;;
    -h|--help)
      sed -n '3,11p' "$0"
      exit 0
      ;;
    *)
      echo "check-specs: unknown option '$arg'" >&2
      exit 2
      ;;
  esac
done

CACHE_JAR="${XDG_CACHE_HOME:-$HOME/.cache}/tlaplus/tla2tools.jar"

resolve_tlc_cmd() {
  if [ -n "${TLA2TOOLS_JAR:-}" ] && [ -f "$TLA2TOOLS_JAR" ]; then
    TLC_CMD=(java -XX:+UseParallelGC -cp "$TLA2TOOLS_JAR" tlc2.TLC)
    return 0
  fi
  if command -v tlc >/dev/null 2>&1; then
    TLC_CMD=(tlc)
    return 0
  fi
  if [ -f "$CACHE_JAR" ]; then
    TLC_CMD=(java -XX:+UseParallelGC -cp "$CACHE_JAR" tlc2.TLC)
    return 0
  fi
  if [ "$AUTO_DOWNLOAD" -eq 1 ]; then
    mkdir -p "$(dirname "$CACHE_JAR")"
    echo "check-specs: downloading tla2tools.jar to $CACHE_JAR ..."
    curl -fSL -o "$CACHE_JAR" "https://github.com/tlaplus/tlaplus/releases/latest/download/tla2tools.jar"
    TLC_CMD=(java -XX:+UseParallelGC -cp "$CACHE_JAR" tlc2.TLC)
    return 0
  fi
  echo "check-specs: TLC not found. Set TLA2TOOLS_JAR, install 'tlc', or run with --download." >&2
  exit 1
}

resolve_tlc_cmd

TMPWORK="$(mktemp -d)"
trap 'rm -rf "$TMPWORK"' EXIT

# Copy specs into isolated temp dir so TLC never writes *_TTrace_* or states/ into the repo.
mkdir -p "$TMPWORK/specs/witnesses"
cp specs/*.tla specs/*.cfg "$TMPWORK/specs/"
if compgen -G "specs/witnesses/*.cfg" >/dev/null; then
  cp specs/witnesses/*.cfg "$TMPWORK/specs/witnesses/"
fi

FAILURES=0
TARGET_COUNT=0
WITNESS_COUNT=0

# Render a spec cfg for the isolated workspace. Writes the original file plus
# an explicit CHECK_DEADLOCK TRUE so deadlock detection does not depend on
# TLC's default (the -deadlock CLI flag disables it, and cfg entries are
# ignored when it is present).
prepare_cfg() {
  local src="$1" dest="$2"
  cp "$src" "$dest"
  if ! grep -q '^CHECK_DEADLOCK' "$dest"; then
    printf '\nCHECK_DEADLOCK TRUE\n' >> "$dest"
  fi
}

# Report a target run that TLC accepted but whose output still contains a
# deadlock error. TLC exits non-zero on deadlock today, so this only fires if
# a future TLC version reports one without failing; the check makes the
# "no deadlocks" gate independent of that exit-code behavior.
report_deadlock() {
  local base="$1" out_file="$2"
  if grep -q '^Error: Deadlock' "$out_file"; then
    echo "  FAIL  ${base} (deadlock reached)" >&2
    grep -E '^Error: Deadlock' "$out_file" | head -n 3 >&2 || true
    FAILURES=$((FAILURES + 1))
    return 1
  fi
  return 0
}

if [ "$MODE" = "all" ] || [ "$MODE" = "targets" ]; then
  echo "=== Target TLA+ Specifications (0 errors, no deadlocks, action non-vacuity) ==="
  for cfg in specs/*.cfg; do
    [ -e "$cfg" ] || continue
    base="$(basename "$cfg" .cfg)"
    tla_tmp="$TMPWORK/specs/${base}.tla"
    cfg_tmp="$TMPWORK/specs/${base}.cfg"
    prepare_cfg "$cfg" "$cfg_tmp"
    TARGET_COUNT=$((TARGET_COUNT + 1))
    out_file="$TMPWORK/${base}.out"
    if (cd "$TMPWORK/specs" && "${TLC_CMD[@]}" -workers auto -cleanup -noGenerateSpecTE -coverage 1 -metadir "$TMPWORK/meta_${base}" -config "$cfg_tmp" "$tla_tmp") >"$out_file" 2>&1; then
      if ! report_deadlock "$base" "$out_file"; then
        continue
      fi
      stats="$(grep -E '^[0-9]+ states generated' "$out_file" | tail -n 1 || true)"
      depth="$(grep -E '^The depth of the complete state graph search is' "$out_file" | tail -n 1 | awk '{print $NF}' | tr -d '.' || true)"
      # Check top-level Next actions for 0-hit dead code (excluding explicitly marked BugOnly* helpers if any).
      zero_actions="$(awk '
        /^The coverage statistics at/ { in_cov=1; next }
        /^End of statistics\./ { in_cov=0; next }
        in_cov && /^<[A-Za-z0-9_]+ line / && /: 0(:0)?$/ { print }
      ' "$out_file" || true)"
      if [ -n "$zero_actions" ]; then
        echo "  FAIL  ${base} (dead action with 0 hits under BugMode=\"None\")" >&2
        echo "$zero_actions" >&2
        FAILURES=$((FAILURES + 1))
      else
        echo "  PASS  ${base} (${stats:-ok}; depth=${depth:-?})"
      fi
    else
      echo "  FAIL  ${base}" >&2
      grep -E "^Error:|violated|Deadlock|Lexical|Parse error" "$out_file" | head -n 12 >&2 || tail -n 20 "$out_file" >&2
      FAILURES=$((FAILURES + 1))
    fi
  done
fi

if [ "$MODE" = "all" ] || [ "$MODE" = "witnesses" ]; then
  echo "=== Bug-Witness Configs (must reproduce exact EXPECTED_VIOLATION, never TypeOK) ==="
  for cfg in specs/witnesses/*.cfg; do
    [ -e "$cfg" ] || continue
    base="$(basename "$cfg" .cfg)"
    spec="${base%%_*}"
    tla_tmp="$TMPWORK/specs/${spec}.tla"
    cfg_tmp="$TMPWORK/specs/witnesses/${base}.cfg"
    prepare_cfg "$cfg" "$cfg_tmp"
    WITNESS_COUNT=$((WITNESS_COUNT + 1))
    out_file="$TMPWORK/witness_${base}.out"

    expected="$(sed -n 's/^\\\* EXPECTED_VIOLATION:[[:space:]]*//p' "$cfg" | head -n 1 | tr -d '\r')"
    if [ -z "$expected" ]; then
      echo "  FAIL  ${base} (missing '\\* EXPECTED_VIOLATION: ...' directive in ${cfg})" >&2
      FAILURES=$((FAILURES + 1))
      continue
    fi

    if (cd "$TMPWORK/specs" && "${TLC_CMD[@]}" -workers auto -cleanup -noGenerateSpecTE -metadir "$TMPWORK/meta_w_${base}" -config "$cfg_tmp" "$tla_tmp") >"$out_file" 2>&1; then
      echo "  FAIL  ${base} (expected '${expected}', but TLC found NO error!)" >&2
      FAILURES=$((FAILURES + 1))
    else
      if grep -q '^Error: Deadlock' "$out_file"; then
        echo "  FAIL  ${base} (deadlock reached instead of '${expected}')" >&2
        grep -E '^Error: Deadlock' "$out_file" | head -n 3 >&2 || true
        FAILURES=$((FAILURES + 1))
      else
        violation="$(grep -E '^Error: (Invariant|Temporal property)' "$out_file" | head -n 1 || true)"
        if echo "$violation" | grep -q "Invariant TypeOK is violated"; then
          echo "  FAIL  ${base} (violated TypeOK instead of '${expected}'!)" >&2
          FAILURES=$((FAILURES + 1))
        elif [ -n "$violation" ] && echo "$violation" | grep -Fq "$expected"; then
          echo "  PASS  ${base} -> ${violation}"
        else
          echo "  FAIL  ${base} (expected '${expected}', got: ${violation:-non-property error})" >&2
          grep -E "^Error:|Lexical|Parse error" "$out_file" | head -n 10 >&2 || tail -n 20 "$out_file" >&2
          FAILURES=$((FAILURES + 1))
        fi
      fi
    fi
  done
fi

# Verify no stray TTrace files were written to specs/
if compgen -G "specs/*_TTrace_*" >/dev/null; then
  echo "check-specs: ERROR: stray *_TTrace_* files detected in specs/" >&2
  FAILURES=$((FAILURES + 1))
fi

echo "check-specs: targets=${TARGET_COUNT}, witnesses=${WITNESS_COUNT}, failures=${FAILURES}"
if [ "$FAILURES" -ne 0 ]; then
  exit 1
fi
