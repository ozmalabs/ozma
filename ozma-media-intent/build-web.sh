#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
# Build the raw wasm playback-intent module for the controller UI.
# No wasm-bindgen, wasm-pack or network access is required.
set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
OUT="${1:-${OZMA_MEDIA_INTENT_OUT:-$SCRIPT_DIR/../controller/ui/public/media-intent.wasm}}"
# Precedence: explicit crate override, caller's CARGO_TARGET_DIR, crate default.
if [[ -n "${OZMA_MEDIA_INTENT_TARGET_DIR:-}" ]]; then
  TARGET_DIR="$OZMA_MEDIA_INTENT_TARGET_DIR"
elif [[ -n "${CARGO_TARGET_DIR:-}" ]]; then
  TARGET_DIR="$CARGO_TARGET_DIR"
else
  TARGET_DIR="$SCRIPT_DIR/target"
fi
PROFILE="${OZMA_MEDIA_INTENT_PROFILE:-release}"

if ! command -v cargo >/dev/null 2>&1; then
  echo "build-web.sh: cargo is required" >&2
  exit 1
fi

if ! rustup target list --installed 2>/dev/null | grep -qx 'wasm32-unknown-unknown'; then
  echo "build-web.sh: Rust target wasm32-unknown-unknown is not installed" >&2
  echo "install it with: rustup target add wasm32-unknown-unknown" >&2
  exit 1
fi

BUILD_ARGS=(build --locked --manifest-path "$SCRIPT_DIR/Cargo.toml" --target wasm32-unknown-unknown --target-dir "$TARGET_DIR")
if [[ "$PROFILE" == "release" ]]; then
  BUILD_ARGS+=(--release)
elif [[ "$PROFILE" != "debug" ]]; then
  echo "build-web.sh: profile must be 'release' or 'debug'" >&2
  exit 1
fi

cargo "${BUILD_ARGS[@]}"

if [[ "$PROFILE" == "release" ]]; then
  BUILT="$TARGET_DIR/wasm32-unknown-unknown/release/ozma_media_intent.wasm"
else
  BUILT="$TARGET_DIR/wasm32-unknown-unknown/debug/ozma_media_intent.wasm"
fi
if [[ ! -f "$BUILT" ]]; then
  echo "build-web.sh: expected artifact missing: $BUILT" >&2
  exit 1
fi

mkdir -p -- "$(dirname -- "$OUT")"
TMP_OUT="${OUT}.tmp.$$"
trap 'rm -f -- "$TMP_OUT"' EXIT
cp -- "$BUILT" "$TMP_OUT"
mv -- "$TMP_OUT" "$OUT"
trap - EXIT
printf 'media-intent wasm: %s (%s bytes)\n' "$OUT" "$(wc -c < "$OUT" | tr -d ' ')"
