#!/usr/bin/env bash
# Disposable terminal compatibility demonstration. No login or trust required.
set -euo pipefail
cd "$(dirname "$0")"
[[ $(uname -sm) == 'Linux x86_64' ]] || exit 2
dir=$(mktemp -d)
trap 'rm -rf -- "$dir"' EXIT
mkdir "$dir/work" "$dir/home"
npm install --prefix "$dir" --ignore-scripts --no-audit --no-fund \
  @github/copilot@0.0.369 @kungfu-tech/libnode-linux-x64@22.22.3-kf.4
entry="$dir/node_modules/@github/copilot/index.js"
export OZMA_LIBNODE="$dir/node_modules/@kungfu-tech/libnode-linux-x64/dist/node/libnode.so.127"
printf '%s  %s\n' 8d92a3f72ae19ed0cc0b18cd4e37bac0f4bf198f78fe9532f52482c4d7f482cf "$entry" \
  835aaf1749fa8700ff2b636c3acf42d2becc6244d0069326ad116e7eea288bf6 "$OZMA_LIBNODE" | sha256sum -c -
cargo build --manifest-path host/Cargo.toml --locked --offline --release --target-dir "$dir/target"
echo 'Compatibility demo only. At the confirmation screen resize the terminal, then press Ctrl+C twice. Do not sign in.'
cd "$dir/work"
env -i HOME="$dir/home" TMPDIR="$dir" PATH=/usr/bin:/bin TERM="${TERM:-xterm-256color}" LANG=C.UTF-8 \
  COPILOT_AUTO_UPDATE=false COPILOT_OFFLINE=true HTTP_PROXY=http://127.0.0.1:1 HTTPS_PROXY=http://127.0.0.1:1 \
  "$dir/target/release/ozma-js" "$entry" "$@"
