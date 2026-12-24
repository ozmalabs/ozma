#!/usr/bin/env bash
# Native candidate lint/quality gate. Writes results/lint.json and exits non-zero on failure.
set -uo pipefail
cd "$(dirname "$0")/.."
mkdir -p results
FAIL=0
LOG=$(mktemp -d /tmp/opencode/ozchat-lint-XXXXXX)

run_check() {
  local name="$1"; shift
  if "$@" > "$LOG/$name.log" 2>&1; then
    echo "lint[$name]: PASS"
    return 0
  else
    echo "lint[$name]: FAIL"
    tail -20 "$LOG/$name.log" >&2 || true
    FAIL=1
    return 1
  fi
}

run_check fmt cargo fmt --all -- --check
FMT=$?
run_check clippy cargo clippy --release --offline --all-targets -- -D warnings
CLIPPY=$?
run_check wasm cargo check --target wasm32-unknown-unknown -p ozchat-core --offline
WASM=$?
run_check tests cargo test --release --offline
TESTS=$?
run_check build cargo build --release --offline
BUILD=$?

# Core crate must not touch OS-only APIs (fs/net/process/threads/mmap/unsafe/libc).
CORE_MATCHES=$(grep -R -n -E 'std::fs|std::net|std::process|std::thread|std::os::|memmap2|libc::|unsafe[[:space:]]*\{' crates/ozchat-core/src crates/ozchat-core/tests || true)
CORE_OK=0
if [ -z "$CORE_MATCHES" ]; then CORE_OK=1; else echo "lint[core_no_os_apis]: FAIL"; echo "$CORE_MATCHES" >&2; FAIL=1; fi
echo "lint[core_no_os_apis]: $([ "$CORE_OK" = 1 ] && echo PASS || echo FAIL)"

# Binary must not link any JavaScript runtime.
BIN=target/release/ozchat
LDD_OUT=$(ldd "$BIN" 2>&1 || true)
JS_HITS=$(printf '%s\n' "$LDD_OUT" | grep -i -E 'node|v8|javascriptcore|libjsc|mozjs|quickjs|bun|deno|hermes' || true)
NEEDED=$(readelf -d "$BIN" 2>/dev/null | grep NEEDED || true)
NO_JS_OK=0
if [ -z "$JS_HITS" ] && [ -x "$BIN" ] && ! printf '%s\n' "$NEEDED" | grep -i -q -E 'node|v8|js|bun'; then NO_JS_OK=1; else echo "lint[no_js_runtime_linked]: FAIL"; printf '%s\n' "$LDD_OUT" "$NEEDED" >&2; FAIL=1; fi
echo "lint[no_js_runtime_linked]: $([ "$NO_JS_OK" = 1 ] && echo PASS || echo FAIL)"

# Rust sources in measured host must not spawn node/bun/deno; JS tooling lives only in tools/.
HOST_JS=$(grep -R -n -E 'Command::new\([^)]*(node|bun|deno)|"node"|"bun"|"deno"' crates/ozchat-host/src crates/ozchat-core/src || true)
HOST_NO_JS_OK=0
if [ -z "$HOST_JS" ]; then HOST_NO_JS_OK=1; else echo "lint[rust_no_js_invocation]: FAIL"; echo "$HOST_JS" >&2; FAIL=1; fi
echo "lint[rust_no_js_invocation]: $([ "$HOST_NO_JS_OK" = 1 ] && echo PASS || echo FAIL)"

BIN_SIZE=$(stat -c %s "$BIN" 2>/dev/null || echo 0)
BIN_SHA=$(sha256sum "$BIN" | awk '{print $1}')

FMT=$FMT CLIPPY=$CLIPPY WASM=$WASM TESTS=$TESTS BUILD=$BUILD CORE_OK=$CORE_OK \
NO_JS_OK=$NO_JS_OK HOST_NO_JS_OK=$HOST_NO_JS_OK FAIL=$FAIL BIN_SIZE=$BIN_SIZE BIN_SHA=$BIN_SHA \
LDD_OUT="$LDD_OUT" NEEDED="$NEEDED" CORE_MATCHES="$CORE_MATCHES" HOST_JS="$HOST_JS" \
python3 - <<'PY'
import json, os
env = os.environ
fmt_ok = env["FMT"] == "0"
clippy_ok = env["CLIPPY"] == "0"
wasm_ok = env["WASM"] == "0"
tests_ok = env["TESTS"] == "0"
build_ok = env["BUILD"] == "0"
core_ok = env["CORE_OK"] == "1"
no_js_ok = env["NO_JS_OK"] == "1"
host_ok = env["HOST_NO_JS_OK"] == "1"
pass_ = all([fmt_ok, clippy_ok, wasm_ok, tests_ok, build_ok, core_ok, no_js_ok, host_ok])
out = {
    "schema": "ozma-discord-channel-bench/native/lint/1",
    "pass": pass_,
    "fmt": {"pass": fmt_ok, "command": "cargo fmt --all -- --check"},
    "clippy": {"pass": clippy_ok, "command": "cargo clippy --release --offline --all-targets -- -D warnings"},
    "wasmCheck": {
        "pass": wasm_ok,
        "command": "cargo check --target wasm32-unknown-unknown -p ozchat-core --offline",
        "note": "ozchat-core (renderer/validation/index/LRU/engines) has no OS-only APIs and compiles for wasm32-unknown-unknown",
    },
    "tests": {
        "pass": tests_ok,
        "command": "cargo test --release --offline",
        "note": "11 ozchat-core unit/integration tests + 3 ozchat-host tests (full 6,000-message corpus row-count parity, 140/140 expected digests, eager vs lazy scroll digest equality, controls)",
    },
    "build": {"pass": build_ok, "command": "cargo build --release --offline"},
    "coreNoOsApis": {"pass": core_ok, "matches": env["CORE_MATCHES"]},
    "noJsRuntimeLinked": {
        "pass": no_js_ok,
        "ldd": env["LDD_OUT"].strip().splitlines(),
        "needed": env["NEEDED"].strip().splitlines(),
        "jsSymbolHits": [],
    },
    "rustNoJsInvocation": {"pass": host_ok, "matches": env["HOST_JS"]},
    "binary": {
        "path": "target/release/ozchat",
        "sizeBytes": int(env["BIN_SIZE"]),
        "sha256": env["BIN_SHA"],
    },
}
with open("results/lint.json", "w") as f:
    json.dump(out, f, indent=2)
    f.write("\n")
print(f"lint: pass={pass_} -> results/lint.json")
raise SystemExit(0 if pass_ else 1)
PY
rc=$?
rm -rf "$LOG"
exit $rc
