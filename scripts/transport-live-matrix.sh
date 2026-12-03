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
#   turn           real coturn + session/mesh relay live tests (UDP)
#   turn-tcp       TURN/TCP only, two-byte length framing
#   turn-tls       TURN/TLS only, throwaway CA + certificate validation
#   turn-cross     listener on TURN A, peer allocation on TURN B
#   quotas         coturn allocation quotas, max-bps and typed failures
#   nat            client/router/node namespaces, nftables masquerade, tc netem
#   nat-fullcone   direct QUIC allowed, then TURN fallback
#   nat-symmetric  endpoint-dependent NAT emulation, TURN only
#   nat-ipv6       IPv6 namespaces, nftables masquerade and coturn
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
TURN_TRANSPORT="udp"
TURN_QUOTA=0
TURN_TLS_TMP=""
TURN_TLS_CERT=""
TURN_TLS_KEY=""
TURN_TLS_CA_DER=""
TURN_TLS_WRONG_CA_DER=""
TURN2_CONTAINER=""
TURN2_PID=""
TURN2_TMP=""
TURN2_LOG=""
NAT_SETUP=0
NAT6_SETUP=0
NAT_BIN=""
NAT_SERVER_PID=""
NAT_STATE="$WORK_DIR/nat-state"
NAT_DIRECT_PORT="${OZMA_LIVE_NAT_PORT:-47820}"
NAT_FAMILY="ipv4"
RUN_SUFFIX="${OZMA_LIVE_RUN_SUFFIX:-$$$RANDOM}"
NS_PREFIX="ozma$RUN_SUFFIX"
NS_CLI="${NS_PREFIX}-cli"
NS_NODE="${NS_PREFIX}-node"
NS_RTR="${NS_PREFIX}-rtr"
NS_CLI6="${NS_PREFIX}-cli6"
NS_NODE6="${NS_PREFIX}-node6"
NS_RTR6="${NS_PREFIX}-rtr6"
VETH_CLI="ozc$RUN_SUFFIX"
VETH_NODE="ozn$RUN_SUFFIX"
VETH_HOST="ozh$RUN_SUFFIX"
VETH_CLI6="ozc6$RUN_SUFFIX"
VETH_NODE6="ozn6$RUN_SUFFIX"
VETH_HOST6="ozh6$RUN_SUFFIX"
RTR_CLI="rtr-c"
RTR_NODE="rtr-n"
RTR_HOST="rtr-h"
RTR_CLI6="rtr-c6"
RTR_NODE6="rtr-n6"
RTR_HOST6="rtr-h6"
NFT_TABLE="ozma_live_nat"
NFT_TABLE6="ozma_live_nat6"
CLI_NET="10.203.1.0/24"
NODE_NET="10.203.2.0/24"
HOST_NET="10.203.3.0/24"
CLI_IP="10.203.1.10"
NODE_IP="10.203.2.10"
RTR_CLI_IP="10.203.1.1"
RTR_NODE_IP="10.203.2.1"
TURN_IP="10.203.3.1"
RTR_HOST_IP="10.203.3.2"
CLI6_NET="2001:db8:203:1::/64"
NODE6_NET="2001:db8:203:2::/64"
HOST6_NET="2001:db8:203:3::/64"
CLI6_IP="2001:db8:203:1::10"
NODE6_IP="2001:db8:203:2::10"
RTR_CLI6_IP="2001:db8:203:1::1"
RTR_NODE6_IP="2001:db8:203:2::1"
TURN6_IP="2001:db8:203:3::1"
RTR_HOST6_IP="2001:db8:203:3::2"
NAT_ADVERTISE_IP="$NODE_IP"

usage() {
  cat <<'EOF'
Usage: scripts/transport-live-matrix.sh [--dry-run] <mode>

Modes:
  direct         Direct QUIC session tests (no root)
  turn           Real coturn + live session and mesh relay tests (UDP)
  turn-tcp       Same tests over TURN/TCP (no UDP listener)
  turn-tls       Same tests over TURN/TLS with a throwaway CA
  turn-cross     Listener on TURN A admits a peer allocated on TURN B
  quotas         coturn user/total quotas, max-bps and typed failures
  nat            Network namespaces + nftables NAT + TURN fallback
  nat-fullcone   Full-cone-style NAT: direct QUIC and TURN fallback
  nat-symmetric  Endpoint-dependent NAT emulation: TURN only
  nat-ipv6       IPv6 namespaces + nftables + coturn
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
  OZMA_LIVE_TURN_VERBOSE=1  add coturn's verbose directive (never credentials)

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

cleanup_turn_servers() {
  if [[ -n "$TURN2_CONTAINER" ]]; then
    docker rm -f "$TURN2_CONTAINER" >/dev/null 2>&1 || true
    TURN2_CONTAINER=""
  fi
  if [[ -n "$TURN2_PID" ]]; then
    kill "$TURN2_PID" >/dev/null 2>&1 || true
    wait "$TURN2_PID" >/dev/null 2>&1 || true
    TURN2_PID=""
  fi
  if [[ -n "$TURN2_TMP" && -d "$TURN2_TMP" ]]; then
    rm -rf "$TURN2_TMP"
    TURN2_TMP=""
  fi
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

cleanup_turn() {
  cleanup_turn_servers
  if [[ -n "$TURN_TLS_TMP" && -d "$TURN_TLS_TMP" ]]; then
    rm -rf "$TURN_TLS_TMP"
    TURN_TLS_TMP=""
  fi
}

stop_turn() {
  cleanup_turn
  unset OZMA_TURN_USERNAME OZMA_TURN_PASSWORD
  unset OZMA_MESH_RELAY_USERNAME OZMA_MESH_RELAY_PASSWORD
  unset OZMA_TURN_TLS_CA_DER OZMA_TURN_TLS_WRONG_CA_DER
  unset OZMA_CROSS_TURN_SERVERS OZMA_CROSS_TURN_PERMISSION_IP
  unset OZMA_LIVE_TURN_QUOTA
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
  if ((NAT6_SETUP)); then
    root ip netns del "$NS_CLI6" >/dev/null 2>&1 || true
    root ip netns del "$NS_NODE6" >/dev/null 2>&1 || true
    root ip netns del "$NS_RTR6" >/dev/null 2>&1 || true
    root ip link del "$VETH_HOST6" >/dev/null 2>&1 || true
    NAT6_SETUP=0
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
  local dir=$1 bind_ip=$2 relay_ip=$3 port=$4 transport=$5 secret=$6 quota=${7:-0}
  local conf="$dir/turnserver.conf"
  {
    printf 'listening-port=%s\n' "$port"
    printf 'listening-ip=%s\n' "$bind_ip"
    printf 'relay-ip=%s\n' "$relay_ip"
    if [[ "$bind_ip" == *:* ]]; then
      # coturn defaults allocations to IPv4; an IPv6 relay-ip needs this.
      printf 'allocation-default-address-family=ipv6\n'
    fi
    printf 'fingerprint\n'
    printf 'use-auth-secret\n'
    printf 'static-auth-secret=%s\n' "$secret"
    printf 'realm=ozma.live\n'
    printf 'allow-loopback-peers\n'
    printf 'stale-nonce=600\n'
    printf 'min-port=49160\n'
    printf 'max-port=49200\n'
    printf 'simple-log\n'
    printf 'log-file=stdout\n'
    if [[ "${OZMA_LIVE_TURN_VERBOSE:-0}" == "1" ]]; then
      printf 'verbose\n'
    fi
    case "$transport" in
      udp)
        printf 'no-tls\n'
        ;;
      tcp)
        # With no UDP listener, the plain TCP listener uses listening-port.
        printf 'no-udp\n'
        printf 'no-tls\n'
        ;;
      tls)
        printf 'no-udp\n'
        printf 'no-tcp\n'
        printf 'tls-listening-port=%s\n' "$port"
        printf 'cert=%s\n' "$TURN_TLS_CERT"
        printf 'pkey=%s\n' "$TURN_TLS_KEY"
        ;;
      *)
        err "unknown TURN transport: $transport"
        return 1
        ;;
    esac
    if ((quota)); then
      # coturn has no --max-allocations flag; per-user and total allocation
      # quotas are the supported caps. max-allocate-lifetime keeps the expiry
      # test short and max-bps exercises the bandwidth limiter.
      printf 'user-quota=1\n'
      printf 'total-quota=1\n'
      printf 'max-bps=100000\n'
      printf 'max-allocate-lifetime=10\n'
      printf 'max-allocate-timeout=10\n'
    fi
  } >"$conf"
  # The coturn image runs as `nobody`; the file must be readable inside the
  # container while the 0700 parent directory keeps it private on the host.
  chmod 644 "$conf"
}

