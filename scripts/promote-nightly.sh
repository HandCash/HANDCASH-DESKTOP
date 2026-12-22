#!/usr/bin/env bash
# Promote the `nightly` dev branch into `master` (main branch), bump VERSION,
# tag the release, and realign `nightly` to the promoted commit.
#
# Usage:
#   ./scripts/promote-nightly.sh [patch|minor|major] [--push] [--dry-run]
set -euo pipefail

BUMP="patch"
DO_PUSH=0
DRY_RUN=0
MAIN_BRANCH="master"
NIGHTLY_BRANCH="nightly"

for arg in "$@"; do
  case "$arg" in
    patch|minor|major) BUMP="$arg" ;;
    --push) DO_PUSH=1 ;;
    --dry-run) DRY_RUN=1 ;;
    -h|--help)
      sed -n '2,8p' "$0"
      exit 0
      ;;
    *)
      echo "Unknown argument: $arg" >&2
      exit 1
      ;;
  esac
done

ROOT="$(git rev-parse --show-toplevel)"
cd "$ROOT"

if ! git show-ref --verify --quiet "refs/heads/${MAIN_BRANCH}"; then
  if git show-ref --verify --quiet refs/heads/main; then
    MAIN_BRANCH="main"
  else
    echo "Error: neither 'master' nor 'main' branch exists locally." >&2
    exit 1
  fi
fi

if ! git show-ref --verify --quiet "refs/heads/${NIGHTLY_BRANCH}"; then
  echo "Error: branch '${NIGHTLY_BRANCH}' does not exist locally." >&2
  exit 1
fi

if [[ "$DRY_RUN" -eq 0 ]] && [[ -n "$(git status --porcelain)" ]]; then
  echo "Error: working tree is not clean. Commit or stash changes before promoting nightly." >&2
  exit 1
fi

CURRENT_VER="$(tr -d '[:space:]' < VERSION)"
BASE_VER="${CURRENT_VER%%-*}"
IFS='.' read -r MAJ MIN PAT <<< "$BASE_VER"
if [[ -z "${MAJ:-}" || -z "${MIN:-}" || -z "${PAT:-}" ]]; then
  echo "Error: invalid VERSION '$CURRENT_VER'" >&2
  exit 1
fi

case "$BUMP" in
  major) NEXT_VER="$((MAJ + 1)).0.0" ;;
  minor) NEXT_VER="${MAJ}.$((MIN + 1)).0" ;;
  patch) NEXT_VER="${MAJ}.${MIN}.$((PAT + 1))" ;;
esac
NEXT_TAG="v${NEXT_VER}"

if git rev-parse -q --verify "refs/tags/${NEXT_TAG}" >/dev/null 2>&1; then
  echo "Error: tag ${NEXT_TAG} already exists." >&2
  exit 1
fi

echo "Promoting ${NIGHTLY_BRANCH} → ${MAIN_BRANCH} (${CURRENT_VER} → ${NEXT_VER}, tag ${NEXT_TAG})"

if [[ "$DRY_RUN" -eq 1 ]]; then
  echo "[dry-run] Would checkout ${MAIN_BRANCH}, merge ${NIGHTLY_BRANCH}, bump VERSION to ${NEXT_VER}, commit, tag ${NEXT_TAG}, and realign ${NIGHTLY_BRANCH}."
  exit 0
fi

git checkout "$MAIN_BRANCH"
git merge --no-edit "$NIGHTLY_BRANCH"

printf '%s\n' "$NEXT_VER" > VERSION

if [[ -f CHANGELOG.md ]] && ! grep -q "## \[${NEXT_VER}\]" CHANGELOG.md; then
  TODAY="$(date -u +%Y-%m-%d)"
  TMP="$(mktemp)"
  awk -v ver="$NEXT_VER" -v day="$TODAY" '
    NR == 1 && /^# Changelog/ {
      print
      print ""
      print "## [" ver "] - " day
      print ""
      print "### Changed"
      print ""
      print "- Promoted nightly branch to " ver "."
      next
    }
    { print }
  ' CHANGELOG.md > "$TMP"
  mv "$TMP" CHANGELOG.md
  git add VERSION CHANGELOG.md
else
  git add VERSION
fi

git commit -m "Release ${NEXT_TAG}"
git tag "$NEXT_TAG"

# Keep nightly aligned with the promoted main branch so future dev continues cleanly.
git branch -f "$NIGHTLY_BRANCH" "$MAIN_BRANCH"

echo "Promoted ${NIGHTLY_BRANCH} → ${MAIN_BRANCH} at ${NEXT_TAG} and aligned ${NIGHTLY_BRANCH}."
if [[ "$DO_PUSH" -eq 1 ]]; then
  git push origin "$MAIN_BRANCH" "$NIGHTLY_BRANCH" "$NEXT_TAG"
  echo "Pushed ${MAIN_BRANCH}, ${NIGHTLY_BRANCH}, and ${NEXT_TAG}."
else
  echo "Push when ready:"
  echo "  git push origin ${MAIN_BRANCH} ${NIGHTLY_BRANCH} ${NEXT_TAG}"
fi
