#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# C1 gate: C0 scenarios 09 (users-scopes), 10 (auth-disabled) and 14
# (status-events) against ozma-controller --core-auth, and against the same
# Python app served directly (the reference over HTTP), then gate/check.py.
#
#   ozma-controller-auth/gate/run_gate.sh [GATE_DIR]
#
# Runs inside a bubblewrap sandbox like the B3 gate: own network namespace
# (loopback only; nothing reaches 7380 or a running controller), own PID
# namespace, minimal /dev, tmpfs /run and /var/lib. The controller is a copy
# of controller/ from HEAD; all state lives under GATE_DIR. The C0 harness,
# scenarios and baselines are read from OZMA_GATE_C0_REPO (read-only) and
# never modified; records go to GATE_DIR/{edge,direct}.
#
# Environment: OZMA_GATE_PYTHON (controller and harness interpreter: the C0
# baseline versions of FastAPI/Starlette/Pydantic, PyNaCl, httpx, websockets,
# jsonschema), OZMA_GATE_SDK (ozma_capability source), OZMA_GATE_EDGE and
# OZMA_GATE_TOOL (release binaries), OZMA_GATE_C0_REPO.
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "$HERE/../.." && pwd)"
GATE="${1:-/tmp/ozma-c1-gate}"
PY="${OZMA_GATE_PYTHON:-/usr/bin/python3}"
SDK="${OZMA_GATE_SDK:-$REPO/../sdk-b2/python/ozma-capability/src}"
EDGE="${OZMA_GATE_EDGE:-$REPO/target/release/ozma-controller}"
TOOL="${OZMA_GATE_TOOL:-$REPO/target/release/ozma-controller-auth}"
C0="${OZMA_GATE_C0_REPO:-/applications/data/projects/ozma}"
SCENARIOS=(09-users-scopes 10-auth-disabled 14-status-events)
PORT=18480

if [[ "${OZMA_GATE_INSIDE:-}" != 1 ]]; then
    rm -rf "$GATE"
    mkdir -p "$GATE/seed"
    chmod 0700 "$GATE/seed"
    git -C "$REPO" archive HEAD controller | tar -x -C "$GATE"
    # One JWT key for every run, so the event subscriber's token stays valid
    # across resets; sub "admin" is the legacy admin (valid while the legacy
    # password is configured).
    EVENTS_TOKEN="$("$TOOL" jwt-issue --state-dir "$GATE/seed" --sub admin --scopes read --expiry 86400)"
    for mode in edge direct; do
        "$PY" - "$GATE" "$mode" "$EVENTS_TOKEN" "$HERE/target.sh" "$PORT" <<'EOF'
import json, sys
gate, mode, token, target, port = sys.argv[1:]
cmd = f"GATE_MODE={mode} {target} reset"
export = f"GATE_MODE={mode} {sys.executable} {target.rsplit('/', 1)[0]}/export_state.py"
prof = lambda extra: {"base_url": f"http://127.0.0.1:{port}", "reset_cmd": cmd, "ready_timeout": 180,
                      "timeout": 30, "event_settle_seconds": 0.5, "state_export_cmd": export, **extra}
cfg = {"profiles": {"auth": prof({"events_token": token}), "open": prof({})}}
open(f"{gate}/target-{mode}.json", "w").write(json.dumps(cfg, indent=2) + "\n")
EOF
    done
    exec bwrap --dev-bind / / --dev /dev --tmpfs /run --tmpfs /var/lib \
        --unshare-net --unshare-pid --die-with-parent --proc /proc \
        --setenv OZMA_GATE_INSIDE 1 "$0" "$GATE"
fi

ip link set lo up 2>/dev/null || true
export PYTHONUSERBASE="${PYTHONUSERBASE:-$("$PY" -m site --user-base)}"
export GATE_DIR="$GATE" GATE_PORT="$PORT" GATE_PY="$PY" GATE_SDK="$SDK" GATE_EDGE="$EDGE" GATE_CONTROLLER="$GATE/controller"
# The harness must not see controller configuration from the caller.
for v in $(env | grep -o '^OZMA_[A-Z0-9_]*' | grep -v '^OZMA_GATE_INSIDE$'); do unset "$v"; done

status=0
for mode in direct edge; do
    echo "== $mode"
    GATE_MODE=$mode "$PY" "$C0/tools/controller_migration/core_replay.py" "${SCENARIOS[@]}" \
        --target-config "$GATE/target-$mode.json" --out "$GATE/$mode" || true
    GATE_MODE=$mode "$HERE/target.sh" stop
done
"$PY" "$HERE/check.py" --gate "$GATE" --expected "$HERE/expected-differences.json" \
    --baseline "$C0/docs/controller-migration/core-replay/baseline" --report "$GATE/report.md" || status=1
exit $status
