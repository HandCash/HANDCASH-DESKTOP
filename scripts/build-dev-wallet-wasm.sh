#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
CRATE_DIR="$ROOT_DIR/native-desktop/crates/handcash-dev-wallet-wasm"
OUT_DIR="$ROOT_DIR/packages/dev-wallet/wasm"
WEB_OUT_DIR="$ROOT_DIR/packages/dev-wallet/wasm-web"

if ! command -v wasm-pack >/dev/null 2>&1; then
  echo "wasm-pack is required. Install with: cargo install wasm-pack" >&2
  exit 1
fi

if ! rustup target list --installed | grep -qx wasm32-unknown-unknown; then
  rustup target add wasm32-unknown-unknown
fi

mkdir -p "$OUT_DIR" "$WEB_OUT_DIR"
wasm-pack build "$CRATE_DIR" \
  --target nodejs \
  --release \
  --out-dir "$OUT_DIR" \
  --out-name handcash_dev_wallet_wasm

rm -f "$OUT_DIR/.gitignore"
printf '{"type":"commonjs"}
' > "$OUT_DIR/package.json"
echo "Built Node WASM bundle into $OUT_DIR"

wasm-pack build "$CRATE_DIR" \
  --target web \
  --release \
  --out-dir "$WEB_OUT_DIR" \
  --out-name handcash_dev_wallet_wasm

rm -f "$WEB_OUT_DIR/.gitignore"
printf '{"type":"module"}
' > "$WEB_OUT_DIR/package.json"
echo "Built Web/Workers WASM bundle into $WEB_OUT_DIR"
