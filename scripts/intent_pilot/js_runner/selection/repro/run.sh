#!/usr/bin/env bash
# Reproduce selection build, graph check, negative controls, tests and clippy.
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$HERE"

OZAGIA_PY="${OZAGIA_PY:-}"
if [[ -z $OZAGIA_PY ]]; then
  for candidate in \
    "$HERE/../../../../../ozmadev/ozagia/.venv/bin/python" \
    "$HERE/../../../../../ozagia/.venv/bin/python" \
    "$PWD/../../../ozagia/.venv/bin/python"; do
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
"$OZAGIA_PY" extract.py --check --builder "$HERE/target/release/ozma-graph" --output "$HERE/graph.json"
"$OZAGIA_PY" tests/negative_extract.py
cargo test --offline --locked
cargo clippy --all-targets --offline --locked -- -D warnings
cargo fmt --check
