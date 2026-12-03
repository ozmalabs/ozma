# Transport live matrix — operator guide

Status: 2026-12-03. Companion to
[`transport-quic-turn-acceptance.md`](./transport-quic-turn-acceptance.md) and
spec [`transport.quic-turn.md`](./transport.quic-turn.md) §5 Q4/Q5, §6.

`scripts/transport-live-matrix.sh` is the runnable live gate for native QUIC,
TURN relaying, NAT traversal, mesh failover and kernel QUIC. It is deliberately
separate from pull-request CI: rows need root, network namespaces, nftables,
Docker or coturn, and sometimes a kernel module. Run it on a disposable Linux
host or a self-hosted runner.

## Quick start

```bash
# Inspect every command first; no root, containers or namespaces are used.
./scripts/transport-live-matrix.sh --dry-run all

# Unprivileged rows only.
./scripts/transport-live-matrix.sh direct
./scripts/transport-live-matrix.sh turn
./scripts/transport-live-matrix.sh mesh-failover

# Privileged rows (root or passwordless sudo).
sudo ./scripts/transport-live-matrix.sh nat
sudo ./scripts/transport-live-matrix.sh kernel

# Whole matrix; failed rows are collected and reported together.
sudo ./scripts/transport-live-matrix.sh all
```

If UDP/3478 is already in use, choose another port:

```bash
sudo OZMA_LIVE_TURN_PORT=34780 ./scripts/transport-live-matrix.sh all
```

Outputs:

- `target/transport-live-matrix.json` — machine-readable rows.
- `target/transport-live-matrix.txt` — human summary.
- `target/transport-live-logs/` — preserved only when a row failed.

Exit status is `0` when no row failed, `1` when a row failed, `2` for usage or
environment errors. A skipped kernel row is not a failure.

## Prerequisites

| Requirement | Used by | Check / install |
|---|---|---|
| Linux | all | `uname -s` |
| Rust/Cargo with `Cargo.lock` v4 support (1.78+) | all | `cargo --version` |
| `sdk` submodule | all | `git submodule update --init --recursive sdk` |
| root or passwordless `sudo -n` | `nat`, `kernel` | `sudo -n true` |
| `ip`, `nft`, `tc` (with `sch_netem`) | `nat` | `iproute2`, `nftables`, `modprobe sch_netem` |
| Docker (accessible daemon) or local `turnserver` | `turn`, `nat` | `docker info` or `turnserver -h` |
| `openssl`, `base64`, `ss`, `mktemp` | `turn`, `nat` | coreutils/openssl/iproute2 |
| kernel `quic` module (`CONFIG_IP_QUIC=m`) | `kernel` | `modprobe quic`, `/sys/module/quic` |
| libquic on the loader path, or `OZMA_KERNEL_QUIC_LIB` | `kernel` | `ldconfig -p \| grep libquic` |

The Docker path uses `coturn/coturn` with `--network host` and the image's
default user (`nobody`). The generated config is `0644` inside a `0700` temp
directory: the container can read the mounted file, but other local users
cannot traverse the directory. The temp directory is removed on exit.

## Rows

### `direct`

Runs `ozma-transport/tests/quic_loopback.rs` and
`ozma-client/tests/quic_session.rs`. No privileges.

### `turn`

Starts coturn with a short-lived HMAC credential:

- TURN REST username `<unix-expiry>:ozma-live`.
- Password `base64(HMAC-SHA1(static-secret, username))`.
- `static-auth-secret` is generated with `openssl rand -hex 32`, written to a
  config file readable only through the `0700` temp directory, and never
  printed.
- The script exports `OZMA_TURN_SERVERS`, `OZMA_STUN_SERVERS`,
  `OZMA_TURN_USERNAME`, `OZMA_TURN_PASSWORD`, plus the mesh equivalents
  (`OZMA_MESH_RELAY*`).

It then runs real coturn tests, not the in-process fake server:

```bash
cargo test -p ozma-transport --features turn --test live_turn -- --ignored --nocapture
cargo test -p ozma-mesh --test live_turn -- --ignored --nocapture
```

Both tests are `#[ignore]`d and gated by `OZMA_LIVE_TURN=1`. The session test
binds a node listener over one allocation, connects a client through a second
allocation, and echoes a control message. The mesh test exchanges an inner IPv4
packet through two relayed QUIC links. A separate STUN test proves
server-reflexive binding. The row also greps all logs for the password and the
static secret and fails on a match.

### `nat`

Creates three network namespaces:

```
client 10.203.1.10 ── rtr 10.203.1.1 / 10.203.2.1 / 10.203.3.2 ── node 10.203.2.10
                                                       │
                                             host 10.203.3.1 (coturn)
```

