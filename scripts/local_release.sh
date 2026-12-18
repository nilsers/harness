#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."

cargo build --release

# SCIP code intelligence eval gate
if ! python3 evals/scip/run.py --harness ./target/release/harness --report /tmp/scip-eval-report.json; then
  echo "ERROR: SCIP eval failed. See output above; report at /tmp/scip-eval-report.json."
  exit 1
fi
echo "SCIP eval passed."

mkdir -p "$HOME/.local/bin"
cp target/release/harness "$HOME/.local/bin/harness.tmp"
chmod +x "$HOME/.local/bin/harness.tmp"
mv "$HOME/.local/bin/harness.tmp" "$HOME/.local/bin/harness"
echo "Installed harness to $HOME/.local/bin/harness"
