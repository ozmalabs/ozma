#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# B3's gate (ozma-controller/gate/gate.py, used read-only) against the full
# Python controller (main.py --virtual-only) through ozma-controller
# --core-auth: openapi.json, 85 sampled routes across 23 capabilities, node
# registration and heartbeat with ozma-node's wire, the event WebSocket and
# latency, each compared with the controller served directly. Auth on
# (OZMA_AUTH=1, bearer from POST /api/v1/auth/token, which the core serves)
# and off. Same sandbox as B3's run_gate.sh: own network and PID namespace,
# minimal /dev, tmpfs /run and /var/lib, port 18380 inside the namespace,
# controller copied from HEAD.
#
#   ozma-controller-auth/gate/run_b3_core_auth.sh [GATE_DIR]
#
# Environment as B3's run_gate.sh: OZMA_GATE_PYTHON, OZMA_GATE_DRIVER_PYTHON,
# OZMA_GATE_SDK, OZMA_GATE_EDGE.
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "$HERE/../.." && pwd)"
B3="$REPO/ozma-controller/gate"
GATE="${1:-/tmp/ozma-c1-b3-gate}"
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
    done
    exec bwrap --dev-bind / / --dev /dev --tmpfs /run --tmpfs /var/lib --dir /var/lib/ozma \
        --unshare-net --unshare-pid --die-with-parent --proc /proc \
        --setenv OZMA_GATE_INSIDE 1 "$0" "$GATE"
fi

ip link set lo up 2>/dev/null || true
PORT=18380
BASE="http://127.0.0.1:$PORT"
PID=""

wait_ready() {
    for _ in $(seq 1 480); do
        "$DRIVER" -c "import httpx,sys; sys.exit(0 if httpx.get('$BASE/health', timeout=2).status_code == 200 else 1)" 2>/dev/null && return 0
        kill -0 "$PID" 2>/dev/null || { echo "process exited; see $1" >&2; tail -40 "$1" >&2; return 1; }
        sleep 0.5
    done
    return 1
}

stop() {
    kill -TERM "$PID" 2>/dev/null || true
    for _ in $(seq 1 120); do kill -0 "$PID" 2>/dev/null || { wait "$PID" 2>/dev/null || true; return 0; }; sleep 0.5; done
    kill -KILL "$PID" 2>/dev/null || true
    wait "$PID" 2>/dev/null || true
}

run() {
    local series="$1" mode="$2" name="$3"; shift 3
    local log="$GATE/$name.log" ctl="$GATE/$series/controller"
    local -a env=(HOME="$GATE/$series/home" OZMA_API_HOST=127.0.0.1 OZMA_API_PORT=$PORT PYTHONHASHSEED=0
        PYTHONUSERBASE="${PYTHONUSERBASE:-$("$PY" -m site --user-base)}")
    if [[ "$series" == auth ]]; then
        env+=(OZMA_AUTH=1 OZMA_AUTH_PASSWORD=b3-gate-password)
    fi
    if [[ "$mode" == direct ]]; then
        (cd "$ctl" && exec env "${env[@]}" "$PY" main.py --virtual-only) >"$log" 2>&1 &
    else
        env "${env[@]}" RUST_LOG=info "$EDGE" --listen "127.0.0.1:$PORT" --state-dir "$GATE/core-state-$series" \
            --python "$PY" --controller-dir "$ctl" --capability-sdk "$SDK" --core-auth \
            --connect-timeout-secs 240 -- --virtual-only >"$log" 2>&1 &
    fi
    PID=$!
    wait_ready "$log"
    "$DRIVER" "$B3/gate.py" collect --base "$BASE" --out "$GATE/$name.json" "$@"
    stop
    if [[ "$mode" == edge ]]; then
        cp "$GATE/core-state-$series/workloads/logs/legacy.log" "$GATE/$name.worker.log" 2>/dev/null || true
    fi
    echo "$name done"
}

run open direct direct-1
run open edge edge-1
run open direct direct-2
AUTH=(--token-password b3-gate-password)
run auth direct auth-direct-1 "${AUTH[@]}"
run auth edge auth-edge-1 "${AUTH[@]}"
run auth direct auth-direct-2 "${AUTH[@]}"

status=0
"$DRIVER" "$B3/gate.py" compare --direct-a "$GATE/direct-1.json" --edge "$GATE/edge-1.json" \
    --direct-b "$GATE/direct-2.json" --report "$GATE/report-open.md" || status=1
"$DRIVER" "$B3/gate.py" compare --direct-a "$GATE/auth-direct-1.json" --edge "$GATE/auth-edge-1.json" \
    --direct-b "$GATE/auth-direct-2.json" --report "$GATE/report-auth.md" || status=1
exit $status
