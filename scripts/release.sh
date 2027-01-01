#!/usr/bin/env bash
set -euo pipefail

# Release script for harness
# Usage: ./scripts/release.sh <version> [--local-macos]
# Example: ./scripts/release.sh 0.2.0
# Example: ./scripts/release.sh 0.2.0 --local-macos

cd "$(dirname "$0")/.."

VERSION=""
LOCAL_MACOS=false

for arg in "$@"; do
  case "$arg" in
    --local-macos)
      LOCAL_MACOS=true
      ;;
    -h|--help)
      echo "Usage: ./scripts/release.sh <version> [--local-macos]"
      exit 0
      ;;
    -*)
      echo "ERROR: Unknown option: $arg"
      echo "Usage: ./scripts/release.sh <version> [--local-macos]"
      exit 1
      ;;
    *)
      if [ -n "$VERSION" ]; then
        echo "ERROR: Unexpected argument: $arg"
        echo "Usage: ./scripts/release.sh <version> [--local-macos]"
        exit 1
      fi
      VERSION="$arg"
      ;;
  esac
done

if [ -z "$VERSION" ]; then
  echo "ERROR: Missing version."
  echo "Usage: ./scripts/release.sh <version> [--local-macos]"
  exit 1
fi

# Validate semver format
if ! echo "$VERSION" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+$'; then
  echo "ERROR: Version must be semver (e.g. 0.2.0)"
  exit 1
fi

# Ensure working tree is clean
if ! git diff --quiet || ! git diff --cached --quiet; then
  echo "ERROR: Working tree is dirty. Commit or stash changes first."
  exit 1
fi

if [ -n "$(git status --porcelain)" ]; then
  echo "ERROR: Untracked files present. Clean up first."
  exit 1
fi

# Check that a tag for this version does not already exist
if git tag -l "v${VERSION}" | grep -q "v${VERSION}"; then
  echo "ERROR: Tag v${VERSION} already exists."
  exit 1
fi

# Check that [Unreleased] section exists and has at least one entry in CHANGELOG.md
if ! grep -q "^## \[Unreleased\]" CHANGELOG.md; then
  echo "ERROR: No '## [Unreleased]' section found in CHANGELOG.md."
  exit 1
fi

UNRELEASED_BODY=$(awk '/^## \[Unreleased\]/{flag=1; next} /^## \[/{flag=0} flag' CHANGELOG.md)
if ! echo "$UNRELEASED_BODY" | grep -qE '^[[:space:]]*-[[:space:]]+'; then
  echo "ERROR: [Unreleased] section in CHANGELOG.md has no entries."
  exit 1
fi

LAST_TAG=$(git describe --tags --abbrev=0 HEAD 2>/dev/null || echo "")

# Validate any [#hash] commit references in [Unreleased].
# Each hash must be a known commit made after the previous release tag,
# so copy-pasted or stale hashes from older releases are rejected.
for ref in $(echo "$UNRELEASED_BODY" | grep -oE '\[#[0-9a-f]{7,40}\]' | tr -d '[#]' || true); do
  if ! git cat-file -e "${ref}^{commit}" 2>/dev/null; then
    echo "ERROR: CHANGELOG.md references unknown commit hash #$ref."
    exit 1
  fi
  if [ -n "$LAST_TAG" ] && ! git merge-base --is-ancestor "$ref" HEAD 2>/dev/null; then
    echo "ERROR: CHANGELOG.md references commit #$ref which is not an ancestor of HEAD."
    exit 1
  fi
  if [ -n "$LAST_TAG" ] && ! git log "${LAST_TAG}..HEAD" --pretty=format:"%H" | grep -q "^$(git rev-parse "$ref")$"; then
    echo "ERROR: CHANGELOG.md references commit #$ref which predates the last release tag $LAST_TAG."
    exit 1
  fi
done

# Determine semver bump level from commit history since last tag and validate VERSION
if [ -n "$LAST_TAG" ]; then
  BUMP_TYPE=""
  if git log "${LAST_TAG}..HEAD" --pretty=format:"%s" | grep -qE '^(feat|fix)(\([^)]*\))?!:'; then
    BUMP_TYPE="MAJOR"
  elif git log "${LAST_TAG}..HEAD" --pretty=format:"%s" | grep -qE '^feat'; then
    BUMP_TYPE="MINOR"
  elif git log "${LAST_TAG}..HEAD" --pretty=format:"%s" | grep -qE '^fix'; then
    BUMP_TYPE="PATCH"
  fi

  if [ -n "$BUMP_TYPE" ]; then
    echo "Detected bump level: $BUMP_TYPE"
  fi

  LAST_VER="${LAST_TAG#v}"
  IFS='.' read -r OLD_MAJ OLD_MIN OLD_PAT <<< "$LAST_VER"
  IFS='.' read -r NEW_MAJ NEW_MIN NEW_PAT <<< "$VERSION"

  if [ "$NEW_MAJ" -lt "$OLD_MAJ" ] || \
     { [ "$NEW_MAJ" -eq "$OLD_MAJ" ] && [ "$NEW_MIN" -lt "$OLD_MIN" ]; } || \
     { [ "$NEW_MAJ" -eq "$OLD_MAJ" ] && [ "$NEW_MIN" -eq "$OLD_MIN" ] && [ "$NEW_PAT" -le "$OLD_PAT" ]; }; then
    echo "ERROR: Version $VERSION must be greater than last tag $LAST_TAG."
    exit 1
  fi

  if [ "$BUMP_TYPE" = "MAJOR" ] && [ "$NEW_MAJ" -le "$OLD_MAJ" ]; then
    echo "ERROR: Breaking changes detected since $LAST_TAG; expected a MAJOR bump (> $OLD_MAJ.x.x), got $VERSION."
    exit 1
  fi

  if [ "$BUMP_TYPE" = "MINOR" ] && [ "$NEW_MAJ" -eq "$OLD_MAJ" ] && [ "$NEW_MIN" -le "$OLD_MIN" ]; then
    echo "ERROR: New features (feat) detected since $LAST_TAG; expected at least a MINOR bump (> $OLD_MAJ.$OLD_MIN.x), got $VERSION."
    exit 1
  fi
