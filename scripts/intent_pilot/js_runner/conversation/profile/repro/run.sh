#!/usr/bin/env bash
# Reproduce the 1.0.63 conversational profile build, graph check, negative
# controls, tests, lint/format check and offline direct/loader smoke controls.
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$HERE"

OZAGIA_PY="${OZAGIA_PY:-}"
if [[ -z $OZAGIA_PY ]]; then
  for candidate in \
    "$HERE/../../../../../../ozagia/.venv/bin/python" \
    "$HERE/../../../../../ozagia/.venv/bin/python" \
    "$HERE/../../../../ozagia/.venv/bin/python" \
    "/applications/data/projects/ozmadev/ozagia/.venv/bin/python"; do
    if [[ -x $candidate ]]; then
      OZAGIA_PY=$candidate
      break
    fi
  done
fi
if [[ -z $OZAGIA_PY || ! -x $OZAGIA_PY ]]; then
  echo "set OZAGIA_PY to ozagia/.venv/bin/python" >&2
  exit 2
fi

cargo build --release --offline --locked
"$OZAGIA_PY" extract.py --check --builder "$HERE/target/release/ozma-chat-graph" --output "$HERE/graph.json"
"$OZAGIA_PY" tests/negative_extract.py
cargo test --offline --locked
cargo clippy --all-targets --offline --locked -- -D warnings
cargo fmt --check
python3 tests/test_smoke.py
