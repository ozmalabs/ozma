#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# C8 gate: the full controller (ozma-controller with main.py as the legacy
# capability) with the core's mDNS (--core-mdns) and without it, each
# checked by c8_gate.py: the fake node Python zeroconf announces is
# registered, exactly one controller responder answers a query (the core's,
# signed; or legacy's, unsigned), Python verifies the signature, the peer
# browser links a fake peer and peers/discover answers it.
#
# Everything runs in a private network namespace (unshare -rn: loopback
# only, multicast routed to it) and a bubblewrap sandbox inside it (own PID
# namespace, minimal /dev, tmpfs /run and /var/lib), from a copy of
# controller/ under the gate directory. Nothing binds 5353 or 7380 or
# sends multicast on a host interface.
#
#   ozma-controller/gate/run_c8_gate.sh [GATE_DIR]
#
# Environment: OZMA_GATE_PYTHON (controller interpreter), OZMA_GATE_DRIVER_PYTHON
# (driver and fake peers: zeroconf, PyNaCl), OZMA_GATE_SDK (ozma_capability
# source), OZMA_GATE_EDGE (ozma-controller binary).
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "$HERE/../.." && pwd)"
GATE="${1:-/tmp/ozma-c8-gate}"
PY="${OZMA_GATE_PYTHON:-/usr/bin/python3}"
DRIVER="${OZMA_GATE_DRIVER_PYTHON:-/usr/bin/python3}"
SDK="${OZMA_GATE_SDK:-$REPO/../sdk-b2/python/ozma-capability/src}"
EDGE="${OZMA_GATE_EDGE:-$REPO/target/release/ozma-controller}"
ZC="$REPO/ozma-controller-mdns/tests/support/zc_helper.py"

if [[ "${OZMA_GATE_INSIDE:-}" != 1 ]]; then
    rm -rf "$GATE"
    mkdir -p "$GATE/home"
    git -C "$REPO" archive HEAD controller | tar -x -C "$GATE"
    exec unshare -rn sh -c '
        set -e
        ip link set lo up
        ip link set lo multicast on
        ip route add 224.0.0.0/4 dev lo
        exec bwrap --dev-bind / / --dev /dev --tmpfs /run --tmpfs /var/lib --dir /var/lib/ozma \
            --unshare-pid --die-with-parent --proc /proc --setenv OZMA_GATE_INSIDE 1 "$0" "$1"
    ' "$0" "$GATE"
fi

PORT=18500
BASE="http://127.0.0.1:$PORT"
PID=""
CTL="$GATE/controller"

# Fake node and fake peer controller (Python zeroconf), for the whole gate.
NODE='[{"type": "_ozma._udp.local.", "instance": "c8-gate-node._ozma._udp.local.", "address": "127.0.0.1", "port": 7331,
        "txt": {"proto_major": "1", "proto_minor": "0", "role": "compute", "hw": "c8-gate", "fw": "1.0", "cap": "hid", "api_port": "7382"}},
       {"type": "_ozma-ctrl._tcp.local.", "instance": "peer-gate._ozma-ctrl._tcp.local.", "address": "127.0.0.1", "port": 18599,
        "txt": {"api_port": "18599", "controller_id": "peer-gate", "version": "1", "mesh_transports": "wg,quic"}}]'
mkfifo "$GATE/advertiser.in"
"$DRIVER" "$ZC" advertise "$NODE" <"$GATE/advertiser.in" >"$GATE/advertiser.log" 2>&1 &
ADV=$!
exec 9>"$GATE/advertiser.in"
for _ in $(seq 1 60); do grep -q ready "$GATE/advertiser.log" && break; sleep 0.5; done
grep -q ready "$GATE/advertiser.log" || { echo "advertiser did not start" >&2; cat "$GATE/advertiser.log" >&2; exit 1; }

wait_ready() {
    local log="$1"
    for _ in $(seq 1 480); do
        if "$DRIVER" -c "import urllib.request,sys; sys.exit(0 if urllib.request.urlopen('$BASE/health', timeout=2).status == 200 else 1)" 2>/dev/null; then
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
    kill -KILL "$PID" 2>/dev/null || true
    wait "$PID" 2>/dev/null || true
}

status=0
run() {
    local name="$1" expect="$2"; shift 2
    local log="$GATE/$name.log"
    env HOME="$GATE/home" OZMA_API_HOST=127.0.0.1 OZMA_API_PORT=$PORT PYTHONHASHSEED=0 \
        PYTHONUSERBASE="${PYTHONUSERBASE:-$("$PY" -m site --user-base)}" RUST_LOG=info "$@" \
        "$EDGE" --listen "127.0.0.1:$PORT" --state-dir "$GATE/core-state-$name" \
        --python "$PY" --controller-dir "$CTL" --capability-sdk "$SDK" \
        --connect-timeout-secs 240 -- --virtual-only >"$log" 2>&1 &
    PID=$!
    local t0=$SECONDS
    wait_ready "$log"
    echo "$name ready after $((SECONDS - t0)) s"
    "$DRIVER" "$HERE/c8_gate.py" check --base "$BASE" --expect "$expect" --out "$GATE/$name.json" || status=1
    # Who holds UDP 5353 while the controller runs (the fake node and peer
    # advertiser holds one too).
    ss -uanp 2>/dev/null | awk 'NR == 1 || /:5353 /' >"$GATE/$name.sockets" || true
    stop
    cp "$GATE/core-state-$name/workloads/logs/legacy.log" "$GATE/$name.worker.log" 2>/dev/null || true
    # Goodbyes went out: nothing answers for a controller any more.
    sleep 1.5
    echo "$name stopped"
}

run core core OZMA_CONTROLLER_CORE_MDNS=1 OZMA_CORE_MDNS_INTERFACES=127.0.0.1 OZMA_CORE_MDNS_ADDRESS=127.0.0.1
run legacy legacy OZMA_CONTROLLER_CORE_MDNS=0

# The worker logs say who ran mDNS.
grep -q "mDNS is served by the core" "$GATE/core.worker.log" || { echo "FAIL core run: launcher shim not active" >&2; status=1; }
if grep -q "mDNS is served by the core" "$GATE/legacy.worker.log"; then echo "FAIL legacy run: shim active" >&2; status=1; fi
grep -q "core mDNS serving" "$GATE/core.log" || { echo "FAIL core run: core mDNS not started" >&2; status=1; }
# Same controller ID in both runs (legacy fingerprint of the same key).
"$DRIVER" - "$GATE/core.json" "$GATE/legacy.json" <<'EOF' || status=1
import json, sys
a, b = (json.load(open(p)) for p in sys.argv[1:3])
ia, ib = a.get("responder_instance"), b.get("responder_instance")
print("controller instance: core", ia, "legacy", ib)
sys.exit(0 if ia and ia == ib else 1)
EOF

exec 9>&-
wait "$ADV" 2>/dev/null || true
if [[ $status == 0 ]]; then echo "C8 GATE PASS"; else echo "C8 GATE FAIL"; fi
exit $status
