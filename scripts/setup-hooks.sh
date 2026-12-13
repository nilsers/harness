#!/usr/bin/env bash
set -euo pipefail

git config core.hooksPath hooks
chmod +x hooks/* scripts/*
echo "Git hooks configured to use ./hooks (core.hooksPath=hooks)."
