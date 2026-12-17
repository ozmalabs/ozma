#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# C6 gate: the legacy controller suite with Rust as the only state owner.
#
# The unit tests of the modules C6 turned into core clients (state,
# node_tokens, node_auth, auth, users, idp, audit_log, mesh_ca) run twice on
# a copy of controller/ and tests/ (git HEAD, or the worktree with
# OZMA_C6_FROM_WORKTREE=1):
#
#   base: plain pytest, main.py's modules owning their state (before C6);
#   core: inside the legacy worker under the real ozma-controller
#         (--legacy-asgi-app c6_app:app), with the launcher's core clients
#         and write guard installed and connected (c6_app.py, c6_plugin.py),
#         plus the C6 owner tests (test_c6_owner.py).
#
# judge.py compares them (c6-expected.json lists the tests of replaced
# Python store implementations). Everything runs in a bubblewrap sandbox
# with its own network namespace (loopback only; nothing binds 7380).
#
#   ozma-controller/gate/c6/run_c6_gate.sh [GATE_DIR]
#
# Environment: OZMA_GATE_PYTHON (pytest, pytest-asyncio, the controller's
# requirements), OZMA_GATE_SDK (ozma_capability source), OZMA_GATE_EDGE
# (ozma-controller release binary).
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "$HERE/../../.." && pwd)"
GATE="${1:-/tmp/ozma-c6-gate}"
PY="${OZMA_GATE_PYTHON:-/applications/data/projects/ozma/.venv/bin/python}"
SDK="${OZMA_GATE_SDK:-$REPO/../sdk-b2/python/ozma-capability/src}"
EDGE="${OZMA_GATE_EDGE:-$REPO/target/release/ozma-controller}"
FILES=(test_state.py test_node_token_store.py test_node_api_token_direct.py test_node_api_token_proxy.py
       test_auth.py test_users.py test_idp.py test_audit_log.py test_mesh_ca.py)
if [[ -n "${OZMA_C6_FILES+x}" ]]; then read -ra FILES <<< "$OZMA_C6_FILES"; fi
FILTER=()
if [[ -n "${OZMA_C6_K:-}" ]]; then FILTER=(-k "$OZMA_C6_K"); fi

if [[ "${OZMA_GATE_INSIDE:-}" != 1 ]]; then
    rm -rf "$GATE"
    mkdir -p "$GATE/home" "$GATE/base" "$GATE/core"
    # Two copies: the base run's state must not reach the core run.
    for copy in repo-base repo; do
        mkdir -p "$GATE/$copy"
        if [[ "${OZMA_C6_FROM_WORKTREE:-}" == 1 ]]; then
            (cd "$REPO" && git ls-files -co --exclude-standard controller tests pytest.ini | tar -cf - -T -) | tar -x -C "$GATE/$copy"
        else
            git -C "$REPO" archive HEAD controller tests pytest.ini | tar -x -C "$GATE/$copy"
        fi
    done
    exec bwrap --dev-bind / / --dev /dev --tmpfs /run --tmpfs /var/lib --dir /var/lib/ozma \
        --unshare-net --unshare-pid --die-with-parent --proc /proc \
        --setenv OZMA_GATE_INSIDE 1 "$0" "$GATE"
fi

PORT=18395
BASE="http://127.0.0.1:$PORT"
CTL="$GATE/repo/controller"
SECRET="c6-$(head -c 16 /dev/urandom | od -An -tx1 | tr -d ' \n')"
export HOME="$GATE/home" PYTHONHASHSEED=0 PYTHONDONTWRITEBYTECODE=1
ip link set lo up 2>/dev/null || true

# 1. base: plain pytest on the copy, or reuse an explicitly supplied base
# result directory from the same source revision while repairing the core gate.
if [[ -n "${OZMA_C6_BASE_RESULTS:-}" ]]; then
    for f in "${FILES[@]}"; do
        cp "$OZMA_C6_BASE_RESULTS/${f%.py}.xml" "$GATE/base/${f%.py}.xml"
    done
    echo "base results reused from $OZMA_C6_BASE_RESULTS"
