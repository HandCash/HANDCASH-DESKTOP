#!/usr/bin/env bash
# Pure-Rust build & local install (zero Node, zero npm, zero TS).
# Installs over ~/.local/share/applications/handcash.desktop target.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

VERSION="$(tr -d '[:space:]' < "$ROOT/VERSION")"
DEST="${HANDCASH_INSTALL_DIR:-$HOME/Applications/handcash/HandCash}"
PROFILE="${HANDCASH_CARGO_PROFILE:-local-install}"
TARGET_DIR="${CARGO_TARGET_DIR:-}"
if [[ -z "$TARGET_DIR" ]]; then
  # Follow cargo's configured target-dir (e.g. ~/.cargo/config.toml), or the
  # binaries copied below can be stale builds from a different directory.
  TARGET_DIR="$(cargo metadata --manifest-path "$ROOT/native-desktop/Cargo.toml" --no-deps --format-version 1 | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')"
fi

echo "==> Building handcash-aeon + handcash-webview (version: $VERSION, profile: $PROFILE)…"
cargo build --manifest-path "$ROOT/native-desktop/Cargo.toml" --profile "$PROFILE" -p handcash-app --no-default-features --features aeon,servo --bin handcash-aeon
cargo build --manifest-path "$ROOT/native-desktop/Cargo.toml" --profile "$PROFILE" -p handcash-webview --bin handcash-webview

AEON_BIN="$TARGET_DIR/$PROFILE/handcash-aeon"
WEBVIEW_BIN="$TARGET_DIR/$PROFILE/handcash-webview"
if [[ ! -x "$AEON_BIN" ]]; then
  echo "built handcash-aeon not found at $AEON_BIN" >&2
  exit 1
fi

# Stop a running copy so files are not replaced under it.
pkill -f "$DEST/" 2>/dev/null || true
sleep 1

mkdir -p "$DEST"
cp -f "$AEON_BIN" "$DEST/handcash-aeon"
chmod 755 "$DEST/handcash-aeon"
if [[ -x "$WEBVIEW_BIN" ]]; then
  cp -f "$WEBVIEW_BIN" "$DEST/handcash-webview"
  chmod 755 "$DEST/handcash-webview"
fi

cat > "$DEST/HandCash" <<'EOF'
#!/bin/sh
DIR="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"
exec "$DIR/handcash-aeon" "$@"
EOF
chmod 755 "$DEST/HandCash"

SVG_SRC="$ROOT/native-desktop/crates/handcash-app/assets/brand/handcash-logo-black-green.svg"
PNG_SRC="$ROOT/native-desktop/crates/handcash-app/assets/brand/handcash-logo-black-green.png"
[[ -f "$SVG_SRC" ]] && cp -f "$SVG_SRC" "$DEST/handcash.svg"
[[ -f "$PNG_SRC" ]] && cp -f "$PNG_SRC" "$DEST/handcash.png"

ICON_THEME_DIR="$HOME/.local/share/icons/hicolor"
if [[ -f "$DEST/handcash.svg" ]]; then
  mkdir -p "$ICON_THEME_DIR/scalable/apps"
  cp -f "$DEST/handcash.svg" "$ICON_THEME_DIR/scalable/apps/handcash.svg"
fi
if [[ -f "$DEST/handcash.png" ]]; then
  mkdir -p "$ICON_THEME_DIR/128x128/apps"
  cp -f "$DEST/handcash.png" "$ICON_THEME_DIR/128x128/apps/handcash.png"
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
  gtk-update-icon-cache -f -t "$ICON_THEME_DIR" 2>/dev/null || true
fi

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

echo "==> Installed $VERSION to $DEST (pure Rust, zero Node/TS)"
