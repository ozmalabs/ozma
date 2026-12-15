#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# C0 harness target commands for the C1 gate (see run_gate.sh).
#
#   target.sh reset   # stop, wipe and start a fresh target for $OZMA_REPLAY_PROFILE
#   target.sh stop
#
# GATE_MODE=edge   ozma-controller --core-auth serving replay_app:app as the legacy capability
# GATE_MODE=direct uvicorn serving replay_app:app (the Python reference over HTTP)
#
# Everything lives under $GATE_DIR/run-$GATE_MODE-$OZMA_REPLAY_PROFILE; the JWT
# and master keys are copied from $GATE_DIR/seed so the events token stays valid.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
: "${GATE_DIR:?}" "${GATE_MODE:?}" "${GATE_PORT:?}" "${GATE_PY:?}" "${GATE_SDK:?}" "${GATE_EDGE:?}" "${GATE_CONTROLLER:?}"
PROFILE="${OZMA_REPLAY_PROFILE:-auth}"
RUN="$GATE_DIR/run-$GATE_MODE-$PROFILE"
PIDFILE="$GATE_DIR/target.pid"

stop() {
    if [[ -f "$PIDFILE" ]]; then
        local pid; pid="$(cat "$PIDFILE")"
        kill -TERM "$pid" 2>/dev/null || true
        for _ in $(seq 1 100); do kill -0 "$pid" 2>/dev/null || break; sleep 0.1; done
        kill -KILL "$pid" 2>/dev/null || true
        rm -f "$PIDFILE"
    fi
}

reset() {
    stop
    rm -rf "$RUN"
    mkdir -p "$RUN/ctl/state" "$RUN/core" "$RUN/home"
    chmod 0700 "$RUN/ctl/state" "$RUN/core"
    install -m 0600 "$GATE_DIR/seed/controller-jwt.key" "$GATE_DIR/seed/controller-master.key" "$RUN/ctl/state/"
    # Packages installed with `pip --user` stay visible through PYTHONUSERBASE.
    local userbase; userbase="${PYTHONUSERBASE:-$("$GATE_PY" -m site --user-base)}"
    local -a env=(-i PATH="$PATH" HOME="$RUN/home" PYTHONUSERBASE="$userbase" LANG=C.UTF-8 PYTHONHASHSEED=0 PYTHONDONTWRITEBYTECODE=1
        OZMA_REPLAY_CONTROLLER="$GATE_CONTROLLER" PYTHONPATH="$HERE:$GATE_CONTROLLER" RUST_LOG=info)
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
            --python "$GATE_PY" --controller-dir "$RUN/ctl" --capability-sdk "$GATE_SDK" --core-auth \
            --legacy-asgi-app replay_app:app --connect-timeout-secs 120 --stop-timeout-secs 5) \
            >"$RUN/target.log" 2>&1 &
    else
        (cd "$RUN/ctl" && exec env "${env[@]}" "$GATE_PY" -m uvicorn replay_app:app --host 127.0.0.1 \
            --port "$GATE_PORT" --log-level warning) >"$RUN/target.log" 2>&1 &
    fi
    echo $! >"$PIDFILE"
}

case "${1:-}" in
    reset) reset ;;
    stop) stop ;;
    *) echo "usage: target.sh reset|stop" >&2; exit 2 ;;
esac
