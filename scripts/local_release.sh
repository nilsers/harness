#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."

cargo build --release
mkdir -p "$HOME/.local/bin"
cp target/release/harness "$HOME/.local/bin/harness.tmp"
chmod +x "$HOME/.local/bin/harness.tmp"
mv "$HOME/.local/bin/harness.tmp" "$HOME/.local/bin/harness"
echo "Installed harness to $HOME/.local/bin/harness"
