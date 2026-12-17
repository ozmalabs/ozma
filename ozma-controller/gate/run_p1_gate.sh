#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# P1 gate: the grid fixtures through one ozma-controller edge with grid
# served by (a) the legacy capability, (b) the Python grid worker and (c)
# the Rust grid worker, then B3's node registration compatibility checks for
# each, then a rollback rehearsal rust -> python -> legacy under load.
#
#   ozma-controller/gate/run_p1_gate.sh [GATE_DIR]
#
# Sandbox (as B3's gate, plus the Desks): `unshare` gives a user, network
# and PID namespace in which the script, as namespace root, puts the Desk
# addresses 192.0.2.10-12 and a WireGuard-range source 10.200.0.5 on
# loopback and redirects their port 7380 with nftables to the Desk stubs on
# 18391-18393 (nothing binds 7380). It then drops to the invoking user in a
# bubblewrap sandbox with a minimal /dev and tmpfs /run and /var/lib. The
# controller API listens on 127.0.0.1:18380 inside the namespace. Each run
# uses its own copy of controller/ from HEAD and its own state, HOME and
# grid storage under GATE_DIR; nothing outside GATE_DIR is written.
#
# Environment: OZMA_GATE_PYTHON (controller and Python grid worker
# interpreter: controller requirements, zeroconf, jsonschema),
# OZMA_GATE_DRIVER_PYTHON (driver: httpx, aiohttp), OZMA_GATE_SDK
# (ozma_capability source), OZMA_GATE_BIN (directory with release
# ozma-controller and ozma-grid-capability).
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "$HERE/../.." && pwd)"
GATE="${1:-/tmp/ozma-p1-gate}"
PY="${OZMA_GATE_PYTHON:-/usr/bin/python3}"
DRIVER="${OZMA_GATE_DRIVER_PYTHON:-/applications/data/projects/ozma/.venv/bin/python}"
SDK="${OZMA_GATE_SDK:-$REPO/../sdk-b2/python/ozma-capability/src}"
BIN="${OZMA_GATE_BIN:-$REPO/target/release}"
PASSWORD=p1-gate-password
PORT=18380
BASE="http://127.0.0.1:$PORT"

case "${OZMA_P1_STAGE:-outer}" in
outer)
    [[ -x "$BIN/ozma-controller" && -x "$BIN/ozma-grid-capability" ]] || {
        echo "build first: cargo build --release -p ozma-controller -p ozma-grid" >&2; exit 2; }
    rm -rf "$GATE"
    mkdir -p "$GATE"
    git -C "$REPO" archive HEAD controller | tar -x -C "$GATE"
    # The legacy controller's JWT key: an operator-provisioned raw seed
    # (OZMA_JWT_KEY_FILE), which the core's shim reads too.
    head -c 32 /dev/urandom > "$GATE/jwt.seed"
    chmod 600 "$GATE/jwt.seed"
    unset http_proxy https_proxy HTTP_PROXY HTTPS_PROXY all_proxy ALL_PROXY no_proxy NO_PROXY
    exec env OZMA_P1_STAGE=setup OZMA_P1_UID="$(id -u)" OZMA_P1_GID="$(id -g)" \
        unshare --user --map-root-user --net --pid --fork --mount-proc "$0" "$GATE"
    ;;
setup)
    ip link set lo up
    for a in 192.0.2.10 192.0.2.11 192.0.2.12 10.200.0.5; do ip addr add "$a/32" dev lo; done
    nft -f - <<'EOF'
table ip p1 {
    chain out {
        type nat hook output priority -100;
        ip daddr 192.0.2.10 tcp dport 7380 dnat to 192.0.2.10:18391
        ip daddr 192.0.2.11 tcp dport 7380 dnat to 192.0.2.11:18392
        ip daddr 192.0.2.12 tcp dport 7380 dnat to 192.0.2.12:18393
    }
}
EOF
    exec bwrap --dev-bind / / --dev /dev --tmpfs /run --tmpfs /var/lib --dir /var/lib/ozma \
        --unshare-user --uid "$OZMA_P1_UID" --gid "$OZMA_P1_GID" --die-with-parent --proc /proc \
        --setenv OZMA_P1_STAGE inside "$0" "$GATE"
    ;;
inside) ;;
*) echo "unknown stage" >&2; exit 2 ;;
esac

"$DRIVER" "$HERE/desk_stub.py" 192.0.2.10:18391 192.0.2.11:18392 192.0.2.12:18393 --control 127.0.0.1:18399 \
    > "$GATE/desk-stub.log" 2>&1 &
STUB=$!
trap 'kill $STUB 2>/dev/null || true' EXIT
for _ in $(seq 1 50); do grep -q ready "$GATE/desk-stub.log" && break; sleep 0.1; done

