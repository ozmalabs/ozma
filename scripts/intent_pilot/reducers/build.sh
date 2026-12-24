#!/usr/bin/env bash
# Build native and direct wasm32 reducers from the same Rust source.
# Uses only existing local toolchains; writes outputs under build/ (ignored).
set -euo pipefail
cd "$(dirname "$0")"
mkdir -p build
rustc --edition=2021 -O rust_reducer.rs -o build/reducer-native
rustc --edition=2021 --target wasm32-unknown-unknown -O --crate-type cdylib \
  -C panic=abort -C lto -C codegen-units=1 -C strip=symbols \
  rust_reducer.rs -o build/reducer.wasm
ls -l build/reducer-native build/reducer.wasm
