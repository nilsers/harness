#!/usr/bin/env bash
set -euo pipefail

# Release script for harness
# Usage: ./release.sh <version>
# Example: ./release.sh 0.2.0

VERSION="$1"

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

# Check that [Unreleased] section exists in CHANGELOG.md
if ! grep -q "\[Unreleased\]" CHANGELOG.md; then
  echo "ERROR: No [Unreleased] section found in CHANGELOG.md."
  exit 1
fi

# Determine semver bump level from commit history since last tag
LAST_TAG=$(git describe --tags --abbrev=0 HEAD 2>/dev/null || echo "")
if [ -n "$LAST_TAG" ]; then
  BUMP_TYPE=""
  # Check for breaking changes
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
fi

echo "=== Release $VERSION ==="
echo ""

# Update CHANGELOG.md — move [Unreleased] to versioned section
TODAY=$(date +%Y-%m-%d)
sed -i.bak "s/\[Unreleased\]/[$VERSION] – $TODAY/" CHANGELOG.md
rm CHANGELOG.md.bak

# Bump version in Cargo.toml
sed -i.bak "s/^version = \".*\"/version = \"$VERSION\"/" Cargo.toml
rm Cargo.toml.bak

# Stage changes
git add CHANGELOG.md Cargo.toml

# Commit
git commit -m "chore: release v${VERSION}"

# Push and tag
git push origin main
git tag -a "v${VERSION}" -m "Release v${VERSION}"
git push origin "v${VERSION}"

echo ""
echo "=== Release v${VERSION} pushed ==="
echo ""
echo "Next steps:"
echo "  1. Trigger Actions → Release manually with version $VERSION"
echo "  2. (Optional) Publish to crates.io: cargo publish"