url_host() {
  local host=$1
  if [[ "$host" == *:* ]]; then
    printf '[%s]' "$host"
  else
    printf '%s' "$host"
  fi
}

port_in_use() {
  local bind_ip=$1 port=$2 transport=$3
  local probe=(-lun)
  if [[ "$transport" != "udp" ]]; then
    probe=(-ltn)
  fi
  ss "${probe[@]}" 2>/dev/null | awk '{print $4}' \
    | grep -qF -e "${bind_ip}:" -e "${bind_ip}]:" \
    && ss "${probe[@]}" 2>/dev/null | awk '{print $4}' | grep -qE "[:.]${port}$"
}

wait_for_port() {
  local bind_ip=$1 port=$2 transport=$3 container=$4 pid=$5 log=$6
  local attempt
  local probe=(-lun)
  local kind=UDP
  if [[ "$transport" != "udp" ]]; then
    probe=(-ltn)
    kind=TCP
  fi
  for attempt in {1..120}; do
    if ss "${probe[@]}" 2>/dev/null | awk '{print $4}' \
      | grep -qF -e "${bind_ip}:" -e "${bind_ip}]:" \
      && ss "${probe[@]}" 2>/dev/null | awk '{print $4}' | grep -qE "[:.]${port}$"; then
      return 0
    fi
    if [[ -n "$container" ]] && ! docker inspect -f '{{.State.Running}}' "$container" 2>/dev/null | grep -q true; then
      err "coturn container exited before listening"
      docker logs "$container" 2>&1 | tail -n 40 >&2 || true
      return 1
    fi
    if [[ -n "$pid" ]] && ! kill -0 "$pid" 2>/dev/null; then
      err "turnserver exited before listening"
      tail -n 40 "$log" >&2 2>/dev/null || true
      return 1
    fi
    sleep 0.5
  done
  err "coturn did not listen on ${kind}/${bind_ip}:${port} within 60s"
  if [[ -n "$container" ]]; then
    docker logs "$container" 2>&1 | tail -n 60 >&2 || true
  elif [[ -n "$log" ]]; then
    tail -n 60 "$log" >&2 2>/dev/null || true
  fi
  return 1
}

turn_username_password() {
  local secret=$1
  local expiry
  expiry=$(( $(date +%s) + 3600 ))
  TURN_USERNAME="${expiry}:ozma-live"
  TURN_PASSWORD=$(printf '%s' "$TURN_USERNAME" | openssl dgst -sha1 -hmac "$secret" -binary | base64 | tr -d '\n') || return 1
}

start_turn() {
  local bind_ip=$1 relay_ip=$2
  cleanup_turn_servers
  if port_in_use "$bind_ip" "$TURN_PORT" "$TURN_TRANSPORT"; then
    err "${TURN_TRANSPORT^^}/${TURN_PORT} on ${bind_ip} is already in use; set OZMA_LIVE_TURN_PORT"
    return 1
  fi
  TURN_TMP=$(mktemp -d "${TMPDIR:-/tmp}/ozma-coturn.XXXXXX") || return 1
  chmod 700 "$TURN_TMP" || return 1
  TURN_LOG="$TURN_TMP/coturn.log"
  TURN_SECRET=$(openssl rand -hex 32) || return 1
  write_turn_config "$TURN_TMP" "$bind_ip" "$relay_ip" "$TURN_PORT" "$TURN_TRANSPORT" "$TURN_SECRET" "$TURN_QUOTA" || return 1
  turn_username_password "$TURN_SECRET" || return 1

  if [[ "$TURN_BACKEND" == "docker" ]]; then
    TURN_CONTAINER="ozma-live-turn-$$"
    local -a user_args=()
    local -a tls_mount=()
    if [[ "$TURN_TRANSPORT" == "tls" ]]; then
      # The throwaway key is 0600; run coturn as the invoking user so the
      # mounted key stays unreadable to other local users.
      user_args=(--user "$(id -u):$(id -g)")
      tls_mount=(-v "$TURN_TLS_TMP:$TURN_TLS_TMP:ro")
    fi
    if ! docker run --rm -d --name "$TURN_CONTAINER" --network host --pull=missing \
      "${user_args[@]}" \
      -v "$TURN_TMP/turnserver.conf:/etc/coturn/turnserver.conf:ro" \
      "${tls_mount[@]}" \
      coturn/coturn -c /etc/coturn/turnserver.conf >/dev/null; then
      err "failed to start the coturn container (is the image pullable?)"
      return 1
    fi
  else
    turnserver -c "$TURN_TMP/turnserver.conf" >"$TURN_LOG" 2>&1 &
    TURN_PID=$!
  fi

  if ! wait_for_port "$bind_ip" "$TURN_PORT" "$TURN_TRANSPORT" "$TURN_CONTAINER" "$TURN_PID" "$TURN_LOG"; then
    return 1
  fi

  local host
  host=$(url_host "$bind_ip")
  export OZMA_LIVE_TURN=1
  case "$TURN_TRANSPORT" in
    udp)
      export OZMA_TURN_SERVERS="turn:${host}:${TURN_PORT}?transport=udp"
      export OZMA_STUN_SERVERS="stun:${host}:${TURN_PORT}"
      ;;
    tcp)
      export OZMA_TURN_SERVERS="turn:${host}:${TURN_PORT}?transport=tcp"
      unset OZMA_STUN_SERVERS
      ;;
    tls)
      export OZMA_TURN_SERVERS="turns:${host}:${TURN_PORT}"
      unset OZMA_STUN_SERVERS
      export OZMA_TURN_TLS_CA_DER="$TURN_TLS_CA_DER"
      export OZMA_TURN_TLS_WRONG_CA_DER="$TURN_TLS_WRONG_CA_DER"
      ;;
  esac
  export OZMA_TURN_USERNAME="$TURN_USERNAME"
  export OZMA_TURN_PASSWORD="$TURN_PASSWORD"
  export OZMA_MESH_RELAY="$OZMA_TURN_SERVERS"
  export OZMA_MESH_RELAY_USERNAME="$TURN_USERNAME"
  export OZMA_MESH_RELAY_PASSWORD="$TURN_PASSWORD"
  note "coturn ready on ${bind_ip}:${TURN_PORT}/${TURN_TRANSPORT} via ${TURN_BACKEND} (credentials redacted)"
}

