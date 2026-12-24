#!/usr/bin/env bash
# Full reproduction of the native candidate:
#   offline release build -> tests/lint/wasm -> ingest -> JS oracle parity (9,378 cases)
#   -> expected.json check -> optimized & eager benchmarks (separate Rust processes, with cold-open child)
#   -> concurrency 1/4/8 isolated processes -> report.json.
# Node is used ONLY as verification tooling/oracle case generator and is never loaded or spawned
# inside any measured Rust process. The measured binary is target/release/ozchat.
set -euo pipefail
cd "$(dirname "$0")"

CORPUS="../channel/src/corpus/corpus"
EXPECTED="../channel/results/expected.json"
BIN="target/release/ozchat"

echo "[repro] 1/8 offline release build"
cargo build --release --offline

echo "[repro] 2/8 tests + lint + wasm32 core check + binary no-JS check"
bash tools/lint.sh

echo "[repro] 3/8 generate JS reference parity cases (9,378 cases via independent oracle)"
node tools/gen_parity_cases.mjs --corpus "$CORPUS" --out results/work/parity_cases.jsonl

echo "[repro] 4/8 native ingest/finalize corpus (fresh -> persistent mmap data dir)"
rm -rf results/work/data
"$BIN" ingest --corpus "$CORPUS" --data results/work/data

echo "[repro] 5/8 full reference parity (9,378 cases) + expected.json check + standalone controls"
"$BIN" parity --corpus "$CORPUS" --data results/work/data --cases results/work/parity_cases.jsonl --out results/parity.json
"$BIN" check-expected --corpus "$CORPUS" --data results/work/data --expected "$EXPECTED" --mode open --out results/raw/native-expected-open.json
"$BIN" controls --corpus "$CORPUS" --data results/work/data --work results/work/controls-standalone --out results/raw/native-controls-standalone.json

echo "[repro] 6/8 measured separate Rust processes: optimized and eager benchmarks (incl. cold-open child)"
"$BIN" bench --variant optimized --corpus "$CORPUS" --data results/work/data-bench-opt --expected "$EXPECTED" --work results/work/bench-optimized --out results/raw/native-optimized.json
"$BIN" bench --variant eager --corpus "$CORPUS" --data results/work/data-bench-eager --expected "$EXPECTED" --work results/work/bench-eager --out results/raw/native-eager.json

echo "[repro] 7/8 concurrency: 1, 4, 8 isolated native optimized processes"
EXPECTED_DIGEST=$(python3 -c "import json; print(json.load(open('results/raw/native-optimized.json'))['scrollBench']['digestOfViewportDigests'])")
"$BIN" concurrency --corpus "$CORPUS" --data results/work/data --expected "$EXPECTED" --procs 1,4,8 --expected-digest "$EXPECTED_DIGEST" --work results/work/concurrency --out results/raw/native-concurrency.json

echo "[repro] 8/8 report.json"
python3 tools/make_report.py

# Keep the persistent corpus snapshot + parity cases + reports; drop large copied work dirs.
rm -rf results/work/concurrency results/work/bench-optimized/controls results/work/bench-eager/controls results/work/controls-standalone results/work/data-bench-opt results/work/data-bench-eager

echo "[repro] done -> results/report.json"
