#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
#
# Live acceptance matrix for native QUIC, TURN relaying and kernel QUIC.
#
# This host may be unprivileged and may lack NAT/kernel facilities; the script
# is meant to be executed on a capable Linux host or a self-hosted CI runner.
# It never prints TURN secrets. Use --dry-run to inspect every command without
# changing the machine.
#
# Modes:
#   direct         existing direct-QUIC session tests (no root)
#   turn           real coturn + session/mesh relay live tests
#   nat            client/router/node namespaces, nftables masquerade, tc netem
#   mesh-failover  in-process WG/QUIC failover tests over real UDP sockets
#   kernel         kernel `quic` module + libquic live echo
#   all            every row above
#
# Outputs:
#   target/transport-live-matrix.json
#   target/transport-live-matrix.txt
#
# Exit status: 0 when no row failed (skipped optional rows are allowed),
# 1 when a row failed, 2 for usage or environment errors.

set -euo pipefail
IFS=$'\n\t'

REPO_ROOT=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
cd "$REPO_ROOT"

MODE=""
DRY_RUN=0
OUT_DIR="$REPO_ROOT/target"
JSON_FILE="$OUT_DIR/transport-live-matrix.json"
SUMMARY_FILE="$OUT_DIR/transport-live-matrix.txt"
WORK_DIR=$(mktemp -d "${TMPDIR:-/tmp}/ozma-live.XXXXXX")
ROW_FILE="$WORK_DIR/rows.tsv"
chmod 700 "$WORK_DIR"

PASS=0
FAIL=0
SKIP=0
ROOT_READY=0
SUDO=()
TURN_BACKEND=""
TURN_PID=""
TURN_CONTAINER=""
TURN_SECRET=""
TURN_USERNAME=""
TURN_PASSWORD=""
TURN_PORT="${OZMA_LIVE_TURN_PORT:-3478}"
TURN_TMP=""
TURN_LOG=""
NAT_SETUP=0
NAT_BIN=""
NAT_SERVER_PID=""
NAT_STATE="$WORK_DIR/nat-state"
NAT_DIRECT_PORT="${OZMA_LIVE_NAT_PORT:-47820}"
NS_PREFIX="ozma$$"
NS_CLI="${NS_PREFIX}-cli"
NS_NODE="${NS_PREFIX}-node"
NS_RTR="${NS_PREFIX}-rtr"
VETH_CLI="ozc$$"
VETH_NODE="ozn$$"
VETH_HOST="ozh$$"
RTR_CLI="rtr-c"
RTR_NODE="rtr-n"
RTR_HOST="rtr-h"
NFT_TABLE="ozma_live_nat"
CLI_NET="10.203.1.0/24"
NODE_NET="10.203.2.0/24"
HOST_NET="10.203.3.0/24"
CLI_IP="10.203.1.10"
NODE_IP="10.203.2.10"
RTR_CLI_IP="10.203.1.1"
RTR_NODE_IP="10.203.2.1"
TURN_IP="10.203.3.1"
RTR_HOST_IP="10.203.3.2"

usage() {
  cat <<'EOF'
Usage: scripts/transport-live-matrix.sh [--dry-run] <mode>

Modes:
  direct         Direct QUIC session tests (no root)
  turn           Real coturn + live session and mesh relay tests
  nat            Network namespaces + nftables NAT + TURN fallback
  mesh-failover  WireGuard/QUIC failover over real UDP sockets
  kernel         Kernel QUIC module + libquic live echo
  all            Run every row, collecting pass/fail per row

Options:
  --dry-run      Print commands without executing them
  -h, --help     Show this help

Environment:
  OZMA_LIVE_TURN_PORT       coturn listening port (default 3478)
  OZMA_LIVE_NAT_PORT        direct QUIC port in the NAT row (default 47820)
  OZMA_KERNEL_QUIC_LIB      path to libquic.so for the kernel row
  OZMA_LIVE_NS_PREFIX       override the network-namespace prefix
  OZMA_LIVE_KEEP=1          keep namespaces/containers for debugging

Exit status:
  0  no row failed (skipped kernel rows are allowed)
  1  at least one row failed
  2  usage or environment error
EOF
}

err() { printf 'transport-live-matrix: %s\n' "$*" >&2; }
note() { printf '== %s ==\n' "$*"; }

have() { command -v "$1" >/dev/null 2>&1; }

