#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# B3 gate: the full Python controller directly and through ozma-controller,
# compared run by run. Everything runs inside a bubblewrap sandbox with its
# own network namespace (loopback only: no LAN mDNS, no clash with a
# controller running on this machine's 7380/7381), its own PID namespace,
# a minimal /dev (no capture, input or USB devices: the registration
# fixture names /dev/video0), and tmpfs over /run (no system D-Bus,
# PipeWire or user runtime sockets) and /var/lib. The controller runs from a copy of
# controller/ under the gate directory, so neither the worktree nor any
# installed controller state is touched.
#
#   ozma-controller/gate/run_gate.sh [GATE_DIR]
#
# Environment: OZMA_GATE_PYTHON (controller interpreter: controller
# requirements, a uvicorn WebSocket library and jsonschema),
# OZMA_GATE_DRIVER_PYTHON (gate driver: httpx, aiohttp), OZMA_GATE_SDK (ozma_capability
# source), OZMA_GATE_EDGE (ozma-controller binary), OZMA_GATE_SDK_SPEC
# (an SDK checkout whose spec/ is copied next to the controller copy, as the
# sdk/ gitlink would be; optional).
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "$HERE/../.." && pwd)"
GATE="${1:-/tmp/ozma-b3-gate}"
PY="${OZMA_GATE_PYTHON:-/usr/bin/python3}"
DRIVER="${OZMA_GATE_DRIVER_PYTHON:-/applications/data/projects/ozma/.venv/bin/python}"
SDK="${OZMA_GATE_SDK:-$REPO/../sdk-b2/python/ozma-capability/src}"
EDGE="${OZMA_GATE_EDGE:-$REPO/target/release/ozma-controller}"

if [[ "${OZMA_GATE_INSIDE:-}" != 1 ]]; then
    rm -rf "$GATE"
    mkdir -p "$GATE"
    for series in open auth; do
        mkdir -p "$GATE/$series/home"
        git -C "$REPO" archive HEAD controller | tar -x -C "$GATE/$series"
        if [[ -n "${OZMA_GATE_SDK_SPEC:-}" ]]; then
            mkdir -p "$GATE/$series/sdk" && cp -a "$OZMA_GATE_SDK_SPEC/spec" "$GATE/$series/sdk/"
        fi
    done
    exec bwrap --dev-bind / / --dev /dev --tmpfs /run --tmpfs /var/lib --dir /var/lib/ozma \
        --unshare-net --unshare-pid --die-with-parent --proc /proc \
        --setenv OZMA_GATE_INSIDE 1 "$0" "$GATE"
fi

PORT=18380
BASE="http://127.0.0.1:$PORT"
PID=""

wait_ready() {
    local log="$1"
    for _ in $(seq 1 480); do
        if "$DRIVER" -c "import httpx,sys; sys.exit(0 if httpx.get('$BASE/health', timeout=2).status_code == 200 else 1)" 2>/dev/null; then
            return 0
        fi
        if ! kill -0 "$PID" 2>/dev/null; then
            echo "process exited; see $log" >&2
            tail -40 "$log" >&2
            return 1
        fi
        sleep 0.5
    done
    echo "not ready after 240 s; see $log" >&2
    return 1
}

stop() {
    kill -TERM "$PID" 2>/dev/null || true
    for _ in $(seq 1 120); do
        kill -0 "$PID" 2>/dev/null || { wait "$PID" 2>/dev/null || true; return 0; }
        sleep 0.5
    done
    echo "pid $PID still running after 60 s; killing" >&2
    kill -KILL "$PID" 2>/dev/null || true
    wait "$PID" 2>/dev/null || true
}

run() {
    local series="$1" mode="$2" name="$3"; shift 3
    local log="$GATE/$name.log" ctl="$GATE/$series/controller"
    # HOME is per series (controller state); packages installed with
    # `pip --user` stay visible through PYTHONUSERBASE. A fixed hash seed: FastAPI's operation IDs for multi-method routes
    # follow set order, which otherwise changes from run to run.
    local -a env=(HOME="$GATE/$series/home" OZMA_API_HOST=127.0.0.1 OZMA_API_PORT=$PORT PYTHONHASHSEED=0
        PYTHONUSERBASE="${PYTHONUSERBASE:-$("$PY" -m site --user-base)}")
    if [[ "$series" == auth ]]; then
        env+=(OZMA_AUTH=1 OZMA_AUTH_PASSWORD=b3-gate-password)
    fi
    if [[ "$mode" == direct ]]; then
        (cd "$ctl" && exec env "${env[@]}" "$PY" main.py --virtual-only) >"$log" 2>&1 &
    else
        env "${env[@]}" RUST_LOG=info "$EDGE" --listen "127.0.0.1:$PORT" --state-dir "$GATE/core-state-$series" \
            --python "$PY" --controller-dir "$ctl" --capability-sdk "$SDK" \
            --connect-timeout-secs 240 -- --virtual-only >"$log" 2>&1 &
    fi
    PID=$!
    local t0=$SECONDS
    wait_ready "$log"
    echo "$name ready after $((SECONDS - t0)) s"
    "$DRIVER" "$HERE/gate.py" collect --base "$BASE" --out "$GATE/$name.json" "$@"
    stop
    if [[ "$mode" == edge ]]; then
        cp "$GATE/core-state-$series/workloads/logs/legacy.log" "$GATE/$name.worker.log" 2>/dev/null || true
    fi
    echo "$name stopped"
}

LAT=(--latency-rounds 500)
run open direct direct-1
run open edge edge-1 "${LAT[@]}"
run open direct direct-2 "${LAT[@]}"
AUTH=(--token-password b3-gate-password)
run auth direct auth-direct-1 "${AUTH[@]}"
run auth edge auth-edge-1 "${AUTH[@]}"
run auth direct auth-direct-2 "${AUTH[@]}"

status=0
"$DRIVER" "$HERE/gate.py" compare --direct-a "$GATE/direct-1.json" --edge "$GATE/edge-1.json" \
    --direct-b "$GATE/direct-2.json" --report "$GATE/report-open.md" || status=1
"$DRIVER" "$HERE/gate.py" compare --direct-a "$GATE/auth-direct-1.json" --edge "$GATE/auth-edge-1.json" \
    --direct-b "$GATE/auth-direct-2.json" --report "$GATE/report-auth.md" || status=1
diff -q "$GATE/direct-2.openapi.json" "$GATE/edge-1.openapi.json" && echo "openapi.json byte-identical (sorted)"
exit $status
