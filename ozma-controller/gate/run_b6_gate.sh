#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# B6 gate: the generic capability selection.
#
#   ozma-controller/gate/run_b6_gate.sh [GATE_DIR]
#
# 1. P1's gate, unchanged (run_p1_gate.sh), now driven by the generic
#    mechanism, into GATE_DIR/p1.
# 2. Discovery, the second capability: main.py served directly (the
#    fixture capture), then through the edge with discovery served by
#    legacy, by its Python worker (grid by the Rust worker), and by legacy
#    again; compared step by step.
# 3. HEAD and CORS: the same sample against main.py directly and against
#    the edge (grid rust-process, discovery python), each difference
#    classified.
# 4. Rollback rehearsal for discovery: legacy -> python -> legacy under
#    load, with the owner journal and a process sampler.
# 5. The legacy exclusion table against the candidates derived from main.py
#    (gen_service_map.py --check).
#
# Sandbox as P1's: unshare (user, network, PID namespace), bubblewrap down
# to the invoking user with a minimal /dev and tmpfs /run and /var/lib.
# Nothing binds 7380: the edge listens on 127.0.0.1:18380, main.py served
# directly on 127.0.0.1:18381, both inside the namespace. Each run has its
# own copy of controller/ from HEAD, state and HOME under GATE_DIR.
#
# Environment as run_p1_gate.sh, plus OZMA_B6_SKIP_P1=1 (skip step 1) and
# OZMA_GATE_MIGRATION_ROOT (checkout with tools/controller_migration and
# capabilities/, default /applications/data/projects/ozma).
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "$HERE/../.." && pwd)"
GATE="${1:-/tmp/ozma-b6-gate}"
PY="${OZMA_GATE_PYTHON:-/usr/bin/python3}"
DRIVER="${OZMA_GATE_DRIVER_PYTHON:-/applications/data/projects/ozma/.venv/bin/python}"
SDK="${OZMA_GATE_SDK:-$REPO/../sdk-b2/python/ozma-capability/src}"
BIN="${OZMA_GATE_BIN:-$REPO/target/release}"
MIGRATION="${OZMA_GATE_MIGRATION_ROOT:-/applications/data/projects/ozma}"
PASSWORD=b6-gate-password
PORT=18380
DIRECT_PORT=18381
BASE="http://127.0.0.1:$PORT"
DIRECT="http://127.0.0.1:$DIRECT_PORT"

case "${OZMA_B6_STAGE:-outer}" in
outer)
    [[ -x "$BIN/ozma-controller" && -x "$BIN/ozma-grid-capability" ]] || {
        echo "build first: cargo build --release -p ozma-controller -p ozma-grid" >&2; exit 2; }
    mkdir -p "$GATE"
    status=0
    if [[ -z "${OZMA_B6_SKIP_P1:-}" ]]; then
        "$HERE/run_p1_gate.sh" "$GATE/p1" > "$GATE/p1.log" 2>&1 || status=1
        tail -n 8 "$GATE/p1.log"
    fi
    rm -rf "$GATE/b6"
    mkdir -p "$GATE/b6"
    git -C "$REPO" archive HEAD controller | tar -x -C "$GATE/b6"
    head -c 32 /dev/urandom > "$GATE/b6/jwt.seed"
    chmod 600 "$GATE/b6/jwt.seed"
    unset http_proxy https_proxy HTTP_PROXY HTTPS_PROXY all_proxy ALL_PROXY no_proxy NO_PROXY
    env OZMA_B6_STAGE=setup OZMA_B6_UID="$(id -u)" OZMA_B6_GID="$(id -g)" \
        unshare --user --map-root-user --net --pid --fork --mount-proc "$0" "$GATE" || status=1
    "$DRIVER" "$HERE/../legacy/gen_service_map.py" --controller-dir "$GATE/b6/controller" \
        --capability-map "$MIGRATION/tools/controller_migration/capability_map.py" \
        --capabilities "$MIGRATION/capabilities" --out "$GATE/b6/service_map.generated.json" \
        --check "$HERE/../legacy/split_services.json" | tee "$GATE/b6/service-map.txt" | tail -n 1 || status=1
    grep -q 'service map check: PASS' "$GATE/b6/service-map.txt" || status=1
    exit $status
    ;;
setup)
    ip link set lo up
    exec bwrap --dev-bind / / --dev /dev --tmpfs /run --tmpfs /var/lib --dir /var/lib/ozma \
        --unshare-user --uid "$OZMA_B6_UID" --gid "$OZMA_B6_GID" --die-with-parent --proc /proc \
        --setenv OZMA_B6_STAGE inside "$0" "$GATE"
    ;;
inside) ;;
*) echo "unknown stage" >&2; exit 2 ;;
esac

G="$GATE/b6"
PID=""

prepare() {
    local dir="$G/$1"
    mkdir -p "$dir/home"
    cp -a "$G/controller" "$dir/controller"
    "$DRIVER" "$HERE/b6_gate.py" devices --out "$dir/controller/auto_configure_data"
}