PID=""
start_controller() {
    local label="$1" implementation="$2"
    local dir="$GATE/$label"
    mkdir -p "$dir/home"
    cp -a "$GATE/controller" "$dir/controller"
    cat > "$dir/core.json" <<EOF
{
  "grid": {
    "implementation": "$implementation",
    "rust_mode": "process",
    "rust_worker": "$BIN/ozma-grid-capability",
    "python": "$PY",
    "egress": {"grid-desks": ["192.0.2.10/32:7380", "192.0.2.11/32:7380"]},
    "mdns": true
  },
  "auth": {"legacy_jwt": {"enabled": true, "seed_file": "$GATE/jwt.seed", "bypass_subnets": ["10.200.0.0/16"]}},
  "legacy_error_bodies": true
}
EOF
    env HOME="$dir/home" OZMA_AUTH=1 OZMA_AUTH_PASSWORD=$PASSWORD OZMA_JWT_KEY_FILE="$GATE/jwt.seed" \
        PYTHONHASHSEED=0 NO_COLOR=1 RUST_LOG=info \
        PYTHONUSERBASE="${PYTHONUSERBASE:-$("$PY" -m site --user-base)}" \
        "$BIN/ozma-controller" --listen "127.0.0.1:$PORT" --state-dir "$dir/core" \
        --python "$PY" --controller-dir "$dir/controller" --capability-sdk "$SDK" \
        --core-config "$dir/core.json" --connect-timeout-secs 240 -- --virtual-only > "$dir/controller.log" 2>&1 &
    PID=$!
    local t0=$SECONDS
    for _ in $(seq 1 480); do
        if "$DRIVER" -c "import httpx,sys; sys.exit(0 if httpx.get('$BASE/health', timeout=2).status_code == 200 else 1)" 2>/dev/null; then
            echo "$label ($implementation) ready after $((SECONDS - t0)) s"
            return 0
        fi
        kill -0 "$PID" 2>/dev/null || { echo "$label exited"; tail -30 "$dir/controller.log"; exit 1; }
        sleep 0.5
    done
    echo "$label not ready"; exit 1
}

stop_controller() {
    kill -TERM "$PID" 2>/dev/null || true
    for _ in $(seq 1 180); do
        kill -0 "$PID" 2>/dev/null || { wait "$PID" 2>/dev/null || true; return 0; }
        sleep 0.5
    done
    echo "pid $PID still running after 90 s; killing" >&2
    kill -KILL "$PID" 2>/dev/null || true
}

series() {
    local label="$1" implementation="$2"
    start_controller "$label" "$implementation"
    "$DRIVER" "$HERE/gate.py" collect --base "$BASE" --out "$GATE/$label.b3.json" --token-password "$PASSWORD"
    P1_JWT_SEED="$GATE/jwt.seed" P1_CONTROLLER_DIR="$GATE/$label/controller" OZMA_GATE_PYTHON="$PY" \
        "$DRIVER" "$HERE/p1_gate.py" series --base "$BASE" --state "$GATE/$label/core" \
        --log "$GATE/$label/controller.log" --label "$label" --implementation "$implementation" \
        --out "$GATE/$label.json" --password "$PASSWORD"
    stop_controller
    cp "$GATE/$label/core/workloads/logs/"*.log "$GATE/$label/" 2>/dev/null || true
}

# Debugging: OZMA_P1_ONLY="label:implementation ..." runs just those series.
if [[ -n "${OZMA_P1_ONLY:-}" ]]; then
    for item in $OZMA_P1_ONLY; do series "${item%%:*}" "${item##*:}"; done
    exit 0
fi

series legacy-1 legacy
series python python
series rust rust
series legacy-2 legacy

status=0
"$DRIVER" "$HERE/p1_gate.py" compare --runs "$GATE/legacy-1.json" "$GATE/python.json" "$GATE/rust.json" \
    "$GATE/legacy-2.json" --report "$GATE/report-p1.md" > /dev/null || status=1
for impl in python rust; do
    "$DRIVER" "$HERE/gate.py" compare --direct-a "$GATE/legacy-1.b3.json" --edge "$GATE/$impl.b3.json" \
        --direct-b "$GATE/legacy-2.b3.json" --report "$GATE/report-b3-$impl.md" > /dev/null || status=1
done

start_controller rollback rust
P1_JWT_SEED="$GATE/jwt.seed" P1_CONTROLLER_DIR="$GATE/rollback/controller" \
    "$DRIVER" "$HERE/p1_gate.py" rollback --base "$BASE" --state "$GATE/rollback/core" \
    --log "$GATE/rollback/controller.log" --config "$GATE/rollback/core.json" --pid "$PID" \
    --out "$GATE/rollback.json" --password "$PASSWORD" --sequence python,legacy > /dev/null || status=1
stop_controller
cp "$GATE/rollback/core/grid/owners.jsonl" "$GATE/rollback-owners.jsonl"

tail -n 1 "$GATE/report-p1.md" "$GATE/report-b3-python.md" "$GATE/report-b3-rust.md" "$GATE/rollback.md"
exit $status
