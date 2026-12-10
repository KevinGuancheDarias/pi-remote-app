#!/usr/bin/env bash
# PiTether release helper.
#
# Does the whole release dance so versions are never bumped by hand:
#   1. verifies the working tree (unless --no-verify),
#   2. bumps the manifests to the release version and commits
#      "chore: release X.Y.Z" (skipped if already at that version),
#   3. creates the annotated tag vX.Y.Z,
#   4. rolls master to the next development version (default: minor +1)
#      and commits "chore: start X.Y.Z development",
#   5. pushes master and the tag.
#
# Usage:
#   ./scripts/release.sh <version> [--next <dev-version>] [--no-verify] [--dry-run]
#
# Examples:
#   ./scripts/release.sh 1.1.0                # tag v1.1.0, master -> 1.2.0 dev
#   ./scripts/release.sh 1.1.0 --next 2.0.0   # big-bang: master -> 2.0.0 dev
#   ./scripts/release.sh 1.1.0 --dry-run      # print the plan, touch nothing
#
# Versions follow the semver policy in AGENTS.md; the manifests kept in
# lockstep are: workspace Cargo.toml, Cargo.lock, bridge/package.json +
# package-lock.json, and the client's pitether-protocol dependency.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

usage() { sed -n '2,22p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; exit 2; }

VERSION="" NEXT="" VERIFY=1 DRYRUN=0
while [ $# -gt 0 ]; do
  case "$1" in
    -h|--help) usage ;;
    --next) NEXT="${2:?--next needs a version}"; shift ;;
    --no-verify) VERIFY=0 ;;
    --dry-run) DRYRUN=1 ;;
    -*) echo "unknown option: $1" >&2; usage ;;
    *) [ -z "$VERSION" ] || { echo "one version argument only" >&2; usage; }; VERSION="$1" ;;
  esac
  shift
done
[ -n "$VERSION" ] || usage

if ! [[ "$VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
  echo "error: version must be MAJOR.MINOR.PATCH (got '$VERSION')" >&2; exit 2
fi
if [ -n "$NEXT" ] && ! [[ "$NEXT" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
  echo "error: --next must be MAJOR.MINOR.PATCH (got '$NEXT')" >&2; exit 2
fi

# Default next dev version: minor +1, patch reset (1.2.3 -> 1.3.0).
if [ -z "$NEXT" ]; then
  IFS=. read -r MA MI _PA <<< "$VERSION"
  NEXT="$MA.$((MI + 1)).0"
fi

current_version() { sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1; }

run() {
  if [ "$DRYRUN" = 1 ]; then
    echo "  [dry-run] $*"
  else
    echo "  + $*"
    eval "$@"
  fi
}

# Bump every manifest in lockstep to $1 (and regenerate the lockfiles).
bump_versions() {
  local v="$1"
  run "sed -i 's/^version = \"[0-9.]*\"/version = \"$v\"/' Cargo.toml"
  run "sed -i 's/pitether-protocol = { version = \"[0-9.]*\"/pitether-protocol = { version = \"$v\"/' client/Cargo.toml"
  run "sed -i 's/\"version\": \"[0-9.]*\"/\"version\": \"$v\"/' bridge/package.json"
  run "cargo check -p pir -q   # refresh Cargo.lock"
  run "(cd bridge && npm install --package-lock-only -s)"
}

echo "PiTether release: v$VERSION (master -> $NEXT dev)"

# ---- preflight ----
[ "$(git symbolic-ref --short HEAD)" = "master" ] || {
  echo "error: must be on master (found $(git symbolic-ref --short HEAD))" >&2; exit 1; }
git diff-index --quiet HEAD -- || { echo "error: working tree not clean" >&2; exit 1; }
git tag -l "v$VERSION" | grep -q . && { echo "error: tag v$VERSION already exists locally" >&2; exit 1; }
git ls-remote --tags origin "refs/tags/v$VERSION" | grep -q . && {
  echo "error: tag v$VERSION already exists on origin" >&2; exit 1; }
git fetch -q origin master
[ "$(git rev-parse HEAD)" = "$(git rev-parse origin/master)" ] || {
  echo "error: master is not in sync with origin/master (push or pull first)" >&2; exit 1; }

if [ "$VERIFY" = 1 ]; then
  echo "verifying (cargo fmt/clippy/test + bridge tests)..."
  cargo fmt --all --check
  cargo clippy --workspace --all-targets -- -D warnings
  cargo test --workspace
  (cd bridge && npm test -s && npm run typecheck -s)
  echo "verification passed"
fi

# Rename the changelog's [Unreleased] header to the released version and
# open a fresh dev section for the next cycle (no-op if already renamed).
update_changelog() {
  local v="$1" next="$2"
  if grep -q '^## \[Unreleased\]' CHANGELOG.md; then
    run "sed -i 's/^## \[Unreleased\].*/## [$v] - $(date +%F)/' CHANGELOG.md"
    run "sed -i '/^## \[$v\]/i ## [Unreleased] — $next (development)\n' CHANGELOG.md"
    run "git add CHANGELOG.md"
  else
    echo "  note: no [Unreleased] header in CHANGELOG.md; skipped"
  fi
}

CUR="$(current_version)"
if [ "$CUR" != "$VERSION" ]; then
  echo "bumping manifests to $VERSION"
  bump_versions "$VERSION"
  update_changelog "$VERSION" "$NEXT"
  run "git add Cargo.toml Cargo.lock client/Cargo.toml bridge/package.json bridge/package-lock.json"
  run "git commit -q -m 'chore: release $VERSION'"
else
  echo "manifests already at $VERSION; tagging as-is"
  update_changelog "$VERSION" "$NEXT"
fi

echo "tagging v$VERSION"
run "git tag -a 'v$VERSION' -m 'PiTether v$VERSION'"

echo "rolling master to $NEXT development"
bump_versions "$NEXT"
run "git add Cargo.toml Cargo.lock client/Cargo.toml bridge/package.json bridge/package-lock.json"
run "git commit -q -m 'chore: start $NEXT development'"

echo "pushing"
run "git push origin master"
run "git push origin 'v$VERSION'"

echo "done: $(git describe --tags 2>/dev/null || echo "v$VERSION (dry-run)")"