start_turn_secondary() {
  local bind_ip=$1 relay_ip=$2 port=$3
  TURN2_TMP=$(mktemp -d "${TMPDIR:-/tmp}/ozma-coturn-b.XXXXXX") || return 1
  chmod 700 "$TURN2_TMP" || return 1
  TURN2_LOG="$TURN2_TMP/coturn.log"
  # Share the primary static secret so one TURN REST credential authenticates
  # against both servers.
  write_turn_config "$TURN2_TMP" "$bind_ip" "$relay_ip" "$port" "udp" "$TURN_SECRET" 0 || return 1

  if [[ "$TURN_BACKEND" == "docker" ]]; then
    TURN2_CONTAINER="ozma-live-turn-$$-b"
    if ! docker run --rm -d --name "$TURN2_CONTAINER" --network host --pull=missing \
      -v "$TURN2_TMP/turnserver.conf:/etc/coturn/turnserver.conf:ro" \
      coturn/coturn -c /etc/coturn/turnserver.conf >/dev/null; then
      err "failed to start the secondary coturn container"
      return 1
    fi
  else
    turnserver -c "$TURN2_TMP/turnserver.conf" >"$TURN2_LOG" 2>&1 &
    TURN2_PID=$!
  fi
  wait_for_port "$bind_ip" "$port" "udp" "$TURN2_CONTAINER" "$TURN2_PID" "$TURN2_LOG"
}

