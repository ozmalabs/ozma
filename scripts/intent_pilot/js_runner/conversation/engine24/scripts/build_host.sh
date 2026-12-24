#!/usr/bin/env bash
# Reproduce the private Node 24 libnode host build without editing ../../host
# sources or installing anything system-wide. All downloaded/extracted files
# and Cargo output live under WORK (default /tmp/opencode/ozma-engine24).
set -euo pipefail

ENGINE="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
HOST_DIR="$(cd "$ENGINE/../../host" && pwd)"
WORK="${OZMA_ENGINE24_DIR:-/tmp/opencode/ozma-engine24}"
PKG_TGZ="$WORK/pkg/scriptc-libnode-linux-x64-gnu-0.6.0.tgz"
PKG_DIR="$WORK/pkg/extracted/package"
HEADERS_TGZ="$WORK/pkg/node-v24.22.1-headers.tar.gz"
HEADERS_DIR="$WORK/pkg/headers/node-v24.22.1/include/node"
SHASUMS="$WORK/pkg/SHASUMS256-v24.22.1.txt"
CXX_WRAPPER="$WORK/cxx-cxx20.sh"
TARGET_DIR="$WORK/cargo-target"

PKG_SRI="sha512-uXMoQ1c5qd5VRU+x77Dry6E822/efwG7FONR7F7IUycjB2Th2VpmedeVVPcM3puHUcTBCnSm9dVuw52omC2AJw=="
PKG_SHA1="454fe1510693dbf1470dde6ab431b5f582fe87d2"
HEADERS_SHA256="322e0a27db9088093ab8347bdc8c7e0aaa21dc9ed548390bf06b394494c09267"

mkdir -p "$WORK/pkg" "$TARGET_DIR"

if [ ! -f "$PKG_TGZ" ]; then
  curl -fsSL -o "$PKG_TGZ" \
    https://registry.npmjs.org/@scriptc/libnode-linux-x64-gnu/-/libnode-linux-x64-gnu-0.6.0.tgz
fi
python3 - "$PKG_TGZ" "$PKG_SRI" "$PKG_SHA1" <<'PY'
import base64, hashlib, sys
from pathlib import Path
path = Path(sys.argv[1]).read_bytes()
sri = "sha512-" + base64.b64encode(hashlib.sha512(path).digest()).decode()
sha1 = hashlib.sha1(path).hexdigest()
if sri != sys.argv[2] or sha1 != sys.argv[3]:
    raise SystemExit(f"package hash mismatch: {sri} {sha1}")
PY

if [ ! -f "$PKG_DIR/libnode.so.137" ]; then
  mkdir -p "$WORK/pkg/extracted"
  tar -xzf "$PKG_TGZ" -C "$WORK/pkg/extracted"
fi
python3 - "$PKG_DIR" <<'PY'
import hashlib, json, sys
from pathlib import Path
root = Path(sys.argv[1])
manifest = json.loads((root / "manifest.json").read_text())
for name, meta in manifest["files"].items():
    data = (root / name).read_bytes()
    if len(data) != meta["size"] or hashlib.sha256(data).hexdigest() != meta["sha256"]:
        raise SystemExit(f"manifest mismatch for {name}")
PY

if [ ! -f "$HEADERS_TGZ" ] || [ ! -f "$SHASUMS" ]; then
  curl -fsSL -o "$SHASUMS" https://nodejs.org/dist/v24.22.1/SHASUMS256.txt
  curl -fsSL -o "$HEADERS_TGZ" https://nodejs.org/dist/v24.22.1/node-v24.22.1-headers.tar.gz
fi
grep -qx "$HEADERS_SHA256  node-v24.22.1-headers.tar.gz" "$SHASUMS"
test "$(sha256sum "$HEADERS_TGZ" | awk '{print $1}')" = "$HEADERS_SHA256"

if [ ! -f "$HEADERS_DIR/node.h" ]; then
  mkdir -p "$WORK/pkg/headers"
  tar -xzf "$HEADERS_TGZ" -C "$WORK/pkg/headers"
fi

cat > "$CXX_WRAPPER" <<'EOF'
#!/bin/sh
exec g++ "$@" -std=c++20
EOF
chmod +x "$CXX_WRAPPER"

# The unmodified host build.rs passes -std=c++17; Node 24 headers require
# C++20. The wrapper appends -std=c++20 after build.rs's arguments.
env \
  CXX="$CXX_WRAPPER" \
  CARGO_TARGET_DIR="$TARGET_DIR" \
  OZMA_LIBNODE="$PKG_DIR/libnode.so.137" \
  OZMA_NODE_INCLUDE="$HEADERS_DIR" \
  cargo build --release --offline --locked --manifest-path "$HOST_DIR/Cargo.toml"

echo "built: $TARGET_DIR/release/ozma-js"
"$TARGET_DIR/release/ozma-js" --version
