#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# C0 harness target commands for the INT-1 replay (see run_replay.sh).
#
#   target.sh reset     # stop, wipe and start a fresh target for $OZMA_REPLAY_PROFILE
#   target.sh restart   # stop (SIGTERM, ordered shutdown) and start again on the same state
#   target.sh internal  # one internal op on stdin: nodes_remove, input_route, focus_latency
#   target.sh export    # the state in the C0 (Python) layout
#   target.sh stop
#
# GATE_MODE=edge   the integrated ozma-controller (core auth, core node registry,
#                  focus, key store) serving int1_app:app as the legacy capability
# GATE_MODE=direct uvicorn serving int1_app:app (the Python reference over HTTP)
#
# Everything lives under $GATE_DIR/run-$GATE_MODE-$OZMA_REPLAY_PROFILE; the JWT
# and master keys are copied from $GATE_DIR/seed so the events and internal
# tokens stay valid across resets. Never port 7380.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
: "${GATE_DIR:?}" "${GATE_MODE:?}" "${GATE_PORT:?}" "${GATE_PY:?}" "${GATE_SDK:?}" "${GATE_EDGE:?}" "${GATE_CONTROLLER:?}" "${GATE_C1:?}"
PROFILE="${OZMA_REPLAY_PROFILE:-auth}"
RUN="$GATE_DIR/run-$GATE_MODE-$PROFILE"
PIDFILE="$GATE_DIR/target.pid"
SECRET_FILE="$GATE_DIR/seed/internal.secret"
[[ "$GATE_PORT" != 7380 ]] || { echo "refusing port 7380" >&2; exit 2; }

stop() {
    if [[ -f "$PIDFILE" ]]; then
        local pid; pid="$(cat "$PIDFILE")"
        kill -TERM "$pid" 2>/dev/null || true
        for _ in $(seq 1 300); do kill -0 "$pid" 2>/dev/null || break; sleep 0.1; done
        kill -KILL "$pid" 2>/dev/null || true
        rm -f "$PIDFILE"
    fi
}

wait_ready() {
    for _ in $(seq 1 1200); do
        if "$GATE_PY" - "$GATE_PORT" <<'EOF' 2>/dev/null; then return 0; fi
import sys, urllib.request
try:
    urllib.request.urlopen(f"http://127.0.0.1:{sys.argv[1]}/health", timeout=1)
except urllib.error.HTTPError:
    pass
EOF
        kill -0 "$(cat "$PIDFILE")" 2>/dev/null || { echo "target exited; see $RUN/target.log" >&2; tail -30 "$RUN/target.log" >&2; exit 1; }
        sleep 0.1
    done
    echo "target not ready; see $RUN/target.log" >&2
    exit 1
}

start() {
    local userbase; userbase="${PYTHONUSERBASE:-$("$GATE_PY" -m site --user-base)}"
    local -a env=(-i PATH="$PATH" HOME="$RUN/home" PYTHONUSERBASE="$userbase" LANG=C.UTF-8 PYTHONHASHSEED=0 PYTHONDONTWRITEBYTECODE=1
        OZMA_REPLAY_CONTROLLER="$GATE_CONTROLLER" PYTHONPATH="$HERE:$GATE_C1:$GATE_CONTROLLER" RUST_LOG=info
        OZMA_INT1_INTERNAL_SECRET="$(cat "$SECRET_FILE")")
    # The C0 baselines record file modes with umask 022.
    umask 022
    case "$PROFILE" in
        open) ;;
        auth) env+=(OZMA_AUTH=1 OZMA_AUTH_PASSWORD=replay-admin-password-0) ;;
        auth-fallback) env+=(OZMA_AUTH=1 OZMA_AUTH_PASSWORD=replay-admin-password-0 OZMA_NODE_API_TOKEN=replay-global-node-token-0) ;;
        *) echo "unknown profile $PROFILE" >&2; exit 2 ;;
    esac
    if [[ "$GATE_MODE" == edge ]]; then
        (cd "$RUN" && exec env "${env[@]}" "$GATE_EDGE" --listen "127.0.0.1:$GATE_PORT" --state-dir "$RUN/core" \
            --python "$GATE_PY" --controller-dir "$RUN/ctl" --capability-sdk "$GATE_SDK" \
            --legacy-asgi-app int1_app:app --connect-timeout-secs 120 --stop-timeout-secs 5) \
            >>"$RUN/target.log" 2>&1 &
    else
        (cd "$RUN/ctl" && exec env "${env[@]}" "$GATE_PY" -m uvicorn int1_app:app --host 127.0.0.1 \
            --port "$GATE_PORT" --log-level warning) >>"$RUN/target.log" 2>&1 &
    fi
    echo $! >"$PIDFILE"
    wait_ready
}

reset() {
    stop
    rm -rf "$RUN"
    mkdir -p "$RUN/ctl/state" "$RUN/core" "$RUN/home"
    chmod 0700 "$RUN/ctl/state" "$RUN/core"
    install -m 0600 "$GATE_DIR/seed/controller-jwt.key" "$GATE_DIR/seed/controller-master.key" "$RUN/ctl/state/"
    start
}

internal() {
    local op; op="$(cat)"
    "$GATE_PY" - "$GATE_PORT" "$RUN/target.log" "$SECRET_FILE" "$GATE_DIR/seed/internal.token" "$op" <<'EOF'
import json, re, sys, urllib.request
port, log, secret_file, token_file, op = sys.argv[1:]
op = json.loads(op)
if op["op"] == "nodes_remove":
    req = urllib.request.Request(f"http://127.0.0.1:{port}/__replay/internal", data=json.dumps(op).encode(),
                                 method="POST", headers={"content-type": "application/json",
                                                         "x-int1-internal": open(secret_file).read().strip(),
                                                         "authorization": "Bearer " + open(token_file).read().strip()})
    print(urllib.request.urlopen(req, timeout=30).read().decode())
elif op["op"] == "input_route":
    # The core's input-routing hook logs every route it delivers (core_nodes::RouteLog).
    ansi = re.compile(r"\x1b\[[0-9;]*m")
    text = ansi.sub("", open(log, errors="replace").read())
    lines = [l for l in text.splitlines() if "input route" in l]
    last = None
    for l in lines:
        m = re.search(r"epoch=(\d+) deliveries=(\d+) target=(.*?) input route", l) or \
            re.search(r"input route epoch=(\d+) deliveries=(\d+) target=(.*)$", l)
        if m:
            last = (int(m.group(1)), int(m.group(2)), json.loads(m.group(3)))
    if last is None:
        print(json.dumps({"epoch": None, "target": None, "deliveries": 0}))
    else:
        print(json.dumps({"epoch": last[0], "target": last[2], "deliveries": last[1]}))
else:
    print(json.dumps({"error": f"internal op {op['op']} is not available on the integrated binary"}))
EOF
}

export_state() {
    # Core mode (auth profiles): C6 owns users under <state>/core/users.json;
    # export that authoritative file fail-closed. The open profile has no
    # users file in the Python baseline either, so retain legacy observation.
    if [[ "$GATE_MODE" == edge && "$PROFILE" != open ]]; then
        "$GATE_PY" "$HERE/export_state.py" --core-users "$RUN/core/core/users.json" "$RUN/ctl"
    else
        "$GATE_PY" "$HERE/export_state.py" "$RUN/ctl"
    fi
}

case "${1:-}" in
    reset) reset ;;
    restart) stop; start ;;
    internal) internal ;;
    export) export_state ;;
    stop) stop ;;
    *) echo "usage: target.sh reset|restart|internal|export|stop" >&2; exit 2 ;;
esac