wait_health() {
    local base="$1" label="$2"
    local t0=$SECONDS
    for _ in $(seq 1 480); do
        if "$DRIVER" -c "import httpx,sys; sys.exit(0 if httpx.get('$base/health', timeout=2).status_code == 200 else 1)" 2>/dev/null; then
            echo "$label ready after $((SECONDS - t0)) s"
            return 0
        fi
        kill -0 "$PID" 2>/dev/null || { echo "$label exited"; exit 1; }
        sleep 0.5
    done
    echo "$label not ready"; exit 1
}

stop_pid() {
    kill -TERM "$PID" 2>/dev/null || true
    for _ in $(seq 1 180); do
        kill -0 "$PID" 2>/dev/null || { wait "$PID" 2>/dev/null || true; return 0; }
        sleep 0.5
    done
    kill -KILL "$PID" 2>/dev/null || true
}

controller_env() {
    local dir="$1"
    echo HOME="$dir/home" OZMA_AUTH=1 OZMA_AUTH_PASSWORD=$PASSWORD OZMA_JWT_KEY_FILE="$G/jwt.seed" \
        PYTHONHASHSEED=0 NO_COLOR=1 RUST_LOG=info \
        PYTHONUSERBASE="${PYTHONUSERBASE:-$("$PY" -m site --user-base)}"
}

start_direct() {
    local dir="$G/direct"
    prepare direct
    (cd "$dir/controller" && exec env $(controller_env "$dir") OZMA_API_HOST=127.0.0.1 OZMA_API_PORT=$DIRECT_PORT \
        "$PY" main.py --virtual-only > "$dir/main.log" 2>&1) &
    PID=$!
    wait_health "$DIRECT" direct
}

start_controller() {
    local label="$1" discovery="$2" grid="$3"
    local dir="$G/$label"
    prepare "$label"
    cat > "$dir/core.json" <<EOF
{
  "capabilities": {
    "grid": {"implementation": "$grid", "rust_worker": "$BIN/ozma-grid-capability", "python": "$PY"},
    "discovery": {"implementation": "$discovery", "python": "$PY"}
  },
  "auth": {"legacy_jwt": {"enabled": true, "seed_file": "$G/jwt.seed", "bypass_subnets": ["10.200.0.0/16"]}},
  "error_profile": "legacy"
}
EOF
    env $(controller_env "$dir") "$BIN/ozma-controller" --listen "127.0.0.1:$PORT" --state-dir "$dir/core" \
        --python "$PY" --controller-dir "$dir/controller" --capability-sdk "$SDK" \
        --core-config "$dir/core.json" --connect-timeout-secs 240 -- --virtual-only > "$dir/controller.log" 2>&1 &
    PID=$!
    wait_health "$BASE" "$label (discovery $discovery, grid $grid)"
}

export P1_JWT_SEED="$G/jwt.seed" OZMA_GATE_PYTHON="$PY"
status=0

# 2 and 3: main.py served directly.
start_direct
P1_CONTROLLER_DIR="$G/direct/controller" "$DRIVER" "$HERE/b6_gate.py" series --base "$DIRECT" --label direct \
    --out "$G/direct.json" --password "$PASSWORD"
"$DRIVER" "$HERE/b6_gate.py" parity-collect --base "$DIRECT" --side direct --password "$PASSWORD" --out "$G/parity-direct.json"
stop_pid

# 2 and 3: through the edge.
for run in legacy-1:legacy:legacy python:python:rust-process legacy-2:legacy:legacy; do
    IFS=: read -r label discovery grid <<< "$run"
    start_controller "$label" "$discovery" "$grid"
    P1_CONTROLLER_DIR="$G/$label/controller" "$DRIVER" "$HERE/b6_gate.py" series --base "$BASE" --label "$label" \
        --implementation "$discovery" --log "$G/$label/controller.log" --out "$G/$label.json" --password "$PASSWORD"
    if [[ "$label" == python ]]; then
        "$DRIVER" "$HERE/b6_gate.py" parity-collect --base "$BASE" --side edge --password "$PASSWORD" --out "$G/parity-edge.json"
    fi
    stop_pid
    cp "$G/$label/core/workloads/logs/"*.log "$G/$label/" 2>/dev/null || true
done
"$DRIVER" "$HERE/b6_gate.py" compare --fixture "$G/direct.json" --runs "$G/legacy-1.json" "$G/python.json" "$G/legacy-2.json" \
    --report "$G/report-discovery.md" || status=1
"$DRIVER" "$HERE/b6_gate.py" parity --direct "$G/parity-direct.json" --edge "$G/parity-edge.json" \
    --report "$G/report-parity.md" || status=1

# 4: rollback.
start_controller rollback legacy legacy
P1_CONTROLLER_DIR="$G/rollback/controller" "$DRIVER" "$HERE/b6_gate.py" rollback --base "$BASE" --state "$G/rollback/core" \
    --log "$G/rollback/controller.log" --config "$G/rollback/core.json" --pid "$PID" \
    --out "$G/rollback.json" --password "$PASSWORD" --sequence python,legacy || status=1
stop_pid
cp "$G/rollback/core/discovery/owners.jsonl" "$G/rollback-owners.jsonl"

tail -n 1 "$G/report-discovery.md" "$G/report-parity.md" "$G/rollback.md"
exit $status
