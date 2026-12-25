#!/usr/bin/env bash
set -euo pipefail

# Build and upload the macOS (aarch64-apple-darwin) release assets locally
# Usage: ./scripts/upload-macos-release.sh <version>
# Example: ./scripts/upload-macos-release.sh 0.2.0

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$REPO_ROOT"

if [ $# -ne 1 ] || [ "$1" = "-h" ] || [ "$1" = "--help" ]; then
  echo "Usage: ./scripts/upload-macos-release.sh <version>"
  echo "Example: ./scripts/upload-macos-release.sh 0.2.0"
  exit 1
fi

VERSION="${1#v}"
TAG="v${VERSION}"
TARGET="aarch64-apple-darwin"
BINARY="harness"
NAME="harness-macos-aarch64"
CODE_NAME="harness-code-server-macos-aarch64"

if ! echo "$VERSION" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+$'; then
  echo "ERROR: Version must be semver (e.g. 0.2.0)"
  exit 1
fi

if [ "$(uname -s)" != "Darwin" ]; then
  echo "ERROR: This script must be run on macOS."
  exit 1
fi

if ! command -v gh >/dev/null 2>&1; then
  echo "ERROR: GitHub CLI (gh) is required."
  exit 1
fi

if ! git rev-parse -q --verify "refs/tags/${TAG}" >/dev/null; then
  echo "ERROR: Git tag ${TAG} does not exist."
  exit 1
fi

TMP_DIR="$(mktemp -d)"
WORKTREE_DIR="${TMP_DIR}/src"
DIST_DIR="${TMP_DIR}/dist"
mkdir -p "$DIST_DIR"

cleanup() {
  git worktree remove --force "$WORKTREE_DIR" >/dev/null 2>&1 || true
  rm -rf "$TMP_DIR"
}
trap cleanup EXIT

echo "Checking out ${TAG} in temporary worktree..."
git worktree add --detach "$WORKTREE_DIR" "$TAG" >/dev/null

echo "Building ${BINARY} for ${TARGET}..."
(
  cd "$WORKTREE_DIR"
  CARGO_TARGET_DIR="${REPO_ROOT}/target" cargo build --release --target "$TARGET"
)

echo "Packaging ${NAME}..."
cp "${REPO_ROOT}/target/${TARGET}/release/${BINARY}" "${DIST_DIR}/${NAME}"
cp "${REPO_ROOT}/target/${TARGET}/release/harness-code-server" "${DIST_DIR}/${CODE_NAME}"
chmod +x "${DIST_DIR}/${NAME}" "${DIST_DIR}/${CODE_NAME}"

(
  cd "$DIST_DIR"
  tar czf "${NAME}.tar.gz" "$NAME"
  tar czf "${CODE_NAME}.tar.gz" "$CODE_NAME"
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "${NAME}.tar.gz" > "${NAME}.tar.gz.sha256"
    sha256sum "${CODE_NAME}.tar.gz" > "${CODE_NAME}.tar.gz.sha256"
  else
    shasum -a 256 "${NAME}.tar.gz" > "${NAME}.tar.gz.sha256"
    shasum -a 256 "${CODE_NAME}.tar.gz" > "${CODE_NAME}.tar.gz.sha256"
  fi
)

ASSETS=(
  "${DIST_DIR}/${NAME}"
  "${DIST_DIR}/${NAME}.tar.gz"
  "${DIST_DIR}/${NAME}.tar.gz.sha256"
  "${DIST_DIR}/${CODE_NAME}"
  "${DIST_DIR}/${CODE_NAME}.tar.gz"
  "${DIST_DIR}/${CODE_NAME}.tar.gz.sha256"
)

if gh release view "$TAG" >/dev/null 2>&1; then
  echo "Uploading assets to existing GitHub Release ${TAG}..."
  gh release upload "$TAG" "${ASSETS[@]}" --clobber
else
  REPO="$(gh repo view --json nameWithOwner -q .nameWithOwner)"
  echo "Creating GitHub Release ${TAG} and uploading assets..."
  gh release create "$TAG" "${ASSETS[@]}" \
    --title "$TAG" \
    --notes "See [CHANGELOG.md](https://github.com/${REPO}/blob/main/CHANGELOG.md) for details."
fi

echo "Uploaded ${NAME} assets to GitHub Release ${TAG}."
