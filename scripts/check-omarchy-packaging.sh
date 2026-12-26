#!/usr/bin/env bash
# Validate packaging/omarchy/ recipe files (PKGBUILD, handcash.desktop, .omarchy/package.json).
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DIR="$ROOT/packaging/omarchy"
PKGBUILD="$DIR/PKGBUILD"
DESKTOP="$DIR/handcash.desktop"
PKGJSON="$DIR/.omarchy/package.json"

for f in "$PKGBUILD" "$DESKTOP" "$PKGJSON"; do
  if [[ ! -f "$f" ]]; then
    echo "Missing required Omarchy packaging file: $f" >&2
    exit 1
  fi
done

bash -n "$PKGBUILD"

if command -v desktop-file-validate >/dev/null 2>&1; then
  desktop-file-validate "$DESKTOP"
fi

DESKTOP_SHA="$(sha256sum "$DESKTOP" | awk '{print $1}')"

python3 - "$PKGBUILD" "$PKGJSON" "$DESKTOP_SHA" <<'PY'
import json, sys
from pathlib import Path

pkgbuild_path, pkgjson_path, desktop_sha = sys.argv[1:]
lines = Path(pkgbuild_path).read_text(encoding='utf-8').splitlines()
kv = {}
for line in lines:
    if '=' in line and not line.lstrip().startswith('#'):
        k, v = line.split('=', 1)
        kv.setdefault(k.strip(), v.strip())

def is_sha256(val: str) -> bool:
    return len(val) == 64 and all(c in '0123456789abcdef' for c in val)

ver = kv.get('pkgver', '')
if not ver or not ver[0].isdigit():
    raise SystemExit(f'PKGBUILD missing or invalid pkgver: {ver!r}')
if not kv.get('pkgrel', '').isdigit():
    raise SystemExit(f'PKGBUILD missing or invalid pkgrel: {kv.get("pkgrel")!r}')
if kv.get('arch') != "('x86_64' 'aarch64')":
    raise SystemExit(f'PKGBUILD arch must be x86_64 and aarch64, got: {kv.get("arch")!r}')
if kv.get('source_x86_64') != '("$url/releases/download/v$pkgver/HandCash-$pkgver-x64-linux.zip")':
    raise SystemExit(f'Unexpected source_x86_64: {kv.get("source_x86_64")!r}')
if kv.get('source_aarch64') != '("$url/releases/download/v$pkgver/HandCash-$pkgver-arm64-linux.zip")':
    raise SystemExit(f'Unexpected source_aarch64: {kv.get("source_aarch64")!r}')

for key in ('sha256sums', 'sha256sums_x86_64', 'sha256sums_aarch64'):
    raw = kv.get(key, '')
    if not (raw.startswith("('" ) and raw.endswith("' )"[:-2] + "')")):
        pass
    stripped = raw.removeprefix("('" ).removesuffix("')")
    if not is_sha256(stripped):
        raise SystemExit(f'PKGBUILD {key} must contain a 64-hex sha256, got: {raw!r}')
    if key == 'sha256sums' and stripped != desktop_sha:
        raise SystemExit(f'handcash.desktop sha256 mismatch: PKGBUILD has {stripped}, actual is {desktop_sha}')

meta = json.loads(Path(pkgjson_path).read_text(encoding='utf-8'))
watch = meta.get('upstream', {}).get('watch', {})
if watch.get('github') != 'HandCash/HANDCASH-DESKTOP':
    raise SystemExit(f'Unexpected .omarchy/package.json upstream.watch.github: {watch.get("github")!r}')
if not watch.get('pattern'):
    raise SystemExit('Missing .omarchy/package.json upstream.watch.pattern')

print(f'Omarchy packaging OK (handcash-bin {ver}, desktop sha256 verified)')
PY