- veth pairs `ozc<pid>/rtr-c`, `ozn<pid>/rtr-n`, `ozh<pid>/rtr-h`.
- Router forwarding enabled; nftables `postrouting` masquerade for
  client→node, node→client, and both→host.
- `tc netem delay 10ms` on the router's client and node interfaces.
- coturn listens and relays on `10.203.3.1`.

The row runs `ozma-transport/tests/live_nat.rs` in role mode. A server role runs
inside the node namespace and a client role inside the client namespace, with
the bound address and DER certificate exchanged through a state directory.

1. `nat/direct` — direct QUIC across the masquerading router succeeds.
2. `nat/blocked` — an nftables rule drops UDP/`OZMA_LIVE_NAT_PORT` to
   `10.203.2.10`; the same direct connect must fail.
3. `nat/turn` — with the direct path still blocked, the client connects through
   coturn and echoes a control message.

This proves the relay is usable when direct QUIC is unavailable. Candidate
ordering/automatic selection itself is covered by the in-process candidate
tests; this row is the live network evidence.

### `mesh-failover`

Runs `ozma-mesh/tests/transport_failover.rs` over real loopback UDP sockets:
WireGuard failure drains, QUIC takes over, packets continue, and the guard
asserts a single active transport.

### `kernel`

Probes `/sys/module/quic` or runs `modprobe quic`, checks for libquic, then
runs:

```bash
OZMA_KERNEL_QUIC_TEST=1 cargo test -p ozma-transport \
  --features kernel-quic --test quic_kernel -- --ignored --nocapture
```

If the module or library is absent the row is reported `skip`, not `fail`. If
libquic is outside the loader path:

```bash
sudo OZMA_KERNEL_QUIC_LIB=/opt/libquic/lib/libquic.so \
  ./scripts/transport-live-matrix.sh kernel
```

The pinned kernel API is Linux 7.5 net-next `CONFIG_IP_QUIC=m` (module `quic`).
The handshake still uses userspace libquic/GnuTLS. A kernel-capable runner must
provide both; the userspace backend remains the default elsewhere.

## Coturn details

Docker:

```bash
docker run --rm -d --name ozma-live-turn-$$ --network host \
  -v <tmp>/turnserver.conf:/etc/coturn/turnserver.conf:ro \
  coturn/coturn -c /etc/coturn/turnserver.conf
```

The config enables `use-auth-secret`, UDP/TCP 3478, relay range
`49160-49200`, `allow-loopback-peers` (the loopback TURN row exchanges packets
between two allocations on the same host), and no TLS/DTLS. `--network host`
avoids publishing a large UDP relay range.

Local `turnserver` uses the same generated config and readiness check. The
script waits for `ss -lun` to show the listening port.

## Cleanup and debugging

The exit trap removes coturn containers/processes, the temp state directory,
and the namespaces (which also removes their veths and nft/tc state). It also
removes the host-side `host0` veth. Logs are copied to
`target/transport-live-logs/` only when a row failed.

To inspect a failed run in place:

```bash
sudo OZMA_LIVE_KEEP=1 ./scripts/transport-live-matrix.sh nat
# then, manually:
sudo ip netns list
sudo ip netns exec ozma<pid>-rtr nft list ruleset
docker ps --filter name=ozma-live-turn
```

Clean up a kept run manually:

```bash
sudo ip netns del ozma<pid>-cli; sudo ip netns del ozma<pid>-node
sudo ip netns del ozma<pid>-rtr; sudo ip link del ozh<pid>
docker rm -f ozma-live-turn-<pid>
```

`OZMA_LIVE_NS_PREFIX` overrides the namespace prefix (keep it short; Linux
interface names are limited to 15 characters). `OZMA_LIVE_KEEP=1` skips all
automatic cleanup and is intended for debugging only.

## Common failures

| Symptom | Cause / fix |
|---|---|
| `UDP/3478 is already in use` | set `OZMA_LIVE_TURN_PORT`, or stop the existing TURN service |
| `neither an accessible Docker daemon nor ... turnserver` | add the user to `docker`, start Docker, or install coturn |
| coturn container exits before listening | image pull failure or unreadable mounted config; check `docker logs` |
| `operation not permitted` creating namespaces | run with root or configure passwordless sudo |
| `tc: qdisc ... netem` fails | load `sch_netem`, or use a kernel with netem |
| NAT direct row fails | check `nft list ruleset` in the router namespace and host veth addresses |
| relay row times out | confirm coturn is reachable from both namespaces and relay ports 49160-49200 are free |
| kernel row `skip` | module or libquic absent; this is expected on ordinary hosts |
| `Cargo.lock version 4 requires -Znext-lockfile-bump` | use Rust/Cargo 1.78 or newer |