root() {
  if ((${#SUDO[@]})); then
    "${SUDO[@]}" "$@"
  else
    "$@"
  fi
}

require_root() {
  if ((ROOT_READY)); then
    return 0
  fi
  if [[ "$(id -u)" -eq 0 ]]; then
    SUDO=()
    ROOT_READY=1
    return 0
  fi
  if ! have sudo || ! sudo -n true >/dev/null 2>&1; then
    err "root or passwordless sudo is required for this mode"
    return 1
  fi
  SUDO=(sudo -n)
  ROOT_READY=1
}

require_cmd() {
  local command_name=$1
  if ! have "$command_name"; then
    err "missing required command: $command_name"
    return 1
  fi
}

sdk_present() {
  if [[ ! -f sdk/spec/proto/ozma/v1/transport.proto ]]; then
    err "sdk submodule missing; run: git submodule update --init --recursive sdk"
    return 1
  fi
  if git submodule status -- sdk 2>/dev/null | grep -q '^-'; then
    err "sdk submodule is not initialized; run: git submodule update --init --recursive sdk"
    return 1
  fi
}

global_checks() {
  if [[ "$(uname -s)" != "Linux" ]]; then
    err "this matrix requires Linux (found $(uname -s))"
    return 1
  fi
  require_cmd cargo || return 1
  require_cmd git || return 1
  sdk_present || return 1
}

turn_backend_checks() {
  if [[ -n "$TURN_BACKEND" ]]; then
    return 0
  fi
  if have docker && docker info >/dev/null 2>&1; then
    TURN_BACKEND=docker
    return 0
  fi
  if have turnserver; then
    TURN_BACKEND=local
    return 0
  fi
  err "neither an accessible Docker daemon nor a local 'turnserver' is available"
  err "install Docker (coturn/coturn is pulled on demand) or coturn's turnserver"
  return 1
}

require_turn_tools() {
  require_cmd openssl || return 1
  require_cmd base64 || return 1
  require_cmd ss || return 1
  require_cmd mktemp || return 1
  turn_backend_checks || return 1
}

cleanup_turn() {
  if [[ -n "$TURN_CONTAINER" ]]; then
    docker rm -f "$TURN_CONTAINER" >/dev/null 2>&1 || true
    TURN_CONTAINER=""
  fi
  if [[ -n "$TURN_PID" ]]; then
    kill "$TURN_PID" >/dev/null 2>&1 || true
    wait "$TURN_PID" >/dev/null 2>&1 || true
    TURN_PID=""
  fi
  if [[ -n "$TURN_TMP" && -d "$TURN_TMP" ]]; then
    rm -rf "$TURN_TMP"
    TURN_TMP=""
  fi
}

stop_turn() {
  cleanup_turn
  unset OZMA_TURN_USERNAME OZMA_TURN_PASSWORD
  unset OZMA_MESH_RELAY_USERNAME OZMA_MESH_RELAY_PASSWORD
}

stop_nat_server() {
  if [[ -n "$NAT_SERVER_PID" ]]; then
    kill -- "-$NAT_SERVER_PID" >/dev/null 2>&1 || kill "$NAT_SERVER_PID" >/dev/null 2>&1 || true
    wait "$NAT_SERVER_PID" >/dev/null 2>&1 || true
    NAT_SERVER_PID=""
  fi
}

cleanup_nat() {
  stop_nat_server
  if ((NAT_SETUP)); then
    root ip netns del "$NS_CLI" >/dev/null 2>&1 || true
    root ip netns del "$NS_NODE" >/dev/null 2>&1 || true
    root ip netns del "$NS_RTR" >/dev/null 2>&1 || true
    root ip link del "$VETH_HOST" >/dev/null 2>&1 || true
    NAT_SETUP=0
  fi
}

cleanup() {
  set +e
  if [[ "${OZMA_LIVE_KEEP:-0}" != "1" ]]; then
    cleanup_nat
    cleanup_turn
  fi
  if ((FAIL > 0)); then
    mkdir -p "$OUT_DIR/transport-live-logs"
    cp -a "$WORK_DIR"/. "$OUT_DIR/transport-live-logs/" 2>/dev/null || true
  fi
  rm -rf "$WORK_DIR"
}
trap cleanup EXIT
trap 'exit 130' INT TERM

record_row() {
  local name=$1 status=$2 detail=$3 duration=${4:-0}
  case "$status" in
    pass) PASS=$((PASS + 1)) ;;
    fail) FAIL=$((FAIL + 1)) ;;
    skip) SKIP=$((SKIP + 1)) ;;
    planned) ;;
    *) err "unknown row status: $status"; return 1 ;;
  esac
  printf '%s\t%s\t%s\t%s\n' "$name" "$status" "$detail" "$duration" >>"$ROW_FILE"
  printf '%-24s %-4s %5ss  %s\n' "$name" "$status" "$duration" "$detail"
}

elapsed_since() {
  local start=$1
  echo $((SECONDS - start))
}

run_cmd() {
  if ((DRY_RUN)); then
    printf '[dry-run]'
    printf ' %q' "$@"
    printf '\n'
    return 0
  fi
  "$@"
}

run_logged() {
  local log=$1
  shift
  if ((DRY_RUN)); then
    printf '[dry-run]'
    printf ' %q' "$@"
    printf ' > %s 2>&1\n' "$log"
    return 0
  fi
  "$@" 2>&1 | tee -a "$log"
  return "${PIPESTATUS[0]}"
}