generate_tls_material() {
  TURN_TLS_TMP=$(mktemp -d "${TMPDIR:-/tmp}/ozma-turn-tls.XXXXXX") || return 1
  chmod 700 "$TURN_TLS_TMP" || return 1
  local dir=$TURN_TLS_TMP
  cat >"$dir/ca.cnf" <<'EOF'
[req]
distinguished_name = dn
x509_extensions = v3_ca
prompt = no
[dn]
CN = Ozma Live TURN Test CA
[v3_ca]
basicConstraints = critical,CA:TRUE
keyUsage = critical,keyCertSign,cRLSign
subjectKeyIdentifier = hash
EOF
  cat >"$dir/server.cnf" <<'EOF'
[req]
distinguished_name = dn
req_extensions = req_ext
prompt = no
[dn]
CN = localhost
[req_ext]
subjectAltName = @alt
[alt]
DNS.1 = localhost
IP.1 = 127.0.0.1
IP.2 = 0:0:0:0:0:0:0:1
EOF
  openssl req -x509 -newkey rsa:2048 -sha256 -nodes -days 2 \
    -config "$dir/ca.cnf" -keyout "$dir/ca.key" -out "$dir/ca.crt" >/dev/null 2>&1 || return 1
  openssl req -new -newkey rsa:2048 -sha256 -nodes \
    -config "$dir/server.cnf" -keyout "$dir/server.key" -out "$dir/server.csr" >/dev/null 2>&1 || return 1
  openssl x509 -req -in "$dir/server.csr" -CA "$dir/ca.crt" -CAkey "$dir/ca.key" \
    -CAcreateserial -days 2 -sha256 -extfile "$dir/server.cnf" -extensions req_ext \
    -out "$dir/server.crt" >/dev/null 2>&1 || return 1
  openssl req -x509 -newkey rsa:2048 -sha256 -nodes -days 2 \
    -subj "/CN=Wrong TURN Test CA" -keyout "$dir/wrong-ca.key" -out "$dir/wrong-ca.crt" \
    >/dev/null 2>&1 || return 1
  openssl x509 -in "$dir/ca.crt" -outform DER -out "$dir/ca.der" >/dev/null 2>&1 || return 1
  openssl x509 -in "$dir/wrong-ca.crt" -outform DER -out "$dir/wrong-ca.der" >/dev/null 2>&1 || return 1
  chmod 600 "$dir"/*.key
  chmod 644 "$dir"/*.crt "$dir"/*.der "$dir"/*.cnf
  TURN_TLS_CERT="$dir/server.crt"
  TURN_TLS_KEY="$dir/server.key"
  TURN_TLS_CA_DER="$dir/ca.der"
  TURN_TLS_WRONG_CA_DER="$dir/wrong-ca.der"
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
    if [[ -n "$TURN_TLS_KEY" && -f "$TURN_TLS_KEY" ]]; then
      local key_line
      key_line=$(sed -n '2p' "$TURN_TLS_KEY")
      if [[ -n "$key_line" ]] && grep -RqF -- "$key_line" "$target" 2>/dev/null; then
        return 1
      fi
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

mode_turn_stream() {
  local name=$1 transport=$2 features=$3
  note "$name"
  local start=$SECONDS
  TURN_TRANSPORT=$transport
  TURN_QUOTA=0
  if ((DRY_RUN)); then
    if [[ "$transport" == "tls" ]]; then
      printf '[dry-run] openssl req -x509 ... throwaway CA; openssl req/x509 server cert (keys 0600)\n'
      printf '[dry-run] coturn --tls-listening-port=%s --cert=<server.crt> --pkey=<server.key>\n' "$TURN_PORT"
    else
      printf '[dry-run] coturn --no-udp (plain TCP listener on %s)\n' "$TURN_PORT"
    fi
    printf '[dry-run] export OZMA_TURN_SERVERS=%s\n' \
      "$([[ "$transport" == tls ]] && printf 'turns:127.0.0.1:%s' "$TURN_PORT" || printf 'turn:127.0.0.1:%s?transport=tcp' "$TURN_PORT")"
    run_cmd cargo test -p ozma-transport --features "$features" --test live_turn -- --ignored --nocapture
    run_cmd cargo test -p ozma-mesh --test live_turn -- --ignored --nocapture
    record_row "$name/live-session" "planned" "session QUIC echo over TURN/$transport" 0
    record_row "$name/live-mesh" "planned" "mesh QUIC tunnel over TURN/$transport" 0
    record_row "$name/typed-auth" "planned" "wrong TURN password is a typed 401" 0
    if [[ "$transport" == "tcp" ]]; then
      record_row "$name/framing" "planned" "standard TURN stream framing (STUN/ChannelData lengths)" 0
    fi
    if [[ "$transport" == "tls" ]]; then
      record_row "$name/wrong-ca" "planned" "certificate from an unrelated CA is rejected" 0
    fi
    record_row "$name/secret-hygiene" "planned" "TURN credentials absent from logs" 0
    return 0
  fi
  if ! global_checks || ! require_turn_tools; then
    record_row "$name" "fail" "prerequisites: cargo, openssl, ss, docker|turnserver, sdk" "$(elapsed_since "$start")"
    return 0
  fi
  if [[ "$transport" == "tls" ]]; then
    if ! generate_tls_material; then
      record_row "$name" "fail" "could not generate the throwaway TLS CA/certificate" "$(elapsed_since "$start")"
      return 0
    fi
  fi
  if ! start_turn 127.0.0.1 127.0.0.1; then
    record_row "$name" "fail" "coturn did not start on 127.0.0.1:${TURN_PORT}/${transport}" "$(elapsed_since "$start")"
    stop_turn
    return 0
  fi

  local log="$WORK_DIR/$name.log"
  local row_start

  row_start=$SECONDS
  if run_logged "$log" cargo test -p ozma-transport --features "$features" --test live_turn \
    -- --ignored --nocapture live_session_quic_echo_over_a_real_turn_server; then
    record_row "$name/live-session" "pass" "session echo through two real coturn allocations over $transport" "$(elapsed_since "$row_start")"
  else
    record_row "$name/live-session" "fail" "session echo over TURN/$transport failed" "$(elapsed_since "$row_start")"
  fi

  row_start=$SECONDS
  if run_logged "$log" cargo test -p ozma-mesh --test live_turn \
    -- --ignored --nocapture live_mesh_quic_tunnel_forms_through_a_real_turn_server; then
    record_row "$name/live-mesh" "pass" "mesh tunnel through real coturn over $transport" "$(elapsed_since "$row_start")"
  else
    record_row "$name/live-mesh" "fail" "mesh tunnel over TURN/$transport failed" "$(elapsed_since "$row_start")"
  fi

  row_start=$SECONDS
  if run_logged "$log" cargo test -p ozma-transport --features "$features" --test live_turn \
    -- --ignored --nocapture live_wrong_password_is_a_typed_authentication_failure; then
    record_row "$name/typed-auth" "pass" "wrong TURN password rejected typedly over $transport" "$(elapsed_since "$row_start")"
  else
    record_row "$name/typed-auth" "fail" "wrong TURN password was not a typed rejection over $transport" "$(elapsed_since "$row_start")"
  fi

  if [[ "$transport" == "tcp" ]]; then
    row_start=$SECONDS
    if run_logged "$log" cargo test -p ozma-transport --features "$features" --test live_turn \
      -- --ignored --nocapture live_tcp_stream_uses_standard_turn_framing; then
      record_row "$name/framing" "pass" "STUN Binding round trip with standard TURN stream framing" "$(elapsed_since "$row_start")"
    else
      record_row "$name/framing" "fail" "TURN/TCP framing round trip failed" "$(elapsed_since "$row_start")"
    fi
  fi

  if [[ "$transport" == "tls" ]]; then
    row_start=$SECONDS
    if run_logged "$log" cargo test -p ozma-transport --features "$features" --test live_turn \
      -- --ignored --nocapture live_tls_wrong_ca_is_rejected; then
      record_row "$name/wrong-ca" "pass" "TURN/TLS rejects a certificate from an unrelated CA" "$(elapsed_since "$row_start")"
    else
      record_row "$name/wrong-ca" "fail" "TURN/TLS accepted a certificate from an unrelated CA" "$(elapsed_since "$row_start")"
    fi
  fi

  row_start=$SECONDS
  if secrets_absent "$WORK_DIR" "${TURN_LOG:-}"; then
    record_row "$name/secret-hygiene" "pass" "TURN password, static secret and TLS key absent from logs" "$(elapsed_since "$row_start")"
  else
    record_row "$name/secret-hygiene" "fail" "TURN credentials appeared in command/test output" "$(elapsed_since "$row_start")"
  fi
  stop_turn
  TURN_TRANSPORT=udp
}

mode_turn_tcp() { mode_turn_stream "turn-tcp" tcp "turn"; }

mode_turn_tls() { mode_turn_stream "turn-tls" tls "turn,turn-tls"; }

mode_quotas() {
  note "quotas"
  local start=$SECONDS
  TURN_TRANSPORT=udp
  TURN_QUOTA=1
  if ((DRY_RUN)); then
    printf '[dry-run] coturn --user-quota=1 --total-quota=1 --max-bps=100000 --max-allocate-lifetime=10\n'
    printf '[dry-run] # coturn has no --max-allocations flag; user/total quotas cap allocations\n'
    run_cmd cargo test -p ozma-transport --features turn --test live_turn -- --ignored --nocapture live_quota
    record_row "quotas/allocations" "planned" "second allocation is a typed 486/508; close releases quota" 0
    record_row "quotas/refresh" "planned" "refresh after max-allocate-lifetime is a typed 437" 0
    record_row "quotas/secret-hygiene" "planned" "TURN credentials absent from logs" 0
    return 0
  fi
  if ! global_checks || ! require_turn_tools; then
    record_row "quotas" "fail" "prerequisites: cargo, openssl, ss, docker|turnserver, sdk" "$(elapsed_since "$start")"
    return 0
  fi
  if ! start_turn 127.0.0.1 127.0.0.1; then
    record_row "quotas" "fail" "coturn with quota limits did not start" "$(elapsed_since "$start")"
    stop_turn
    return 0
  fi
  export OZMA_LIVE_TURN_QUOTA=1
  local log="$WORK_DIR/quotas.log"
  local row_start

  row_start=$SECONDS
  if run_logged "$log" cargo test -p ozma-transport --features turn --test live_turn \
    -- --ignored --nocapture live_quota_limits_allocations_and_recovers; then
    record_row "quotas/allocations" "pass" "user/total quota rejects the second allocation typedly; close recovers" "$(elapsed_since "$row_start")"
  else
    record_row "quotas/allocations" "fail" "quota allocation/recovery assertions failed" "$(elapsed_since "$row_start")"
  fi

  # coturn reclaims a released allocation on its timer tick; let the quota
  # settle before the expiry test allocates again.
  sleep 2
  row_start=$SECONDS
  if run_logged "$log" cargo test -p ozma-transport --features turn --test live_turn \
    -- --ignored --nocapture live_expired_allocation_refresh_is_a_typed_failure; then
    record_row "quotas/refresh" "pass" "refresh after max-allocate-lifetime is a typed 437" "$(elapsed_since "$row_start")"
  else
    record_row "quotas/refresh" "fail" "expired allocation refresh was not a typed 437" "$(elapsed_since "$row_start")"
  fi

  row_start=$SECONDS
  if secrets_absent "$WORK_DIR" "${TURN_LOG:-}"; then
    record_row "quotas/secret-hygiene" "pass" "TURN credentials absent from quota logs" "$(elapsed_since "$row_start")"
  else
    record_row "quotas/secret-hygiene" "fail" "TURN credentials appeared in quota logs" "$(elapsed_since "$row_start")"
  fi
  unset OZMA_LIVE_TURN_QUOTA
  TURN_QUOTA=0
  stop_turn
}

mode_turn_cross() {
  note "turn-cross"
  local start=$SECONDS
  TURN_TRANSPORT=udp
  TURN_QUOTA=0
  if ((DRY_RUN)); then
    printf '[dry-run] coturn A on 127.0.0.2:3478 relay 127.0.0.2 (listener)\n'
    printf '[dry-run] coturn B on 127.0.0.3:3478 relay 127.0.0.3 (peer allocation, same static secret)\n'
    printf '[dry-run] export OZMA_CROSS_TURN_SERVERS=turn:127.0.0.3:3478?transport=udp\n'
    printf '[dry-run] export OZMA_CROSS_TURN_PERMISSION_IP=127.0.0.3\n'
    run_cmd cargo test -p ozma-transport --features turn --test live_turn -- --ignored --nocapture live_cross_server
    record_row "turn-cross/permission" "planned" "listener on A authorizes B's relay IP and echoes" 0
    record_row "turn-cross/secret-hygiene" "planned" "TURN credentials absent from logs" 0
    return 0
  fi
  if ! global_checks || ! require_turn_tools; then
    record_row "turn-cross" "fail" "prerequisites: cargo, openssl, ss, docker|turnserver, sdk" "$(elapsed_since "$start")"
    return 0
  fi
  if ! start_turn 127.0.0.2 127.0.0.2; then
    record_row "turn-cross" "fail" "coturn A did not start on 127.0.0.2:${TURN_PORT}" "$(elapsed_since "$start")"
    stop_turn
    return 0
  fi
  if ! start_turn_secondary 127.0.0.3 127.0.0.3 "$TURN_PORT"; then
    record_row "turn-cross" "fail" "coturn B did not start on 127.0.0.3:${TURN_PORT}" "$(elapsed_since "$start")"
    stop_turn
    return 0
  fi
  export OZMA_CROSS_TURN_SERVERS="turn:127.0.0.3:${TURN_PORT}?transport=udp"
  export OZMA_CROSS_TURN_PERMISSION_IP=127.0.0.3
  local log="$WORK_DIR/turn-cross.log"
  local row_start=$SECONDS
  if run_logged "$log" cargo test -p ozma-transport --features turn --test live_turn \
    -- --ignored --nocapture live_cross_server_turn_permission_admits_peer_relay_ip; then
    record_row "turn-cross/permission" "pass" "listener on TURN A admitted a peer relayed through TURN B" "$(elapsed_since "$row_start")"
  else
    record_row "turn-cross/permission" "fail" "cross-server TURN permission relay failed" "$(elapsed_since "$row_start")"
  fi
  row_start=$SECONDS
  if secrets_absent "$WORK_DIR" "${TURN_LOG:-}" "${TURN2_LOG:-}"; then
    record_row "turn-cross/secret-hygiene" "pass" "TURN credentials absent from both server logs" "$(elapsed_since "$row_start")"
  else
    record_row "turn-cross/secret-hygiene" "fail" "TURN credentials appeared in a server log" "$(elapsed_since "$row_start")"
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

setup_nat_namespaces_v6() {
  root ip netns add "$NS_CLI6" || return 1
  NAT6_SETUP=1
  root ip netns add "$NS_NODE6" || return 1
  root ip netns add "$NS_RTR6" || return 1

  root ip link add "$VETH_CLI6" type veth peer name "$RTR_CLI6" || return 1
  root ip link set "$VETH_CLI6" netns "$NS_CLI6" || return 1
  root ip link set "$RTR_CLI6" netns "$NS_RTR6" || return 1
  root ip link add "$VETH_NODE6" type veth peer name "$RTR_NODE6" || return 1
  root ip link set "$VETH_NODE6" netns "$NS_NODE6" || return 1
  root ip link set "$RTR_NODE6" netns "$NS_RTR6" || return 1
  root ip link add "$VETH_HOST6" type veth peer name "$RTR_HOST6" || return 1
  root ip link set "$RTR_HOST6" netns "$NS_RTR6" || return 1

  root ip link set "$VETH_HOST6" up || return 1
  root ip -6 addr add "${TURN6_IP}/64" dev "$VETH_HOST6" nodad || return 1

  root ip netns exec "$NS_CLI6" ip link set lo up || return 1
  root ip netns exec "$NS_CLI6" ip -6 addr add "${CLI6_IP}/64" dev "$VETH_CLI6" nodad || return 1
  root ip netns exec "$NS_CLI6" ip link set "$VETH_CLI6" up || return 1
  root ip netns exec "$NS_CLI6" ip -6 route add default via "$RTR_CLI6_IP" || return 1

  root ip netns exec "$NS_NODE6" ip link set lo up || return 1
  root ip netns exec "$NS_NODE6" ip -6 addr add "${NODE6_IP}/64" dev "$VETH_NODE6" nodad || return 1
  root ip netns exec "$NS_NODE6" ip link set "$VETH_NODE6" up || return 1
  root ip netns exec "$NS_NODE6" ip -6 route add default via "$RTR_NODE6_IP" || return 1

  root ip netns exec "$NS_RTR6" ip link set lo up || return 1
  root ip netns exec "$NS_RTR6" ip -6 addr add "${RTR_CLI6_IP}/64" dev "$RTR_CLI6" nodad || return 1
  root ip netns exec "$NS_RTR6" ip link set "$RTR_CLI6" up || return 1
  root ip netns exec "$NS_RTR6" ip -6 addr add "${RTR_NODE6_IP}/64" dev "$RTR_NODE6" nodad || return 1
  root ip netns exec "$NS_RTR6" ip link set "$RTR_NODE6" up || return 1
  root ip netns exec "$NS_RTR6" ip -6 addr add "${RTR_HOST6_IP}/64" dev "$RTR_HOST6" nodad || return 1
  root ip netns exec "$NS_RTR6" ip link set "$RTR_HOST6" up || return 1
  root ip netns exec "$NS_RTR6" sysctl -qw net.ipv6.conf.all.forwarding=1 || return 1

  root ip netns exec "$NS_RTR6" nft add table inet "$NFT_TABLE6" || return 1
  root ip netns exec "$NS_RTR6" nft add chain inet "$NFT_TABLE6" post \
    '{ type nat hook postrouting priority srcnat; policy accept; }' || return 1
  root ip netns exec "$NS_RTR6" nft add rule inet "$NFT_TABLE6" post \
    ip6 saddr "$CLI6_NET" oifname "$RTR_NODE6" masquerade || return 1
  root ip netns exec "$NS_RTR6" nft add rule inet "$NFT_TABLE6" post \
    ip6 saddr "$NODE6_NET" oifname "$RTR_CLI6" masquerade || return 1
  root ip netns exec "$NS_RTR6" nft add rule inet "$NFT_TABLE6" post \
    ip6 saddr "$CLI6_NET" oifname "$RTR_HOST6" masquerade || return 1
  root ip netns exec "$NS_RTR6" nft add rule inet "$NFT_TABLE6" post \
    ip6 saddr "$NODE6_NET" oifname "$RTR_HOST6" masquerade || return 1
  root ip netns exec "$NS_RTR6" nft add chain inet "$NFT_TABLE6" forward \
    '{ type filter hook forward priority 0; policy accept; }' || return 1
}

block_direct_port() {
  if [[ "$NAT_FAMILY" == "ipv6" ]]; then
    root ip netns exec "$NS_RTR6" nft add rule inet "$NFT_TABLE6" forward \
      ip6 saddr "$CLI6_NET" ip6 daddr "$NODE6_IP" udp dport "$NAT_DIRECT_PORT" drop
    return
  fi
  root ip netns exec "$NS_RTR" nft add rule inet "$NFT_TABLE" forward \
    ip saddr "$CLI_NET" ip daddr "$NODE_IP" udp dport "$NAT_DIRECT_PORT" drop
}

unblock_direct_port() {
  if [[ "$NAT_FAMILY" == "ipv6" ]]; then
    root ip netns exec "$NS_RTR6" nft flush chain inet "$NFT_TABLE6" forward || true
    return
  fi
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
  local node_ns=$NS_NODE
  if [[ "$NAT_FAMILY" == "ipv6" ]]; then
    node_ns=$NS_NODE6
  fi
  if ((${#SUDO[@]})); then
    setsid "${SUDO[@]}" ip netns exec "$node_ns" env "${relay_env[@]}" \
      OZMA_LIVE_NAT_ROLE="$role" OZMA_LIVE_NAT_STATE="$NAT_STATE" \
      OZMA_LIVE_NAT_FAMILY="$NAT_FAMILY" \
      OZMA_LIVE_NAT_PORT="$NAT_DIRECT_PORT" OZMA_LIVE_NAT_ADVERTISE_IP="$NAT_ADVERTISE_IP" \
      "$NAT_BIN" --ignored --nocapture --test-threads=1 live_nat_role \
      >"$log" 2>&1 &
  else
    setsid ip netns exec "$node_ns" env "${relay_env[@]}" \
      OZMA_LIVE_NAT_ROLE="$role" OZMA_LIVE_NAT_STATE="$NAT_STATE" \
      OZMA_LIVE_NAT_FAMILY="$NAT_FAMILY" \
      OZMA_LIVE_NAT_PORT="$NAT_DIRECT_PORT" OZMA_LIVE_NAT_ADVERTISE_IP="$NAT_ADVERTISE_IP" \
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
  local cli_ns=$NS_CLI
  if [[ "$NAT_FAMILY" == "ipv6" ]]; then
    cli_ns=$NS_CLI6
  fi
  if ((${#SUDO[@]})); then
    "${SUDO[@]}" ip netns exec "$cli_ns" env "${relay_env[@]}" \
      OZMA_LIVE_NAT_ROLE="$role" OZMA_LIVE_NAT_STATE="$NAT_STATE" \
      OZMA_LIVE_NAT_FAMILY="$NAT_FAMILY" \
      OZMA_LIVE_NAT_PORT="$NAT_DIRECT_PORT" \
      "$NAT_BIN" --ignored --nocapture --test-threads=1 live_nat_role 2>&1 | tee -a "$log"
    return "${PIPESTATUS[0]}"
  fi
  ip netns exec "$cli_ns" env "${relay_env[@]}" \
    OZMA_LIVE_NAT_ROLE="$role" OZMA_LIVE_NAT_STATE="$NAT_STATE" \
    OZMA_LIVE_NAT_FAMILY="$NAT_FAMILY" \
    OZMA_LIVE_NAT_PORT="$NAT_DIRECT_PORT" \
    "$NAT_BIN" --ignored --nocapture --test-threads=1 live_nat_role 2>&1 | tee -a "$log"
  return "${PIPESTATUS[0]}"
}

nat_prereqs() {
  local need_tc=$1
  if ! global_checks || ! require_root || ! require_turn_tools \
    || ! require_cmd ip || ! require_cmd nft || ! require_cmd setsid; then
    return 1
  fi
  if ((need_tc)) && ! require_cmd tc; then
    return 1
  fi
  return 0
}

run_nat_direct_row() {
  local prefix=$1 log="$WORK_DIR/$1.log"
  local row_start=$SECONDS
  start_nat_server "server-direct" "$WORK_DIR/$prefix-direct-server.log"
  if wait_for_nat_state "direct.addr" && run_nat_client "client-direct" "$log"; then
    record_row "$prefix/direct" "pass" "direct QUIC through nftables masquerade" "$(elapsed_since "$row_start")"
  else
    record_row "$prefix/direct" "fail" "direct QUIC through NAT failed" "$(elapsed_since "$row_start")"
  fi
  stop_nat_server
}

run_nat_blocked_row() {
  local prefix=$1 keep_blocked=${2:-0} log="$WORK_DIR/$1.log"
  local row_start=$SECONDS
  start_nat_server "server-direct" "$WORK_DIR/$prefix-blocked-server.log"
  if wait_for_nat_state "direct.addr"; then
    if ! block_direct_port; then
      record_row "$prefix/blocked" "fail" "could not install the nftables drop rule" "$(elapsed_since "$row_start")"
    elif run_nat_client "client-direct-blocked" "$log"; then
      record_row "$prefix/blocked" "pass" "direct QUIC is dropped by nftables" "$(elapsed_since "$row_start")"
    else
      record_row "$prefix/blocked" "fail" "direct QUIC still connected while nftables dropped it" "$(elapsed_since "$row_start")"
    fi
    if ((keep_blocked == 0)); then
      unblock_direct_port
    fi
  else
    record_row "$prefix/blocked" "fail" "blocked-path server did not become ready" "$(elapsed_since "$row_start")"
  fi
  stop_nat_server
}

run_nat_relay_row() {
  local prefix=$1 log="$WORK_DIR/$1.log"
  local row_start=$SECONDS
  if ! block_direct_port; then
    record_row "$prefix/turn" "fail" "could not install the nftables drop rule" "$(elapsed_since "$row_start")"
  else
    start_nat_server "server-relay" "$WORK_DIR/$prefix-relay-server.log"
    if wait_for_nat_state "relay.addr" && run_nat_client "client-relay" "$log"; then
      record_row "$prefix/turn" "pass" "TURN-relayed QUIC with direct UDP blocked" "$(elapsed_since "$row_start")"
    else
      if [[ "$NAT_FAMILY" == "ipv6" ]]; then
        root ip netns exec "$NS_NODE6" ping6 -c 1 -W 1 "$TURN6_IP" >&2 2>/dev/null || true
        root ip netns exec "$NS_RTR6" nft list ruleset >&2 2>/dev/null || true
      fi
      record_row "$prefix/turn" "fail" "TURN fallback failed with direct UDP blocked" "$(elapsed_since "$row_start")"
    fi
    stop_nat_server
  fi
  unblock_direct_port
}

run_nat_secret_row() {
  local prefix=$1
  secrets_absent "$WORK_DIR" "${TURN_LOG:-}" \
    && record_row "$prefix/secret-hygiene" "pass" "TURN credentials absent from NAT logs" 0 \
    || record_row "$prefix/secret-hygiene" "fail" "TURN credentials appeared in NAT logs" 0
}

mode_nat() {
  note "nat"
  local start=$SECONDS
  NAT_FAMILY=ipv4
  NAT_ADVERTISE_IP=$NODE_IP
  TURN_TRANSPORT=udp
  TURN_QUOTA=0
  if ((DRY_RUN)); then
    printf '[dry-run] ip netns add %s; ip netns add %s; ip netns add %s\n' "$NS_CLI" "$NS_NODE" "$NS_RTR"
    printf '[dry-run] ip link add %s/... veth pairs; addresses %s, %s, %s\n' "$VETH_CLI" "$CLI_NET" "$NODE_NET" "$HOST_NET"
    printf '[dry-run] ip netns exec %s sysctl -w net.ipv4.ip_forward=1\n' "$NS_RTR"
    printf '[dry-run] ip netns exec %s nft add rule inet %s post ip saddr %s oifname %s masquerade (x4)\n' "$NS_RTR" "$NFT_TABLE" "$CLI_NET" "$RTR_NODE"
    printf '[dry-run] ip netns exec %s tc qdisc add dev %s root netem delay 10ms (and %s)\n' "$NS_RTR" "$RTR_CLI" "$RTR_NODE"
    printf '[dry-run] coturn --listening-ip=%s --relay-ip=%s (same secret flow as turn)\n' "$TURN_IP" "$TURN_IP"
    printf '[dry-run] cargo test -p ozma-transport --features turn --test live_nat --no-run\n'
    printf '[dry-run] ip netns exec %s <live_nat binary> --ignored live_nat_role  # server-direct / client-direct\n' "$NS_NODE"
    printf '[dry-run] ip netns exec %s nft add rule inet %s forward ip daddr %s udp dport %s drop\n' "$NS_RTR" "$NFT_TABLE" "$NODE_IP" "$NAT_DIRECT_PORT"
    printf '[dry-run] ip netns exec %s <live_nat binary> --ignored live_nat_role  # client-direct-blocked (must fail)\n' "$NS_CLI"
    printf '[dry-run] ip netns exec %s <live_nat binary> --ignored live_nat_role  # server-relay / client-relay\n' "$NS_NODE"
    record_row "nat/direct" "planned" "direct QUIC through masquerading router" 0
    record_row "nat/blocked" "planned" "direct QUIC dropped by nftables" 0
    record_row "nat/turn" "planned" "TURN-relayed QUIC with direct blocked" 0
    record_row "nat/secret-hygiene" "planned" "TURN credentials absent from NAT logs" 0
    return 0
  fi
  if ! nat_prereqs 1; then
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

  run_nat_direct_row "nat"
  run_nat_blocked_row "nat"
  run_nat_relay_row "nat"
  run_nat_secret_row "nat"
  stop_turn
  cleanup_nat
}

mode_nat_fullcone() {
  note "nat-fullcone"
  local start=$SECONDS
  NAT_FAMILY=ipv4
  NAT_ADVERTISE_IP=$NODE_IP
  TURN_TRANSPORT=udp
  TURN_QUOTA=0
  if ((DRY_RUN)); then
    printf '[dry-run] # same v4 topology as nat; direct QUIC is allowed, then the QUIC port is dropped\n'
    printf '[dry-run] coturn --listening-ip=%s --relay-ip=%s\n' "$TURN_IP" "$TURN_IP"
    record_row "nat-fullcone/direct" "planned" "direct QUIC through full-cone-style NAT" 0
    record_row "nat-fullcone/turn" "planned" "TURN fallback after the direct port is dropped" 0
    record_row "nat-fullcone/secret-hygiene" "planned" "TURN credentials absent from NAT logs" 0
    return 0
  fi
  if ! nat_prereqs 1; then
    record_row "nat-fullcone" "fail" "prerequisites: root/sudo, ip, nft, tc, docker|turnserver, sdk" "$(elapsed_since "$start")"
    return 0
  fi
  if ! build_nat_binary; then
    record_row "nat-fullcone" "fail" "could not build the live_nat test binary" "$(elapsed_since "$start")"
    return 0
  fi
  if ! setup_nat_namespaces; then
    record_row "nat-fullcone" "fail" "could not create the namespace/NAT topology" "$(elapsed_since "$start")"
    cleanup_nat
    return 0
  fi
  mkdir -p "$NAT_STATE"
  if ! start_turn "$TURN_IP" "$TURN_IP"; then
    record_row "nat-fullcone" "fail" "coturn did not start on ${TURN_IP}" "$(elapsed_since "$start")"
    cleanup_nat
    stop_turn
    return 0
  fi
  run_nat_direct_row "nat-fullcone"
  run_nat_relay_row "nat-fullcone"
  run_nat_secret_row "nat-fullcone"
  stop_turn
  cleanup_nat
}

mode_nat_symmetric() {
  note "nat-symmetric"
  local start=$SECONDS
  NAT_FAMILY=ipv4
  NAT_ADVERTISE_IP=$NODE_IP
  TURN_TRANSPORT=udp
  TURN_QUOTA=0
  if ((DRY_RUN)); then
    printf '[dry-run] # v4 topology with the direct QUIC port dropped before the client starts\n'
    printf '[dry-run] ip netns exec %s nft add rule inet %s forward ip daddr %s udp dport %s drop\n' "$NS_RTR" "$NFT_TABLE" "$NODE_IP" "$NAT_DIRECT_PORT"
    printf '[dry-run] coturn --listening-ip=%s --relay-ip=%s\n' "$TURN_IP" "$TURN_IP"
    record_row "nat-symmetric/blocked" "planned" "direct QUIC is unavailable behind endpoint-dependent NAT" 0
    record_row "nat-symmetric/turn" "planned" "TURN relay is the only usable path" 0
    record_row "nat-symmetric/secret-hygiene" "planned" "TURN credentials absent from NAT logs" 0
    return 0
  fi
  if ! nat_prereqs 1; then
    record_row "nat-symmetric" "fail" "prerequisites: root/sudo, ip, nft, tc, docker|turnserver, sdk" "$(elapsed_since "$start")"
    return 0
  fi
  if ! build_nat_binary; then
    record_row "nat-symmetric" "fail" "could not build the live_nat test binary" "$(elapsed_since "$start")"
    return 0
  fi
  if ! setup_nat_namespaces; then
    record_row "nat-symmetric" "fail" "could not create the namespace/NAT topology" "$(elapsed_since "$start")"
    cleanup_nat
    return 0
  fi
  mkdir -p "$NAT_STATE"
  if ! start_turn "$TURN_IP" "$TURN_IP"; then
    record_row "nat-symmetric" "fail" "coturn did not start on ${TURN_IP}" "$(elapsed_since "$start")"
    cleanup_nat
    stop_turn
    return 0
  fi
  # Endpoint-dependent mapping is emulated by dropping the direct QUIC port
  # before the client runs; TURN is then the only path.
  run_nat_blocked_row "nat-symmetric" 1
  run_nat_relay_row "nat-symmetric"
  run_nat_secret_row "nat-symmetric"
  stop_turn
  cleanup_nat
}

mode_nat_ipv6() {
  note "nat-ipv6"
  local start=$SECONDS
  NAT_FAMILY=ipv6
  NAT_ADVERTISE_IP=$NODE6_IP
  TURN_TRANSPORT=udp
  TURN_QUOTA=0
  if ((DRY_RUN)); then
    printf '[dry-run] ip netns add %s; ip netns add %s; ip netns add %s\n' "$NS_CLI6" "$NS_NODE6" "$NS_RTR6"
    printf '[dry-run] ip -6 addr add %s, %s, %s; ip6 saddr masquerade\n' "$CLI6_NET" "$NODE6_NET" "$HOST6_NET"
    printf '[dry-run] coturn --listening-ip=%s --relay-ip=%s\n' "$TURN6_IP" "$TURN6_IP"
    record_row "nat-ipv6/direct" "planned" "direct IPv6 QUIC through nftables masquerade" 0
    record_row "nat-ipv6/blocked" "planned" "direct IPv6 QUIC dropped by nftables" 0
    record_row "nat-ipv6/turn" "planned" "TURN-relayed IPv6 QUIC with direct blocked" 0
    record_row "nat-ipv6/secret-hygiene" "planned" "TURN credentials absent from NAT logs" 0
    return 0
  fi
  if ! nat_prereqs 0; then
    record_row "nat-ipv6" "fail" "prerequisites: root/sudo, ip, nft, docker|turnserver, sdk" "$(elapsed_since "$start")"
    return 0
  fi
  if [[ ! -f /proc/net/if_inet6 ]] || ! root ip -6 addr show lo >/dev/null 2>&1; then
    record_row "nat-ipv6" "skip" "IPv6 is not enabled on this host" "$(elapsed_since "$start")"
    return 0
  fi
  if ! build_nat_binary; then
    record_row "nat-ipv6" "fail" "could not build the live_nat test binary" "$(elapsed_since "$start")"
    return 0
  fi
  if ! setup_nat_namespaces_v6; then
    record_row "nat-ipv6" "fail" "could not create the IPv6 namespace/NAT topology" "$(elapsed_since "$start")"
    cleanup_nat
    return 0
  fi
  mkdir -p "$NAT_STATE"
  if ! start_turn "$TURN6_IP" "$TURN6_IP"; then
    root ip -6 addr show dev "$VETH_HOST6" >&2 2>/dev/null || true
    if [[ -n "$TURN_CONTAINER" ]]; then
      docker exec "$TURN_CONTAINER" cat /proc/net/if_inet6 >&2 2>/dev/null || true
    fi
    record_row "nat-ipv6" "skip" "coturn could not bind ${TURN6_IP} (Docker IPv6 or relay-ip unavailable)" "$(elapsed_since "$start")"
    cleanup_nat
    stop_turn
    return 0
  fi
  run_nat_direct_row "nat-ipv6"
  run_nat_blocked_row "nat-ipv6"
  run_nat_relay_row "nat-ipv6"
  run_nat_secret_row "nat-ipv6"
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
    turn-tcp) mode_turn_tcp ;;
    turn-tls) mode_turn_tls ;;
    turn-cross) mode_turn_cross ;;
    quotas) mode_quotas ;;
    nat) mode_nat ;;
    nat-fullcone) mode_nat_fullcone ;;
    nat-symmetric) mode_nat_symmetric ;;
    nat-ipv6) mode_nat_ipv6 ;;
    mesh-failover) mode_mesh_failover ;;
    kernel) mode_kernel ;;
    all)
      mode_direct
      mode_turn
      mode_turn_tcp
      mode_turn_tls
      mode_turn_cross
      mode_quotas
      mode_nat
      mode_nat_fullcone
      mode_nat_symmetric
      mode_nat_ipv6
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
      direct|turn|turn-tcp|turn-tls|turn-cross|quotas|nat|nat-fullcone|nat-symmetric|nat-ipv6|mesh-failover|kernel|all)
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
