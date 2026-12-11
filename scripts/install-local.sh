#!/usr/bin/env bash
# Package the Linux build and install it over the local copy the desktop
# launcher (~/.local/share/applications/handcash.desktop) starts.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

DEST="${HANDCASH_INSTALL_DIR:-$HOME/Applications/handcash/HandCash}"
export HANDCASH_CARGO_PROFILE="${HANDCASH_CARGO_PROFILE:-local-install}"

echo "==> Packaging (profile: $HANDCASH_CARGO_PROFILE)…"
npm run package:linux

SRC="$(find release -maxdepth 2 -type d -name HandCash -path 'release/linux-*' | head -n 1)"
if [[ -z "$SRC" || ! -x "$SRC/HandCash" ]]; then
  echo "packaged HandCash not found under release/linux-*" >&2
  exit 1
fi

# Verify SHA256 checksum of the packaged zip
ZIP_PATH="$(find release -maxdepth 1 -type f -name 'HandCash-*-linux.zip' | head -n 1)"
if [[ -n "$ZIP_PATH" && -f "$ZIP_PATH" ]]; then
  CHECKSUM_PATH="${ZIP_PATH}.sha256"
  if [[ -f "$CHECKSUM_PATH" ]]; then
    echo "==> Verifying checksum…"
    EXPECTED_HASH="$(cut -d' ' -f1 "$CHECKSUM_PATH")"
    ACTUAL_HASH="$(sha256sum "$ZIP_PATH" | cut -d' ' -f1)"
    if [[ "$EXPECTED_HASH" != "$ACTUAL_HASH" ]]; then
      echo "Checksum verification failed!" >&2
      echo "Expected: $EXPECTED_HASH" >&2
      echo "Actual:   $ACTUAL_HASH" >&2
      exit 1
    fi
    echo "==> Checksum verified"
  else
    echo "Warning: No checksum file found at $CHECKSUM_PATH" >&2
  fi
else
  echo "Warning: No packaged zip found for checksum verification" >&2
fi

# Stop a running copy so files are not replaced under it.
pkill -f "$DEST/" 2>/dev/null || true
sleep 1

mkdir -p "$DEST"
rsync -a --delete "$SRC"/ "$DEST"/

# Install HandCash app icons into the Freedesktop hicolor icon theme
ICON_THEME_DIR="$HOME/.local/share/icons/hicolor"
SVG_SRC="$DEST/handcash.svg"
[[ -f "$SVG_SRC" ]] || SVG_SRC="$ROOT/native-desktop/crates/handcash-app/assets/brand/handcash-logo-black-green.svg"
PNG_SRC="$DEST/handcash.png"
[[ -f "$PNG_SRC" ]] || PNG_SRC="$ROOT/native-desktop/crates/handcash-app/assets/brand/handcash-logo-black-green.png"
if [[ -f "$SVG_SRC" ]]; then
  mkdir -p "$ICON_THEME_DIR/scalable/apps"
  cp -f "$SVG_SRC" "$ICON_THEME_DIR/scalable/apps/handcash.svg"
fi
if [[ -f "$PNG_SRC" ]]; then
  mkdir -p "$ICON_THEME_DIR/128x128/apps"
  cp -f "$PNG_SRC" "$ICON_THEME_DIR/128x128/apps/handcash.png"
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
  gtk-update-icon-cache -f -t "$ICON_THEME_DIR" 2>/dev/null || true
fi

# Ensure the Linux desktop entry matches the installed path, icon name, and Wayland/X11 app_id
DESKTOP_DIR="$HOME/.local/share/applications"
mkdir -p "$DESKTOP_DIR"
cat > "$DESKTOP_DIR/handcash.desktop" <<EOF
[Desktop Entry]
Type=Application
Version=1.0
Name=HandCash
GenericName=BSV Wallet
Comment=HandCash Desktop wallet
Exec=$DEST/HandCash
Path=$DEST
Icon=handcash
Terminal=false
Categories=Finance;Network;
Keywords=HandCash;Wallet;BSV;Bitcoin;
StartupNotify=true
StartupWMClass=handcash
EOF
if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database "$DESKTOP_DIR" 2>/dev/null || true
fi

echo "==> Installed $(node -p "require('./package.json').version") to $DEST"
