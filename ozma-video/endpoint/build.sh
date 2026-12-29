#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
pkg="$PWD/ozma-video/endpoint"
target="${CARGO_TARGET_DIR:-$PWD/target}"
version=$(sed -n '/^name = "wasm-bindgen"$/{n;s/version = "\([^"]*\)"/\1/p;q;}' Cargo.lock)
[[ $(wasm-bindgen --version) == "wasm-bindgen $version" ]] || { echo "Install wasm-bindgen-cli $version" >&2; exit 1; }
RUSTFLAGS='--cfg=web_sys_unstable_apis' cargo build --locked --offline --release --target-dir "$target" --target wasm32-unknown-unknown -p ozma-video-wasm -p ozma-web
out=$(mktemp -d "${TMPDIR:-/tmp}/ozmavideo.XXXXXXXX")
trap 'rm -rf "$out"' EXIT
cp "$pkg"/{package.json,index.js,resources.js,placement.js,composition.js,nested.js,colour.js,resident.js,graph.js,operations.js,gpu.js,pacing.js,tiles.js,references.js,adaptation.js,ledger.js,continuous.js,publication.js,incremental.js,catchup.js,hybrid.js,profiles.js,motion_link.js,motion_gpu.js,motion_wire.js,regional.js,recording.js,durable.js,startup.js,README.md,session.js,session.md} COPYING LICENSE.txt "$out/"
wasm-bindgen --target web --out-dir "$out/core" "$target/wasm32-unknown-unknown/release/ozma_video_wasm.wasm"
wasm-bindgen --target web --out-dir "$out/session" "$target/wasm32-unknown-unknown/release/ozma_web.wasm"
mkdir -p "$pkg/dist"
cd "$out"
npm pack --offline --ignore-scripts --pack-destination "$pkg/dist"
