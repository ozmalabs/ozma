#!/bin/sh
set -eu
cd "$(dirname "$0")"
cargo build --release --locked --offline
cp target/release/libsession_store_napi.so session_store.node
