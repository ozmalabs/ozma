#!/bin/sh
# Build the native Rust state machine and its tiny C++20 Node addon bridge.
# No network access is needed. Override OZMA_NODE_INCLUDE / CXX if required.
set -eu

HERE=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
CXX=${CXX:-g++}
NODE_INCLUDE=${OZMA_NODE_INCLUDE:-/tmp/opencode/ozma-engine24/pkg/headers/node-v24.22.1/include/node}
BUILD="$HERE/build"
TARGET="$BUILD/cargo-target"

if [ ! -f "$NODE_INCLUDE/node_api.h" ]; then
  echo "missing Node headers: $NODE_INCLUDE" >&2
  exit 1
fi

mkdir -p "$BUILD"
CARGO_TARGET_DIR="$TARGET" cargo build --manifest-path "$HERE/Cargo.toml" --release --offline

STATIC_LIB="$TARGET/release/libozma_governor.a"
"$CXX" -std=c++20 -O2 -fPIC -shared -Wall -Wextra \
  -DNAPI_VERSION=8 \
  -I "$HERE/csrc" -isystem "$NODE_INCLUDE" \
  "$HERE/csrc/governor_addon.cc" "$STATIC_LIB" \
  -Wl,-z,now -Wl,-z,relro \
  -ldl -lpthread -lm \
  -o "$BUILD/ozma_governor.node"

echo "built: $BUILD/ozma_governor.node"
