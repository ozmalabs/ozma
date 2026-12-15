#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Focus switch latency through the integrated binary: two nodes registered
# with the C0 node wire, then N alternating POST /api/v1/nodes/{id}/activate
# (the core's focus route, C3/C3.1), measured at the client. Also times a
# legacy route that reads the mirrored registry (GET /api/v1/status) right
# after each switch, and checks that it already shows the new focus
# (read-your-writes through the launcher's registry shim).
#
#   ozma-controller/gate/int1/run_focus_latency.sh [GATE_DIR] [N]
#
# Same sandbox and target as run_replay.sh (open profile, port 18490).
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "$HERE/../../.." && pwd)"
GATE="${1:-/tmp/ozma-int1-focus}"
N="${2:-500}"
PY="${OZMA_GATE_PYTHON:-/usr/bin/python3}"
SDK="${OZMA_GATE_SDK:-$REPO/../sdk-b2/python/ozma-capability/src}"
EDGE="${OZMA_GATE_EDGE:-$REPO/target/release/ozma-controller}"
TOOL="${OZMA_GATE_TOOL:-$REPO/target/release/ozma-controller-auth}"
C0="${OZMA_GATE_C0_REPO:?set OZMA_GATE_C0_REPO to the checkout holding the C0 harness (tools/controller_migration, docs/controller-migration/core-replay)}"
PORT=18490

if [[ "${OZMA_GATE_INSIDE:-}" != 1 ]]; then
    rm -rf "$GATE"
    mkdir -p "$GATE/seed"
    chmod 0700 "$GATE/seed"
    git -C "$REPO" archive HEAD controller | tar -x -C "$GATE"
    "$TOOL" jwt-issue --state-dir "$GATE/seed" --sub admin --scopes admin --expiry 3600 >"$GATE/seed/internal.token"
    "$PY" -c "import secrets; print(secrets.token_urlsafe(32))" >"$GATE/seed/internal.secret"
    exec bwrap --dev-bind / / --dev /dev --tmpfs /run --tmpfs /var/lib \
        --unshare-net --unshare-pid --die-with-parent --proc /proc \
        --setenv OZMA_GATE_INSIDE 1 "$0" "$GATE" "$N"
fi

ip link set lo up 2>/dev/null || true
export PYTHONUSERBASE="${PYTHONUSERBASE:-$("$PY" -m site --user-base)}"
export GATE_DIR="$GATE" GATE_PORT="$PORT" GATE_PY="$PY" GATE_SDK="$SDK" GATE_EDGE="$EDGE"
export GATE_CONTROLLER="$GATE/controller" GATE_C1="$REPO/ozma-controller-auth/gate" GATE_MODE=edge OZMA_REPLAY_PROFILE=open
for v in $(env | grep -o '^OZMA_[A-Z0-9_]*' | grep -v '^OZMA_GATE_INSIDE$\|^OZMA_REPLAY_PROFILE$'); do unset "$v"; done
"$HERE/target.sh" reset
"$PY" - "$PORT" "$N" "$C0/docs/controller-migration/core-replay/scenarios/_node_wire.json" <<'EOF' | tee "$GATE/focus-latency.json"
import json, statistics, sys, time, urllib.request
port, n, wire = int(sys.argv[1]), int(sys.argv[2]), json.load(open(sys.argv[3]))
base = f"http://127.0.0.1:{port}"
def call(method, path, body=None):
    data = None if body is None else json.dumps(body).encode()
    req = urllib.request.Request(base + path, data=data, method=method, headers={"content-type": "application/json"})
    t = time.perf_counter()
    with urllib.request.urlopen(req, timeout=30) as r:
        out = json.loads(r.read() or b"null")
    return (time.perf_counter() - t) * 1000, out
bodies = [wire["bodies"]["hardware"], wire["bodies"]["vm"]]
ids = [b["id"] for b in bodies]
for b in bodies:
    call("POST", "/api/v1/nodes/register", b)
switch, status, stale = [], [], 0
for i in range(n):
    nid = ids[i % 2]
    ms, _ = call("POST", f"/api/v1/nodes/{nid}/activate")
    switch.append(ms)
    ms, st = call("GET", "/api/v1/status")
    status.append(ms)
    stale += st.get("active_node_id") != nid
q = lambda xs, p: sorted(xs)[min(len(xs) - 1, int(p * len(xs)))]
print(json.dumps({"switches": n, "nodes": ids,
                  "activate_ms": {"p50": round(statistics.median(switch), 3), "p99": round(q(switch, 0.99), 3), "max": round(max(switch), 3)},
                  "status_after_switch_ms": {"p50": round(statistics.median(status), 3), "p99": round(q(status, 0.99), 3)},
                  "status_showing_old_focus": stale}, indent=2))
EOF
"$HERE/target.sh" stop
