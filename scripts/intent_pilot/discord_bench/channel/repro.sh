#!/usr/bin/env bash
# Full reproduction: corpus -> oracle parity -> 4 measured host processes -> report -> tests -> lint.
set -euo pipefail
cd "$(dirname "$0")"
NODE_BIN="${NODE_BIN:-node}"
BUN_BIN="${BUN_BIN:-/tmp/opencode/ozma-bun/node_modules/@oven/bun-linux-x64/bin/bun}"
EXPECTED_NODE_VERSION="v20.5.1"

echo "[repro] node: $("$NODE_BIN" --version)  bun: $("$BUN_BIN" --version)"
if [ "$("$NODE_BIN" --version)" != "$EXPECTED_NODE_VERSION" ]; then
  echo "[repro] warning: expected Node $EXPECTED_NODE_VERSION" >&2
fi

echo "[repro] 1/6 generate deterministic corpus (seed 0x5eed2026)"
"$NODE_BIN" src/corpus/gen_corpus.mjs > /dev/null

echo "[repro] 2/6 oracle parity (baseline vs optimized vs independent reference)"
"$NODE_BIN" src/verify.mjs

echo "[repro] 3/6 measured host processes (separate --expose-gc processes)"
"$NODE_BIN" --expose-gc src/run_host.mjs --host baseline  --runtime node --out results/raw/node-baseline.json
"$NODE_BIN" --expose-gc src/run_host.mjs --host optimized --runtime node --out results/raw/node-optimized.json
"$BUN_BIN"  --expose-gc src/run_host.mjs --host baseline  --runtime bun  --out results/raw/bun-baseline.json
"$BUN_BIN"  --expose-gc src/run_host.mjs --host optimized --runtime bun  --out results/raw/bun-optimized.json

echo "[repro] 4/6 aggregate report + memory budget + selection"
"$NODE_BIN" src/make_report.mjs

echo "[repro] 5/6 tests"
"$NODE_BIN" tests/run_tests.mjs

echo "[repro] 6/6 lint"
"$NODE_BIN" tools/lint.mjs

echo "[repro] done -> results/report.json"