fi

# SCIP code intelligence eval gate
if [ ! -x target/release/harness ]; then
  echo "Building release binary for SCIP eval..."
  cargo build --release
fi
if ! python3 evals/scip/run.py --harness ./target/release/harness --report /tmp/scip-eval-report.json; then
  echo "ERROR: SCIP eval failed. See output above; report at /tmp/scip-eval-report.json."
  exit 1
fi
echo "SCIP eval passed."

echo "=== Release $VERSION ==="
echo ""

# Update CHANGELOG.md — move [Unreleased] to versioned section
TODAY=$(date +%Y-%m-%d)
sed -i.bak "s/\[Unreleased\]/[$VERSION] – $TODAY/" CHANGELOG.md
rm CHANGELOG.md.bak

# Bump version in workspace manifests and sync Cargo.lock
for manifest in crates/harness/Cargo.toml crates/harness-agent/Cargo.toml crates/harness-code/Cargo.toml crates/harness-mcp/Cargo.toml crates/harness-providers/Cargo.toml crates/harness-server/Cargo.toml crates/harness-tui/Cargo.toml; do
  MANIFEST="$manifest" VERSION="$VERSION" python3 - <<'PY'
import os
import re
from pathlib import Path

path = Path(os.environ["MANIFEST"])
version = os.environ["VERSION"]
text = path.read_text()
updated, count = re.subn(
    r'(?m)^(version = ")[^"]*(")$',
    lambda match: match.group(1) + version + match.group(2),
    text,
    count=1,
)
if count != 1:
    raise SystemExit(f"Expected one package version in {path}")
path.write_text(updated)
PY
done

sed -i.bak "/harness_code =/s/version = \"[^\"]*\"/version = \"$VERSION\"/" crates/harness-agent/Cargo.toml
rm crates/harness-agent/Cargo.toml.bak
sed -i.bak "/harness_agent =/s/version = \"[^\"]*\"/version = \"$VERSION\"/" crates/harness-tui/Cargo.toml
rm crates/harness-tui/Cargo.toml.bak
sed -i.bak "/harness_agent =/s/version = \"[^\"]*\"/version = \"$VERSION\"/" crates/harness-server/Cargo.toml
rm crates/harness-server/Cargo.toml.bak
sed -i.bak "/harness_server =/s/version = \"[^\"]*\"/version = \"$VERSION\"/" crates/harness/Cargo.toml
rm crates/harness/Cargo.toml.bak
cargo update -w --offline >/dev/null 2>&1 || cargo check --quiet

# Stage changes
git add CHANGELOG.md crates/harness/Cargo.toml crates/harness-agent/Cargo.toml crates/harness-code/Cargo.toml crates/harness-mcp/Cargo.toml crates/harness-providers/Cargo.toml crates/harness-server/Cargo.toml crates/harness-tui/Cargo.toml Cargo.lock

# Commit
git commit -m "chore: release v${VERSION}"

# Push and tag
git push origin main
git tag -a "v${VERSION}" -m "Release v${VERSION}"
git push origin "v${VERSION}"

if [ "$LOCAL_MACOS" = true ]; then
  echo "Building and uploading macOS release locally for v${VERSION}..."
  ./scripts/upload-macos-release.sh "$VERSION"
else
  # Trigger the Release workflow automatically
  echo "Triggering Actions → Release workflow for v${VERSION}..."
  if gh workflow run "Release" --ref "v${VERSION}" -f "version=${VERSION}" 2>&1; then
    echo "Release workflow triggered successfully."
  else
    echo "WARNING: Failed to trigger the Release workflow automatically."
    echo "  Please trigger it manually: gh workflow run Release --ref v${VERSION} -f version=${VERSION}"
    echo "  Or build and upload locally: ./scripts/upload-macos-release.sh ${VERSION}"
  fi
fi

echo ""
echo "=== Release v${VERSION} pushed ==="
echo ""
echo "Next steps:"
echo "  1. (Optional) Publish to crates.io: cargo publish"