json_escape() {
  local value=$1
  value=${value//\\/\\\\}
  value=${value//\"/\\\"}
  value=${value//$'\n'/\\n}
  value=${value//$'\t'/\\t}
  printf '%s' "$value"
}

write_outputs() {
  mkdir -p "$OUT_DIR"
  {
    printf 'Transport live matrix — %s\n' "$(date -u '+%Y-%m-%dT%H:%M:%SZ')"
    printf 'host: %s\n' "$(uname -n)"
    printf 'mode: %s\n\n' "$MODE"
    printf '%-24s %-4s %7s  %s\n' "row" "state" "time" "detail"
    while IFS=$'\t' read -r name status detail duration; do
      printf '%-24s %-4s %6ss  %s\n' "$name" "$status" "$duration" "$detail"
    done <"$ROW_FILE"
    printf '\npassed=%d failed=%d skipped=%d\n' "$PASS" "$FAIL" "$SKIP"
  } | tee "$SUMMARY_FILE"

  {
    printf '{\n'
    printf '  "generated_at": "%s",\n' "$(date -u '+%Y-%m-%dT%H:%M:%SZ')"
    printf '  "host": "%s",\n' "$(json_escape "$(uname -n)")"
    printf '  "mode": "%s",\n' "$(json_escape "$MODE")"
    printf '  "rows": [\n'
    local first=1
    while IFS=$'\t' read -r name status detail duration; do
      if ((first)); then first=0; else printf ',\n'; fi
      printf '    {"name": "%s", "status": "%s", "detail": "%s", "duration_seconds": %s}' \
        "$(json_escape "$name")" "$(json_escape "$status")" \
        "$(json_escape "$detail")" "$duration"
    done <"$ROW_FILE"
    printf '\n  ],\n'
    printf '  "summary": {"passed": %d, "failed": %d, "skipped": %d}\n' "$PASS" "$FAIL" "$SKIP"
    printf '}\n'
  } >"$JSON_FILE"
}

write_turn_config() {
  local bind_ip=$1 relay_ip=$2
  TURN_TMP=$(mktemp -d "${TMPDIR:-/tmp}/ozma-coturn.XXXXXX") || return 1
  chmod 700 "$TURN_TMP" || return 1
  TURN_LOG="$TURN_TMP/coturn.log"
  TURN_SECRET=$(openssl rand -hex 32) || return 1
  local conf="$TURN_TMP/turnserver.conf"
  {
    printf 'listening-port=%s\n' "$TURN_PORT"
    printf 'listening-ip=%s\n' "$bind_ip"
    printf 'relay-ip=%s\n' "$relay_ip"
    printf 'fingerprint\n'
    printf 'use-auth-secret\n'
    printf 'static-auth-secret=%s\n' "$TURN_SECRET"
    printf 'realm=ozma.live\n'
    printf 'no-tls\n'
    printf 'allow-loopback-peers\n'
    printf 'stale-nonce=600\n'
    printf 'min-port=49160\n'
    printf 'max-port=49200\n'
    printf 'simple-log\n'
    printf 'log-file=stdout\n'
  } >"$conf"
  # The coturn image runs as `nobody`; the file must be readable inside the
  # container while the 0700 parent directory keeps it private on the host.
  chmod 644 "$conf"
  # TURN REST credentials: username is "<expiry>:<label>"; the password is
  # base64(HMAC-SHA1(secret, username)). Short-lived and never echoed.
  local expiry
  expiry=$(( $(date +%s) + 3600 ))
  TURN_USERNAME="${expiry}:ozma-live"
  TURN_PASSWORD=$(printf '%s' "$TURN_USERNAME" | openssl dgst -sha1 -hmac "$TURN_SECRET" -binary | base64 | tr -d '\n') || return 1
}

wait_for_turn_port() {
  local attempt
  for attempt in {1..120}; do
    if ss -lun 2>/dev/null | awk '{print $4}' | grep -qE "[:.]${TURN_PORT}$"; then
      return 0
    fi
    if [[ -n "$TURN_CONTAINER" ]] && ! docker inspect -f '{{.State.Running}}' "$TURN_CONTAINER" 2>/dev/null | grep -q true; then
      err "coturn container exited before listening"
      docker logs "$TURN_CONTAINER" 2>&1 | tail -n 40 >&2 || true
      return 1
    fi
    if [[ -n "$TURN_PID" ]] && ! kill -0 "$TURN_PID" 2>/dev/null; then
      err "turnserver exited before listening"
      tail -n 40 "$TURN_LOG" >&2 2>/dev/null || true
      return 1
    fi
    sleep 0.5
  done
  err "coturn did not listen on UDP/${TURN_PORT} within 60s"
  return 1
}

start_turn() {
  local bind_ip=$1 relay_ip=$2
  cleanup_turn
  if ss -lun 2>/dev/null | awk '{print $4}' | grep -qE "[:.]${TURN_PORT}$"; then
    err "UDP/${TURN_PORT} is already in use; set OZMA_LIVE_TURN_PORT"
    return 1
  fi
  write_turn_config "$bind_ip" "$relay_ip" || return 1

  if [[ "$TURN_BACKEND" == "docker" ]]; then
    TURN_CONTAINER="ozma-live-turn-$$"
    if ! docker run --rm -d --name "$TURN_CONTAINER" --network host --pull=missing \
      -v "$TURN_TMP/turnserver.conf:/etc/coturn/turnserver.conf:ro" \
      coturn/coturn -c /etc/coturn/turnserver.conf >/dev/null; then
      err "failed to start the coturn container (is the image pullable?)"
      return 1
    fi
  else
    turnserver -c "$TURN_TMP/turnserver.conf" >"$TURN_LOG" 2>&1 &
    TURN_PID=$!
  fi

  if ! wait_for_turn_port; then
    return 1
  fi

  export OZMA_LIVE_TURN=1
  export OZMA_TURN_SERVERS="turn:${bind_ip}:${TURN_PORT}?transport=udp"
  export OZMA_STUN_SERVERS="stun:${bind_ip}:${TURN_PORT}"
  export OZMA_TURN_USERNAME="$TURN_USERNAME"
  export OZMA_TURN_PASSWORD="$TURN_PASSWORD"
  export OZMA_MESH_RELAY="$OZMA_TURN_SERVERS"
  export OZMA_MESH_RELAY_USERNAME="$TURN_USERNAME"
  export OZMA_MESH_RELAY_PASSWORD="$TURN_PASSWORD"
  note "coturn ready on ${bind_ip}:${TURN_PORT} via ${TURN_BACKEND} (credentials redacted)"
}

secrets_absent() {
  local target
  for target in "$@"; do
    [[ -e "$target" ]] || continue
    if [[ -n "$TURN_PASSWORD" ]] && grep -RqF -- "$TURN_PASSWORD" "$target" 2>/dev/null; then
      return 1
    fi
    if [[ -n "$TURN_SECRET" ]] && grep -RqF -- "$TURN_SECRET" "$target" 2>/dev/null; then
      return 1
    fi
  done
  return 0
}

mode_direct() {
  note "direct"
  local start=$SECONDS
  if ((DRY_RUN)); then
    run_cmd cargo test -p ozma-transport --test quic_loopback -- --nocapture
    run_cmd cargo test -p ozma-client --test quic_session -- --nocapture
    record_row "direct" "planned" "direct QUIC loopback + native client session" 0
    return 0
  fi
  if ! global_checks; then
    record_row "direct" "fail" "prerequisites: Linux/cargo/git/sdk" "$(elapsed_since "$start")"
    return 0
  fi
  local log="$WORK_DIR/direct.log"
  if run_logged "$log" cargo test -p ozma-transport --test quic_loopback -- --nocapture \
    && run_logged "$log" cargo test -p ozma-client --test quic_session -- --nocapture; then
    record_row "direct" "pass" "direct QUIC loopback + native client session" "$(elapsed_since "$start")"
  else
    record_row "direct" "fail" "direct QUIC tests failed; see output above" "$(elapsed_since "$start")"
  fi
}

mode_turn() {
  note "turn"
  local start=$SECONDS
  if ((DRY_RUN)); then
    printf '[dry-run] mktemp -d /tmp/ozma-coturn.XXXXXX\n'
    printf '[dry-run] openssl rand -hex 32 > <turnserver.conf static-auth-secret>\n'
    printf '[dry-run] TURN_USERNAME=<expiry>:ozma-live; TURN_PASSWORD=base64(HMAC-SHA1(secret, username))\n'
    printf '[dry-run] docker run --rm -d --name ozma-live-turn-<pid> --network host --pull=missing \\\n'
    printf '  -v <tmp>/turnserver.conf:/etc/coturn/turnserver.conf:ro coturn/coturn -c /etc/coturn/turnserver.conf\n'
    printf '[dry-run] # or: turnserver -c <tmp>/turnserver.conf\n'
    printf '[dry-run] export OZMA_LIVE_TURN=1 OZMA_TURN_SERVERS=turn:127.0.0.1:3478?transport=udp\n'
    printf '[dry-run] export OZMA_STUN_SERVERS=stun:127.0.0.1:3478 OZMA_TURN_USERNAME=<...> OZMA_TURN_PASSWORD=<redacted>\n'
    printf '[dry-run] export OZMA_MESH_RELAY=<same> OZMA_MESH_RELAY_USERNAME=<...> OZMA_MESH_RELAY_PASSWORD=<redacted>\n'
    run_cmd cargo test -p ozma-transport --features turn --test live_turn -- --ignored --nocapture
    run_cmd cargo test -p ozma-mesh --test live_turn -- --ignored --nocapture
    record_row "turn/live-session" "planned" "real coturn, session QUIC echo" 0
    record_row "turn/live-mesh" "planned" "real coturn, mesh QUIC tunnel" 0
    record_row "turn/stun" "planned" "real coturn STUN binding" 0
    return 0
  fi
  if ! global_checks || ! require_turn_tools; then
    record_row "turn" "fail" "prerequisites: cargo, openssl, ss, docker|turnserver, sdk" "$(elapsed_since "$start")"
    return 0
  fi
  if ! start_turn 127.0.0.1 127.0.0.1; then
    record_row "turn" "fail" "coturn did not start; check port ${TURN_PORT}" "$(elapsed_since "$start")"
    stop_turn
    return 0
  fi

  local log="$WORK_DIR/turn.log"
  local row_start

  row_start=$SECONDS
  if run_logged "$log" cargo test -p ozma-transport --features turn --test live_turn \
    -- --ignored --nocapture live_session_quic_echo_over_a_real_turn_server; then
    record_row "turn/live-session" "pass" "session echo through two real coturn allocations" "$(elapsed_since "$row_start")"
  else
    record_row "turn/live-session" "fail" "session echo through real coturn failed" "$(elapsed_since "$row_start")"
  fi

  row_start=$SECONDS
  if run_logged "$log" cargo test -p ozma-transport --features turn --test live_turn \
    -- --ignored --nocapture live_stun_binding_reports_a_mapped_address; then
    record_row "turn/stun" "pass" "STUN binding against coturn" "$(elapsed_since "$row_start")"
  else
    record_row "turn/stun" "fail" "STUN binding against coturn failed" "$(elapsed_since "$row_start")"
  fi

  row_start=$SECONDS
  if run_logged "$log" cargo test -p ozma-mesh --test live_turn \
    -- --ignored --nocapture live_mesh_quic_tunnel_forms_through_a_real_turn_server; then
    record_row "turn/live-mesh" "pass" "mesh tunnel through real coturn" "$(elapsed_since "$row_start")"
  else
    record_row "turn/live-mesh" "fail" "mesh tunnel through real coturn failed" "$(elapsed_since "$row_start")"
  fi

  row_start=$SECONDS
  if secrets_absent "$WORK_DIR" "${TURN_LOG:-}"; then
    record_row "turn/secret-hygiene" "pass" "TURN password and static secret absent from logs" "$(elapsed_since "$row_start")"
  else
    record_row "turn/secret-hygiene" "fail" "TURN credentials appeared in command/test output" "$(elapsed_since "$row_start")"
  fi

  stop_turn
}

setup_nat_namespaces() {
  root ip netns add "$NS_CLI" || return 1
  NAT_SETUP=1
  root ip netns add "$NS_NODE" || return 1
  root ip netns add "$NS_RTR" || return 1

  root ip link add "$VETH_CLI" type veth peer name "$RTR_CLI" || return 1
  root ip link set "$VETH_CLI" netns "$NS_CLI" || return 1
  root ip link set "$RTR_CLI" netns "$NS_RTR" || return 1
  root ip link add "$VETH_NODE" type veth peer name "$RTR_NODE" || return 1
  root ip link set "$VETH_NODE" netns "$NS_NODE" || return 1
  root ip link set "$RTR_NODE" netns "$NS_RTR" || return 1
  root ip link add "$VETH_HOST" type veth peer name "$RTR_HOST" || return 1
  root ip link set "$RTR_HOST" netns "$NS_RTR" || return 1

  root ip link set "$VETH_HOST" up || return 1
  root ip addr add "${TURN_IP}/24" dev "$VETH_HOST" || return 1

  root ip netns exec "$NS_CLI" ip link set lo up || return 1
  root ip netns exec "$NS_CLI" ip addr add "${CLI_IP}/24" dev "$VETH_CLI" || return 1
  root ip netns exec "$NS_CLI" ip link set "$VETH_CLI" up || return 1
  root ip netns exec "$NS_CLI" ip route add default via "$RTR_CLI_IP" || return 1

  root ip netns exec "$NS_NODE" ip link set lo up || return 1
  root ip netns exec "$NS_NODE" ip addr add "${NODE_IP}/24" dev "$VETH_NODE" || return 1
  root ip netns exec "$NS_NODE" ip link set "$VETH_NODE" up || return 1
  root ip netns exec "$NS_NODE" ip route add default via "$RTR_NODE_IP" || return 1

  root ip netns exec "$NS_RTR" ip link set lo up || return 1
  root ip netns exec "$NS_RTR" ip addr add "${RTR_CLI_IP}/24" dev "$RTR_CLI" || return 1
  root ip netns exec "$NS_RTR" ip link set "$RTR_CLI" up || return 1
  root ip netns exec "$NS_RTR" ip addr add "${RTR_NODE_IP}/24" dev "$RTR_NODE" || return 1
  root ip netns exec "$NS_RTR" ip link set "$RTR_NODE" up || return 1
  root ip netns exec "$NS_RTR" ip addr add "${RTR_HOST_IP}/24" dev "$RTR_HOST" || return 1
  root ip netns exec "$NS_RTR" ip link set "$RTR_HOST" up || return 1
  root ip netns exec "$NS_RTR" sysctl -qw net.ipv4.ip_forward=1 || return 1

  root ip netns exec "$NS_RTR" nft add table inet "$NFT_TABLE" || return 1
  root ip netns exec "$NS_RTR" nft add chain inet "$NFT_TABLE" post \
    '{ type nat hook postrouting priority srcnat; policy accept; }' || return 1
  root ip netns exec "$NS_RTR" nft add rule inet "$NFT_TABLE" post \
    ip saddr "$CLI_NET" oifname "$RTR_NODE" masquerade || return 1
  root ip netns exec "$NS_RTR" nft add rule inet "$NFT_TABLE" post \
    ip saddr "$NODE_NET" oifname "$RTR_CLI" masquerade || return 1
  root ip netns exec "$NS_RTR" nft add rule inet "$NFT_TABLE" post \
    ip saddr "$CLI_NET" oifname "$RTR_HOST" masquerade || return 1
  root ip netns exec "$NS_RTR" nft add rule inet "$NFT_TABLE" post \
    ip saddr "$NODE_NET" oifname "$RTR_HOST" masquerade || return 1
  root ip netns exec "$NS_RTR" nft add chain inet "$NFT_TABLE" forward \
    '{ type filter hook forward priority 0; policy accept; }' || return 1

  # Real path latency/loss facilities are part of the row; the relayed QUIC
  # MTU still has to remain inside the TURN datagram budget.
  root ip netns exec "$NS_RTR" tc qdisc add dev "$RTR_CLI" root netem delay 10ms || return 1
  root ip netns exec "$NS_RTR" tc qdisc add dev "$RTR_NODE" root netem delay 10ms || return 1
}

block_direct_port() {
  root ip netns exec "$NS_RTR" nft add rule inet "$NFT_TABLE" forward \
    ip saddr "$CLI_NET" ip daddr "$NODE_IP" udp dport "$NAT_DIRECT_PORT" drop
}

unblock_direct_port() {
  root ip netns exec "$NS_RTR" nft flush chain inet "$NFT_TABLE" forward || true
}

build_nat_binary() {
  local output
  if ! output=$(cargo test -p ozma-transport --features turn --test live_nat --no-run 2>&1); then
    printf '%s\n' "$output" >&2
    return 1
  fi
  NAT_BIN=$(printf '%s\n' "$output" \
    | sed -n 's/^[[:space:]]*Executable tests\/live_nat\.rs (\(.*\))$/\1/p' \
    | tail -n 1)
  if [[ -z "$NAT_BIN" || ! -x "$NAT_BIN" ]]; then
    err "could not locate the compiled live_nat test binary"
    return 1
  fi
}

start_nat_server() {
  local role=$1 log=$2
  local -a relay_env=()
  if [[ -n "${TURN_USERNAME:-}" ]]; then
    relay_env=(
      OZMA_LIVE_TURN=1
      "OZMA_TURN_SERVERS=${OZMA_TURN_SERVERS:-}"
      "OZMA_STUN_SERVERS=${OZMA_STUN_SERVERS:-}"
      "OZMA_TURN_USERNAME=${TURN_USERNAME}"
      "OZMA_TURN_PASSWORD=${TURN_PASSWORD}"
    )
  fi
  rm -f "$NAT_STATE/direct.addr" "$NAT_STATE/relay.addr" "$NAT_STATE/cert.der"
  if ((${#SUDO[@]})); then
    setsid "${SUDO[@]}" ip netns exec "$NS_NODE" env "${relay_env[@]}" \
      OZMA_LIVE_NAT_ROLE="$role" OZMA_LIVE_NAT_STATE="$NAT_STATE" \
      OZMA_LIVE_NAT_PORT="$NAT_DIRECT_PORT" OZMA_LIVE_NAT_ADVERTISE_IP="$NODE_IP" \
      "$NAT_BIN" --ignored --nocapture --test-threads=1 live_nat_role \
      >"$log" 2>&1 &
  else
    setsid ip netns exec "$NS_NODE" env "${relay_env[@]}" \
      OZMA_LIVE_NAT_ROLE="$role" OZMA_LIVE_NAT_STATE="$NAT_STATE" \
      OZMA_LIVE_NAT_PORT="$NAT_DIRECT_PORT" OZMA_LIVE_NAT_ADVERTISE_IP="$NODE_IP" \
      "$NAT_BIN" --ignored --nocapture --test-threads=1 live_nat_role \
      >"$log" 2>&1 &
  fi
  NAT_SERVER_PID=$!
}

wait_for_nat_state() {
  local name=$1
  local attempt
  for attempt in {1..300}; do
    if [[ -f "$NAT_STATE/$name" ]]; then
      return 0
    fi
    if [[ -n "$NAT_SERVER_PID" ]] && ! kill -0 "$NAT_SERVER_PID" 2>/dev/null; then
      err "NAT server role exited before publishing $name"
      return 1
    fi
    sleep 0.2
  done
  err "timed out waiting for NAT state $name"
  return 1
}

run_nat_client() {
  local role=$1 log=$2
  local -a relay_env=()
  if [[ -n "${TURN_USERNAME:-}" ]]; then
    relay_env=(
      OZMA_LIVE_TURN=1
      "OZMA_TURN_SERVERS=${OZMA_TURN_SERVERS:-}"
      "OZMA_STUN_SERVERS=${OZMA_STUN_SERVERS:-}"
      "OZMA_TURN_USERNAME=${TURN_USERNAME}"
      "OZMA_TURN_PASSWORD=${TURN_PASSWORD}"
    )
  fi
  if ((${#SUDO[@]})); then
    "${SUDO[@]}" ip netns exec "$NS_CLI" env "${relay_env[@]}" \
      OZMA_LIVE_NAT_ROLE="$role" OZMA_LIVE_NAT_STATE="$NAT_STATE" \
      OZMA_LIVE_NAT_PORT="$NAT_DIRECT_PORT" \
      "$NAT_BIN" --ignored --nocapture --test-threads=1 live_nat_role 2>&1 | tee -a "$log"
    return "${PIPESTATUS[0]}"
  fi
  ip netns exec "$NS_CLI" env "${relay_env[@]}" \
    OZMA_LIVE_NAT_ROLE="$role" OZMA_LIVE_NAT_STATE="$NAT_STATE" \
    OZMA_LIVE_NAT_PORT="$NAT_DIRECT_PORT" \
    "$NAT_BIN" --ignored --nocapture --test-threads=1 live_nat_role 2>&1 | tee -a "$log"
  return "${PIPESTATUS[0]}"
}

mode_nat() {
  note "nat"
  local start=$SECONDS
  if ((DRY_RUN)); then
    printf '[dry-run] ip netns add %s; ip netns add %s; ip netns add %s\n' "$NS_CLI" "$NS_NODE" "$NS_RTR"
    printf '[dry-run] ip link add %s/... veth pairs; addresses %s, %s, %s\n' "$VETH_CLI" "$CLI_NET" "$NODE_NET" "$HOST_NET"
    printf '[dry-run] ip netns exec %s sysctl -w net.ipv4.ip_forward=1\n' "$NS_RTR"
    printf '[dry-run] ip netns exec %s nft add table inet %s\n' "$NS_RTR" "$NFT_TABLE"
    printf '[dry-run] ip netns exec %s nft add rule inet %s post ip saddr %s oifname %s masquerade\n' "$NS_RTR" "$NFT_TABLE" "$CLI_NET" "$RTR_NODE"
    printf '[dry-run] ip netns exec %s nft add rule inet %s post ip saddr %s oifname %s masquerade\n' "$NS_RTR" "$NFT_TABLE" "$NODE_NET" "$RTR_CLI"
    printf '[dry-run] ip netns exec %s nft add rule inet %s post ip saddr %s oifname %s masquerade\n' "$NS_RTR" "$NFT_TABLE" "$CLI_NET" "$RTR_HOST"
    printf '[dry-run] ip netns exec %s nft add rule inet %s post ip saddr %s oifname %s masquerade\n' "$NS_RTR" "$NFT_TABLE" "$NODE_NET" "$RTR_HOST"
    printf '[dry-run] ip netns exec %s tc qdisc add dev %s root netem delay 10ms (and %s)\n' "$NS_RTR" "$RTR_CLI" "$RTR_NODE"
    printf '[dry-run] coturn --listening-ip=%s --relay-ip=%s (same secret flow as turn)\n' "$TURN_IP" "$TURN_IP"
    printf '[dry-run] cargo test -p ozma-transport --features turn --test live_nat --no-run\n'
    printf '[dry-run] ip netns exec %s <live_nat binary> --ignored live_nat_role  # server-direct\n' "$NS_NODE"
    printf '[dry-run] ip netns exec %s <live_nat binary> --ignored live_nat_role  # client-direct\n' "$NS_CLI"
    printf '[dry-run] ip netns exec %s nft add rule inet %s forward ip daddr %s udp dport %s drop\n' "$NS_RTR" "$NFT_TABLE" "$NODE_IP" "$NAT_DIRECT_PORT"
    printf '[dry-run] ip netns exec %s <live_nat binary> --ignored live_nat_role  # client-direct-blocked (must fail)\n' "$NS_CLI"
    printf '[dry-run] ip netns exec %s <live_nat binary> --ignored live_nat_role  # server-relay / client-relay\n' "$NS_NODE"
    record_row "nat/direct" "planned" "direct QUIC through masquerading router" 0
    record_row "nat/blocked" "planned" "direct QUIC dropped by nftables" 0
    record_row "nat/turn" "planned" "TURN-relayed QUIC with direct blocked" 0
    return 0
  fi
  if ! global_checks || ! require_root || ! require_turn_tools \
    || ! require_cmd ip || ! require_cmd nft || ! require_cmd tc \
    || ! require_cmd setsid; then
    record_row "nat" "fail" "prerequisites: root/sudo, ip, nft, tc, docker|turnserver, sdk" "$(elapsed_since "$start")"
    return 0
  fi
  if ! build_nat_binary; then
    record_row "nat" "fail" "could not build the live_nat test binary" "$(elapsed_since "$start")"
    return 0
  fi
  if ! setup_nat_namespaces; then
    record_row "nat" "fail" "could not create the namespace/NAT topology" "$(elapsed_since "$start")"
    cleanup_nat
    return 0
  fi
  mkdir -p "$NAT_STATE"
  if ! start_turn "$TURN_IP" "$TURN_IP"; then
    record_row "nat" "fail" "coturn did not start on ${TURN_IP}" "$(elapsed_since "$start")"
    cleanup_nat
    stop_turn
    return 0
  fi

  local log="$WORK_DIR/nat.log"
  local row_start

  # 1. Direct QUIC through the masquerading router.
  row_start=$SECONDS
  start_nat_server "server-direct" "$WORK_DIR/nat-direct-server.log"
  if wait_for_nat_state "direct.addr" && run_nat_client "client-direct" "$log"; then
    record_row "nat/direct" "pass" "direct QUIC through nftables masquerade" "$(elapsed_since "$row_start")"
  else
    record_row "nat/direct" "fail" "direct QUIC through NAT failed" "$(elapsed_since "$row_start")"
  fi
  stop_nat_server

  # 2. Direct path must stop working when the router drops the QUIC port.
  row_start=$SECONDS
  start_nat_server "server-direct" "$WORK_DIR/nat-blocked-server.log"
  if wait_for_nat_state "direct.addr"; then
    if ! block_direct_port; then
      record_row "nat/blocked" "fail" "could not install the nftables drop rule" "$(elapsed_since "$row_start")"
    elif run_nat_client "client-direct-blocked" "$log"; then
      record_row "nat/blocked" "pass" "direct QUIC is dropped by nftables" "$(elapsed_since "$row_start")"
    else
      record_row "nat/blocked" "fail" "direct QUIC still connected while nftables dropped it" "$(elapsed_since "$row_start")"
    fi
    unblock_direct_port
  else
    record_row "nat/blocked" "fail" "blocked-path server did not become ready" "$(elapsed_since "$row_start")"
  fi
  stop_nat_server

  # 3. Relay fallback with the direct path still blocked.
  row_start=$SECONDS
  if ! block_direct_port; then
    record_row "nat/turn" "fail" "could not install the nftables drop rule" "$(elapsed_since "$row_start")"
  else
    start_nat_server "server-relay" "$WORK_DIR/nat-relay-server.log"
    if wait_for_nat_state "relay.addr" && run_nat_client "client-relay" "$log"; then
      record_row "nat/turn" "pass" "TURN-relayed QUIC with direct UDP blocked" "$(elapsed_since "$row_start")"
    else
      record_row "nat/turn" "fail" "TURN fallback failed with direct UDP blocked" "$(elapsed_since "$row_start")"
    fi
    stop_nat_server
  fi
  unblock_direct_port

  secrets_absent "$WORK_DIR" "${TURN_LOG:-}" \
    && record_row "nat/secret-hygiene" "pass" "TURN credentials absent from NAT logs" 0 \
    || record_row "nat/secret-hygiene" "fail" "TURN credentials appeared in NAT logs" 0

  stop_turn
  cleanup_nat
}

mode_mesh_failover() {
  note "mesh-failover"
  local start=$SECONDS
  if ((DRY_RUN)); then
    run_cmd cargo test -p ozma-mesh --test transport_failover -- --nocapture
    record_row "mesh-failover" "planned" "WG failure drains, QUIC takes over, packets continue" 0
    return 0
  fi
  if ! global_checks; then
    record_row "mesh-failover" "fail" "prerequisites: Linux/cargo/git/sdk" "$(elapsed_since "$start")"
    return 0
  fi
  local log="$WORK_DIR/mesh-failover.log"
  if run_logged "$log" cargo test -p ozma-mesh --test transport_failover -- --nocapture; then
    record_row "mesh-failover" "pass" "WG drain -> QUIC switch; single active transport asserted" "$(elapsed_since "$start")"
  else
    record_row "mesh-failover" "fail" "mesh failover tests failed" "$(elapsed_since "$start")"
  fi
}

kernel_libquic_available() {
  if [[ -n "${OZMA_KERNEL_QUIC_LIB:-}" ]]; then
    [[ -e "$OZMA_KERNEL_QUIC_LIB" ]]
    return
  fi
  if ldconfig -p 2>/dev/null | grep -q 'libquic\.so'; then
    return 0
  fi
  find /usr/lib /usr/local/lib /lib /lib64 -maxdepth 3 -name 'libquic.so*' -print -quit 2>/dev/null | grep -q .
}

mode_kernel() {
  note "kernel"
  local start=$SECONDS
  if ((DRY_RUN)); then
    printf '[dry-run] test -d /sys/module/quic || modprobe quic\n'
    printf '[dry-run] ldconfig -p | grep libquic  # or OZMA_KERNEL_QUIC_LIB=/path/libquic.so\n'
    run_cmd env OZMA_KERNEL_QUIC_TEST=1 cargo test -p ozma-transport \
      --features kernel-quic --test quic_kernel -- --ignored --nocapture
    record_row "kernel" "planned" "kernel quic module + libquic live echo" 0
    return 0
  fi
  if ! global_checks || ! require_root; then
    record_row "kernel" "fail" "prerequisites: Linux, cargo, root/sudo, sdk" "$(elapsed_since "$start")"
    return 0
  fi
  if [[ ! -d /sys/module/quic ]]; then
    if ! root modprobe quic >/dev/null 2>&1; then
      record_row "kernel" "skip" "kernel module 'quic' is unavailable (CONFIG_IP_QUIC=m)" "$(elapsed_since "$start")"
      return 0
    fi
  fi
  if ! kernel_libquic_available; then
    record_row "kernel" "skip" "libquic not on the loader path; set OZMA_KERNEL_QUIC_LIB" "$(elapsed_since "$start")"
    return 0
  fi
  local log="$WORK_DIR/kernel.log"
  if run_logged "$log" env OZMA_KERNEL_QUIC_TEST=1 cargo test -p ozma-transport \
    --features kernel-quic --test quic_kernel -- --ignored --nocapture; then
    if grep -q "skipping live kernel QUIC test" "$log" 2>/dev/null; then
      record_row "kernel" "skip" "kernel backend reported itself unavailable; see log" "$(elapsed_since "$start")"
    else
      record_row "kernel" "pass" "kernel QUIC stream + datagram echo" "$(elapsed_since "$start")"
    fi
  else
    record_row "kernel" "fail" "kernel QUIC live echo failed" "$(elapsed_since "$start")"
  fi
}

dispatch_mode() {
  case "$1" in
    direct) mode_direct ;;
    turn) mode_turn ;;
    nat) mode_nat ;;
    mesh-failover) mode_mesh_failover ;;
    kernel) mode_kernel ;;
    all)
      mode_direct
      mode_turn
      mode_nat
      mode_mesh_failover
      mode_kernel
      ;;
    *)
      err "unknown mode: $1"
      usage >&2
      return 2
      ;;
  esac
}

main() {
  while (($#)); do
    case "$1" in
      --dry-run) DRY_RUN=1 ;;
      -h|--help) usage; exit 0 ;;
      direct|turn|nat|mesh-failover|kernel|all)
        if [[ -n "$MODE" ]]; then
          err "only one mode may be selected (already: $MODE)"
          usage >&2
          exit 2
        fi
        MODE=$1
        ;;
      *)
        err "unknown argument: $1"
        usage >&2
        exit 2
        ;;
    esac
    shift
  done

  if [[ -z "$MODE" ]]; then
    usage >&2
    exit 2
  fi
  if [[ -n "${OZMA_LIVE_NS_PREFIX:-}" ]]; then
    NS_PREFIX=$OZMA_LIVE_NS_PREFIX
    if ((${#NS_PREFIX} > 12)); then
      err "OZMA_LIVE_NS_PREFIX must be at most 12 characters (interface names are limited to 15)"
      exit 2
    fi
    NS_CLI="${NS_PREFIX}-cli"
    NS_NODE="${NS_PREFIX}-node"
    NS_RTR="${NS_PREFIX}-rtr"
  fi
  if ! [[ "$TURN_PORT" =~ ^[0-9]+$ ]] || ((TURN_PORT < 1 || TURN_PORT > 65535)); then
    err "OZMA_LIVE_TURN_PORT must be a UDP port"
    exit 2
  fi
  if ! [[ "$NAT_DIRECT_PORT" =~ ^[0-9]+$ ]] || ((NAT_DIRECT_PORT < 1 || NAT_DIRECT_PORT > 65535)); then
    err "OZMA_LIVE_NAT_PORT must be a UDP port"
    exit 2
  fi

  printf 'transport live matrix: mode=%s dry-run=%s\n' "$MODE" "$DRY_RUN"
  if ((DRY_RUN)); then
    note "planned commands (nothing is executed)"
    dispatch_mode "$MODE"
    printf '\ndry-run complete; no namespaces, containers or tests were started.\n'
    exit 0
  fi

  dispatch_mode "$MODE"
  write_outputs

  if ((FAIL > 0)); then
    printf '\ntransport live matrix: %d row(s) failed; see %s\n' "$FAIL" "$SUMMARY_FILE" >&2
    exit 1
  fi
  printf '\ntransport live matrix: all required rows passed (%d skipped)\n' "$SKIP"
}

main "$@"
