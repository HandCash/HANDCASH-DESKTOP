#!/usr/bin/env bash
# Update packaging/omarchy/PKGBUILD from a published HandCash/HANDCASH-DESKTOP GitHub Release tag.
# Usage: ./packaging/omarchy/update-from-release.sh v1.3.726
set -euo pipefail

if [[ $# -ne 1 ]]; then
  echo "Usage: $0 <tag-or-version> (e.g. v1.3.726)" >&2
  exit 1
fi

RAW="$1"
VER="${RAW#v}"
TAG="v${VER}"
REPO="https://github.com/HandCash/HANDCASH-DESKTOP"
DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PKGBUILD="$DIR/PKGBUILD"

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

X64_ZIP="HandCash-${VER}-x64-linux.zip"
ARM64_ZIP="HandCash-${VER}-arm64-linux.zip"

echo "==> Downloading ${TAG} Linux release archives..."
curl -fsSL -o "$TMP/$X64_ZIP" "${REPO}/releases/download/${TAG}/${X64_ZIP}"
curl -fsSL -o "$TMP/$ARM64_ZIP" "${REPO}/releases/download/${TAG}/${ARM64_ZIP}"

DESKTOP_SHA="$(sha256sum "$DIR/handcash.desktop" | awk '{print $1}')"
X64_SHA="$(sha256sum "$TMP/$X64_ZIP" | awk '{print $1}')"
ARM64_SHA="$(sha256sum "$TMP/$ARM64_ZIP" | awk '{print $1}')"

python3 - "$PKGBUILD" "$VER" "$DESKTOP_SHA" "$X64_SHA" "$ARM64_SHA" <<'PY'
import sys
from pathlib import Path

pkgbuild_path, ver, desktop_sha, x64_sha, arm64_sha = sys.argv[1:]
lines = Path(pkgbuild_path).read_text().splitlines()
out = []
seen = set()
for line in lines:
    if line.startswith('# Placeholder for x86_64') or line.startswith('# Run ./packaging/omarchy/update-from-release.sh'):
        continue
    if line.startswith('pkgver='):
        out.append(f'pkgver={ver}')
        seen.add('pkgver')
    elif line.startswith('pkgrel='):
        out.append('pkgrel=1')
        seen.add('pkgrel')
    elif line.startswith('sha256sums=('):
        out.append(f"sha256sums=('{desktop_sha}')")
        seen.add('sha256sums')
    elif line.startswith('sha256sums_x86_64=('):
        out.append(f"sha256sums_x86_64=('{x64_sha}')")
        seen.add('sha256sums_x86_64')
    elif line.startswith('sha256sums_aarch64=('):
        out.append(f"sha256sums_aarch64=('{arm64_sha}')")
        seen.add('sha256sums_aarch64')
    else:
        out.append(line)
missing = {'pkgver', 'pkgrel', 'sha256sums', 'sha256sums_x86_64', 'sha256sums_aarch64'} - seen
if missing:
    raise SystemExit(f'Missing expected PKGBUILD fields: {sorted(missing)}')
Path(pkgbuild_path).write_text(chr(10).join(out) + chr(10))
PY

echo "==> Updated $PKGBUILD for ${TAG}:"
echo "  handcash.desktop : $DESKTOP_SHA"
echo "  x86_64           : $X64_SHA"
echo "  aarch64          : $ARM64_SHA"

if [[ -f "$DIR/../../scripts/check-omarchy-packaging.sh" ]]; then
  bash "$DIR/../../scripts/check-omarchy-packaging.sh"
fi
