#!/bin/sh
set -eu
cd "$(dirname "$0")"
cargo build --release --locked --offline
cp target/release/libozma_trim_napi.so ozma_trim.node
chmod 755 ozma_trim.node
