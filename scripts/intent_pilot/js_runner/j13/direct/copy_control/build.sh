#!/bin/sh
set -eu
cd "$(dirname "$0")"
CARGO_TARGET_DIR="$PWD/target" cargo build --release --locked --offline
cp target/release/libcopy_napi.so copy.node
