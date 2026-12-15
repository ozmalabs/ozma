#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# INT-1 C0 replay: every C0 scenario (01-16) against the integrated
# ozma-controller (core auth, core node registry and focus, key store), and
# against the same Python app served directly (the reference over HTTP);
# then the C2/C3 candidate-only scenarios; then judge.py.
#
#   ozma-controller/gate/int1/run_replay.sh [GATE_DIR]
#
# Runs inside a bubblewrap sandbox like the B3 and C1 gates: own network
# namespace (loopback only; nothing reaches 7380 or a running controller),
# own PID namespace, minimal /dev, tmpfs /run and /var/lib. The controller is
# a copy of controller/ from HEAD; all state lives under GATE_DIR. The C0
# harness, scenarios and baselines are read from OZMA_GATE_C0_REPO
# (read-only) and never modified.
#
# Environment: OZMA_GATE_PYTHON (controller and harness interpreter with the
# C0 baseline library versions), OZMA_GATE_SDK (ozma_capability source),
# OZMA_GATE_EDGE and OZMA_GATE_TOOL (release binaries), OZMA_GATE_C0_REPO.
# INT1_ONLY (debugging): scenario names to replay instead of all.
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "$HERE/../../.." && pwd)"
GATE="${1:-/tmp/ozma-int1-replay}"
PY="${OZMA_GATE_PYTHON:-/usr/bin/python3}"
SDK="${OZMA_GATE_SDK:-$REPO/../sdk-b2/python/ozma-capability/src}"
EDGE="${OZMA_GATE_EDGE:-$REPO/target/release/ozma-controller}"
TOOL="${OZMA_GATE_TOOL:-$REPO/target/release/ozma-controller-auth}"
C0="${OZMA_GATE_C0_REPO:?set OZMA_GATE_C0_REPO to the checkout holding the C0 harness (tools/controller_migration, docs/controller-migration/core-replay)}"
C1="$REPO/ozma-controller-auth/gate"
PORT=18490

if [[ "${OZMA_GATE_INSIDE:-}" != 1 ]]; then
    rm -rf "$GATE"
    mkdir -p "$GATE/seed"
    chmod 0700 "$GATE/seed"
    git -C "$REPO" archive HEAD controller | tar -x -C "$GATE"
    # One JWT key for every run, so the subscriber's and the internal op's
    # tokens stay valid across resets; sub "admin" is the legacy admin
    # (valid while the legacy password is configured).
    EVENTS_TOKEN="$("$TOOL" jwt-issue --state-dir "$GATE/seed" --sub admin --scopes read --expiry 86400)"
    "$TOOL" jwt-issue --state-dir "$GATE/seed" --sub admin --scopes admin --expiry 86400 >"$GATE/seed/internal.token"
    "$PY" -c "import secrets; print(secrets.token_urlsafe(32))" >"$GATE/seed/internal.secret"
    chmod 0600 "$GATE/seed/internal.token" "$GATE/seed/internal.secret"
    for mode in edge direct; do
        "$PY" - "$GATE" "$mode" "$EVENTS_TOKEN" "$HERE/target.sh" "$PORT" <<'EOF'
import json, sys
gate, mode, token, target, port = sys.argv[1:]
cmd = lambda c: f"GATE_MODE={mode} {target} {c}"
prof = lambda extra: {"base_url": f"http://127.0.0.1:{port}", "reset_cmd": cmd("reset"), "restart_cmd": cmd("restart"),
                      "internal_cmd": cmd("internal"), "state_export_cmd": cmd("export"), "ready_timeout": 180,
                      "timeout": 30, "event_settle_seconds": 0.5, **extra}
cfg = {"$comment": f"INT-1 C0 --target-config ({mode}); written by run_replay.sh",
       "profiles": {"auth": prof({"events_token": token}), "auth-fallback": prof({"events_token": token}), "open": prof({})}}
open(f"{gate}/target-{mode}.json", "w").write(json.dumps(cfg, indent=2) + "\n")
EOF
    done
    exec bwrap --dev-bind / / --dev /dev --tmpfs /run --tmpfs /var/lib \
        --unshare-net --unshare-pid --die-with-parent --proc /proc \
        --setenv OZMA_GATE_INSIDE 1 "$0" "$GATE"
fi

ip link set lo up 2>/dev/null || true
export PYTHONUSERBASE="${PYTHONUSERBASE:-$("$PY" -m site --user-base)}"
export GATE_DIR="$GATE" GATE_PORT="$PORT" GATE_PY="$PY" GATE_SDK="$SDK" GATE_EDGE="$EDGE" GATE_CONTROLLER="$GATE/controller" GATE_C1="$C1"
export OZMA_GATE_C0_REPO="$C0"
# The harness must not see controller configuration from the caller.
for v in $(env | grep -o '^OZMA_[A-Z0-9_]*' | grep -v '^OZMA_GATE_INSIDE$\|^OZMA_GATE_C0_REPO$'); do unset "$v"; done

status=0
for mode in direct edge; do
    echo "== $mode"
    # shellcheck disable=SC2086
    GATE_MODE=$mode "$PY" "$C0/tools/controller_migration/core_replay.py" ${INT1_ONLY:-} \
        --target-config "$GATE/target-$mode.json" --out "$GATE/$mode" || true
    GATE_MODE=$mode "$HERE/target.sh" stop
done
echo "== candidate-only C2/C3 scenarios (edge)"
GATE_MODE=edge "$PY" "$HERE/judge.py" extra --harness "$C0/tools/controller_migration/core_replay.py" \
    --target-config "$GATE/target-edge.json" --scenarios "$REPO/ozma-controller-core/replay/scenarios" --out "$GATE/extra" || true
GATE_MODE=edge "$HERE/target.sh" stop
"$PY" "$HERE/judge.py" judge --gate "$GATE" --baseline "$C0/docs/controller-migration/core-replay/baseline" \
    --c2c3 "$REPO/ozma-controller-core/replay/expectations" --c1 "$C1/expected-differences.json" \
    --int1 "$HERE/expected-differences.json" --report "$GATE/report.md" || status=1
exit $status
