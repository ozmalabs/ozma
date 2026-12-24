#!/usr/bin/env bash
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
HOST="$(cd "$HERE/.." && pwd)"

OZMA_LIBNODE="${OZMA_LIBNODE:-/tmp/opencode/ozma-js-feasibility/node_modules/@kungfu-tech/libnode-linux-x64/dist/node/libnode.so.127}"
OZMA_REFERENCE_NODE="${OZMA_REFERENCE_NODE:-/tmp/opencode/ozma-js-feasibility/node_modules/node-linux-x64/bin/node}"
OZMA_COPILOT_ENTRY="${OZMA_COPILOT_ENTRY:-/tmp/opencode/ozma-js-feasibility/node_modules/@github/copilot/index.js}"

test -f "$OZMA_LIBNODE" || {
  echo "missing libnode.so.127: $OZMA_LIBNODE" >&2
  exit 1
}

export OZMA_LIBNODE
"${CARGO:-cargo}" build --release --offline --manifest-path "$HOST/Cargo.toml"

python3 "$HOST/tests/gate.py" \
  --binary "$HOST/target/release/ozma-js" \
  --libnode "$OZMA_LIBNODE" \
  --reference-node "$OZMA_REFERENCE_NODE" \
  --copilot-entry "$OZMA_COPILOT_ENTRY" \
  --output "$HOST/results/gate.json"
