#!/bin/sh
set -eu
cd "$(dirname "$0")"
cargo build --release --locked --offline
cp target/release/libstrings_napi.so strings.node
