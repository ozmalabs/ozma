#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Run with Bash, Cargo, iproute2/netem, jq, curl, ping, and Python cryptography.
set -euo pipefail
shopt -s nullglob
cd "$(dirname "$0")/.."

if [[ $# == 0 ]]; then
    cut=${C6_LINK_CUT:-loss}
    if [[ $cut != loss && $cut != carrier ]]; then
        echo 'Set C6_LINK_CUT to loss or carrier.' >&2
        exit 2
    fi
    artifacts=$(cargo test --locked --offline -p ozma-node --test scene_reconnect \
        --no-run --message-format=json)
    test_bin=$(jq -er 'select(.reason == "compiler-artifact" and .target.name == "scene_reconnect") | .executable' <<< "$artifacts")
    node_bin=$(jq -er 'select(.reason == "compiler-artifact" and .target.kind == ["bin"] and .target.name == "ozma-node") | .executable' <<< "$artifacts")
    exec unshare -Urnm env -i PATH=/usr/sbin:/usr/bin:/sbin:/bin C6_LINK_CUT="$cut" \
        bash "$0" --isolated "$node_bin" "$test_bin"
fi

if [[ $# != 3 || $1 != --isolated || $(id -u) != 0 || \
    $(readlink /proc/self/ns/net) == "$(readlink /proc/1/ns/net)" || \
    $(readlink /proc/self/ns/mnt) == "$(readlink /proc/1/ns/mnt)" ]]; then
    echo 'Invoke without arguments to create the isolated lab.' >&2
    exit 2
fi

node_bin=$2
test_bin=$3
mount --make-rprivate /
mount -t tmpfs tmpfs /run/netns
lab=$(mktemp -d /tmp/opencode/c6-offline.XXXXXXXX)
pids=()
cleanup() {
    local result=$?
    if ((result != 0)); then
        local logs=("$lab"/*.log)
        if ((${#logs[@]})); then
            tail -n 60 "${logs[@]}" >&2 || true
        fi
    fi
    if ((${#pids[@]})); then
        kill "${pids[@]}" 2>/dev/null || true
        wait "${pids[@]}" 2>/dev/null || true
    fi
    rm -rf -- "$lab"
}
trap cleanup EXIT
export C6_FIXTURE_DIR=$lab OZMA_QUIC_BACKEND=userspace
# The debug namespace fixture retains several QUIC futures in one test task.
export RUST_MIN_STACK=8388608
export C6_BEARER
C6_BEARER=$(python3 -c 'import secrets; print(secrets.token_hex(32))')

ip netns add c6-peer
ip netns add c6-target
ip link add dev c6a netns c6-peer type veth peer name c6b netns c6-target
ip -n c6-peer addr add 10.96.0.1/30 dev c6a
ip -n c6-target addr add 10.96.0.2/30 dev c6b
ip -n c6-peer link set dev c6a up
ip -n c6-target link set dev c6b up
for role in peer target; do
    ip -n "c6-$role" link set dev lo up
    test -z "$(ip -n "c6-$role" route show default)"
    mkdir -m 700 "$lab/$role"
done

# Provision static peer records before either mesh node starts. Only public
# identities go into the reciprocal records; HTTP and QUIC still require auth.
python3 - "$lab" <<'PY'
import base64
import json
import os
import sys
from pathlib import Path
from cryptography.hazmat.primitives.asymmetric.x25519 import X25519PrivateKey

lab = Path(sys.argv[1])
for role, index in [("peer", 1), ("target", 2)]:
    key = X25519PrivateKey.generate()
    path = lab / role / "wg.key"
    with open(path, "xb", opener=lambda name, flags: os.open(name, flags, 0o600)) as out:
        out.write(base64.b64encode(key.private_bytes_raw()))
    (lab / role / "record").write_text(json.dumps(dict(
        id=f"c6-{role}", wg_pubkey=base64.b64encode(key.public_key().public_bytes_raw()).decode(),
        mesh_ip=f"10.200.96.{index}", wg_port=51820)))
PY

cat > "$lab/target/offline.json" <<EOF
{
  "grant_file": "$lab/target/grants.json",
  "listen": "10.200.96.2:17386",
  "quic_port": 17387,
  "interface": "ozma0",
  "peers": {"10.200.96.1": "c6-peer"}
}
EOF

start_mesh() {
    local role=$1 index=$2 remote=$3 remote_index=$4 port=$5
    local offline=()
    if [[ $role == target ]]; then
        offline=(OZMA_OFFLINE_ADMISSION_CONFIG="$lab/target/offline.json")
    fi
    ip netns exec "c6-$role" env HOME="$lab/$role" RUST_LOG=ozma_mesh=info,ozma_node=info "${offline[@]}" \
        "$node_bin" --name "c6-$role" --profile vm --cap '' --input-provider fake-recording --http-port "$port" \
        --api-token "$C6_BEARER" --mesh --mesh-transport wg --mesh-ip "10.200.96.$index" \
        --mesh-key-file "$lab/$role/wg.key" --mesh-peer "$(cat "$lab/$remote/record")" \
        --mesh-peer-endpoint "c6-$remote=10.96.0.$remote_index:51820" --mesh-dataplane \
        > "$lab/$role-mesh.log" 2>&1 &
    pids+=("$!")
}
start_mesh peer 1 target 2 17383
start_mesh target 2 peer 1 17384

status() {
    ip netns exec "c6-$1" curl --noproxy '*' -fsS --max-time 2 \
        -H "Authorization: Bearer $C6_BEARER" "http://127.0.0.1:$2/api/v1/connect/status"
}

wait_for_mesh() {
    for _ in {1..15}; do
        if ip -n c6-peer route get 10.200.96.2 2>/dev/null | grep -q 'dev ozma0' && \
            ip -n c6-target route get 10.200.96.1 2>/dev/null | grep -q 'dev ozma0' && \
            ip netns exec c6-peer ping -q -c 1 -W 1 10.200.96.2 >/dev/null; then
            return
        fi
        sleep 0.2
    done
    echo 'Mesh routes or encrypted connectivity unavailable' >&2
    return 1
}

mesh_packets() {
    status "$1" "$2" | jq -er '
        select(.pump.state == "running" and any(.peers[]; .established == true)) |
        .pump.stats.tunnel_to_tun_packets'
}

wait_for_marker() {
    local limit=$((SECONDS + $2))
    until [[ -f $lab/$1 ]]; do
        if ((SECONDS >= limit)); then
            echo "Timed out waiting for $1" >&2
            return 1
        fi
        sleep 0.05
    done
}

wait_for_mesh
# Exercise production listener startup and prove a node API bearer cannot
# authenticate to the dedicated mesh admission API.
response=$(ip netns exec c6-peer curl --noproxy '*' -sS --retry 5 --retry-connrefused --max-time 2 \
    -H "Authorization: Bearer $C6_BEARER" "http://10.200.96.2:17386/api/v1/sessions/missing")
jq -e '.error.code == "unauthorized"' <<< "$response" >/dev/null
peer_before=$(mesh_packets peer 17383)
target_before=$(mesh_packets target 17384)
ip netns exec c6-target "$test_bin" --ignored --exact offline_peer::target --nocapture \
    > "$lab/target.log" 2>&1 &
target_pid=$!
pids+=("$target_pid")
ip netns exec c6-peer "$test_bin" --ignored --exact offline_peer::peer --nocapture \
    > "$lab/peer.log" 2>&1 &
peer_pid=$!
pids+=("$peer_pid")

wait_for_marker cut-link 60
peer_during=$(mesh_packets peer 17383)
target_during=$(mesh_packets target 17384)
((peer_during > peer_before && target_during > target_before))
echo "Established mesh, tunnel-to-TUN packets (peer $peer_before → $peer_during; target $target_before → $target_during)"
if [[ ${C6_LINK_CUT:-loss} == carrier ]]; then
    ip -n c6-peer link set dev c6a down
    ip -n c6-target link set dev c6b down
else
    ip netns exec c6-peer tc qdisc add dev c6a root netem loss 100%
    ip netns exec c6-target tc qdisc add dev c6b root netem loss 100%
fi
touch "$lab/link-down"
wait_for_marker released 11
wait_for_marker unreachable 6
if [[ ${C6_LINK_CUT:-loss} == carrier ]]; then
    ip -n c6-peer link set dev c6a up
    ip -n c6-target link set dev c6b up
else
    ip netns exec c6-peer tc qdisc del dev c6a root
    ip netns exec c6-target tc qdisc del dev c6b root
fi
wait_for_mesh
touch "$lab/restored"
wait "$peer_pid"
wait "$target_pid"
peer_after=$(mesh_packets peer 17383)
target_after=$(mesh_packets target 17384)
((peer_after > peer_during && target_after > target_during))
echo "Restored mesh, tunnel-to-TUN packets (peer $peer_after; target $target_after)"
cat "$lab/target.log" "$lab/peer.log"