else
    for f in "${FILES[@]}"; do
        (cd "$GATE/repo-base" && "$PY" -m pytest -q -p no:cacheprovider "tests/unit/controller/$f" \
            "${FILTER[@]}" --junitxml "$GATE/base/${f%.py}.xml" >"$GATE/base/${f%.py}.log" 2>&1) || true
        echo "base $f: $(tail -1 "$GATE/base/${f%.py}.log")"
    done
fi

# 2. core: the same files inside the legacy worker under the Rust core.
env OZMA_API_HOST=127.0.0.1 OZMA_C6_SECRET="$SECRET" OZMA_C6_CORE_STATE_DIR="$GATE/core-state" RUST_LOG=info OZMA_MESH_CA_ENABLED=1 OZMA_CORE_NODE_EVICTION=0 \
    PYTHONPATH="$HERE" \
    "$EDGE" --listen "127.0.0.1:$PORT" --state-dir "$GATE/core-state" \
    --python "$PY" --controller-dir "$CTL" --capability-sdk "$SDK" \
    --legacy-asgi-app c6_app:app --connect-timeout-secs 120 --stop-timeout-secs 10 \
    >"$GATE/core.log" 2>&1 &
PID=$!
for _ in $(seq 1 240); do
    "$PY" -c "import urllib.request,sys; sys.exit(0 if urllib.request.urlopen('$BASE/health', timeout=2).status == 200 else 1)" 2>/dev/null && break
    kill -0 "$PID" 2>/dev/null || { echo "ozma-controller exited"; tail -40 "$GATE/core.log"; exit 1; }
    sleep 0.5
done

job() {
    local name="$1"; shift
    "$PY" - "$BASE" "$SECRET" "$name" "$@" <<'EOF'
import json, sys, time, urllib.request
base, secret, name, *args = sys.argv[1:]
def req(method, path, body=None):
    r = urllib.request.Request(base + path, method=method, data=json.dumps(body).encode() if body is not None else None,
                               headers={'x-c6-secret': secret, 'content-type': 'application/json'})
    with urllib.request.urlopen(r, timeout=30) as resp:
        return json.loads(resp.read())
req('POST', '/__c6/run', {'name': name, 'args': args})
while True:
    j = req('GET', f'/__c6/job?name={name}')
    if j['done']:
        print(f"core {name}: exit {j['exit']}, guard refusals {len(j['violations'])}{', ' + j.get('error', '') if j.get('error') else ''}")
        break
    time.sleep(2)
EOF
}

for f in "${FILES[@]}"; do
    job "${f%.py}" -q -p no:cacheprovider -p no:faulthandler --capture=sys -c "$GATE/repo/pytest.ini" \
        --rootdir "$GATE/repo" "$GATE/repo/tests/unit/controller/$f" "${FILTER[@]}" \
        --junitxml "$GATE/core/${f%.py}.xml"
done
cp "$HERE/test_c6_owner.py" "$GATE/repo/tests/unit/controller/test_c6_owner.py"
job test_c6_owner -q -p no:cacheprovider -p no:faulthandler --capture=sys -c "$GATE/repo/pytest.ini" \
    --rootdir "$GATE/repo" "$GATE/repo/tests/unit/controller/test_c6_owner.py" --junitxml "$GATE/core/test_c6_owner.xml"

kill -TERM "$PID" 2>/dev/null || true
wait "$PID" 2>/dev/null || true
cp "$GATE/core-state/workloads/logs/legacy.log" "$GATE/worker.log" 2>/dev/null || true
grep -c "C6 guard" "$GATE/worker.log" 2>/dev/null | sed 's/^/guard refusals logged by the worker: /' || true

"$PY" "$HERE/judge.py" --base "$GATE/base" --core "$GATE/core" --expected "$HERE/c6-expected.json" \
    --report "$GATE/report.md" --controller-dir "$CTL"
