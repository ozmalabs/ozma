# Transport live matrix — operator guide

Status: 2026-12-03. Companion to
[`transport-quic-turn-acceptance.md`](./transport-quic-turn-acceptance.md) and
spec [`transport.quic-turn.md`](../sdk/spec/prose/transport.quic-turn.md) §5 Q4/Q5, §6.

`scripts/transport-live-matrix.sh` is the runnable live gate for native QUIC,
TURN relaying (UDP, TCP and TLS), NAT traversal, mesh failover, relay quotas and
kernel QUIC. It is deliberately separate from pull-request CI: rows need root,
network namespaces, nftables, Docker or coturn, and sometimes a kernel module.
Run it on a disposable Linux host or a self-hosted runner.

## Quick start

```bash
# Inspect every command first; no root, containers or namespaces are used.
./scripts/transport-live-matrix.sh --dry-run all

# Unprivileged rows only.
./scripts/transport-live-matrix.sh direct
./scripts/transport-live-matrix.sh turn
./scripts/transport-live-matrix.sh turn-tcp
./scripts/transport-live-matrix.sh turn-tls
./scripts/transport-live-matrix.sh turn-cross
./scripts/transport-live-matrix.sh quotas
./scripts/transport-live-matrix.sh mesh-failover

# Privileged rows (root or passwordless sudo).
sudo ./scripts/transport-live-matrix.sh nat
sudo ./scripts/transport-live-matrix.sh nat-fullcone
sudo ./scripts/transport-live-matrix.sh nat-symmetric
sudo ./scripts/transport-live-matrix.sh nat-ipv6
sudo ./scripts/transport-live-matrix.sh kernel

# Whole matrix; failed rows are collected and reported together.
sudo ./scripts/transport-live-matrix.sh all
```

If UDP/3478 is already in use, choose another port:

```bash
sudo OZMA_LIVE_TURN_PORT=34780 ./scripts/transport-live-matrix.sh all
```

TURN/TCP and TURN/TLS do not bind UDP on the client-facing port, but coturn may
still reserve relay ports; pick a free port when another TURN service is
running. `OZMA_LIVE_NAT_PORT` changes the direct QUIC port used by the NAT rows.

Outputs:

- `target/transport-live-matrix.json` — machine-readable rows.
- `target/transport-live-matrix.txt` — human summary.
- `target/transport-live-logs/` — preserved only when a row failed.

Exit status is `0` when no row failed, `1` when a row failed, `2` for usage or
environment errors. A skipped kernel or IPv6 row is not a failure.

## Prerequisites

| Requirement | Used by | Check / install |
|---|---|---|
| Linux | all | `uname -s` |
| Rust/Cargo with `Cargo.lock` v4 support (1.78+) | all | `cargo --version` |
| `sdk` submodule | all | `git submodule update --init --recursive sdk` |
| root or passwordless `sudo -n` | `nat*`, `kernel` | `sudo -n true` |
| `ip`, `nft`, `tc` (with `sch_netem`) | `nat`, `nat-fullcone`, `nat-symmetric` | `iproute2`, `nftables`, `modprobe sch_netem` |
| `ip`, `nft` | `nat-ipv6` | IPv6 enabled on the host (`/proc/net/if_inet6`) |
| Docker (accessible daemon) or local `turnserver` | all `turn*` and `nat*` rows | `docker info` or `turnserver -h` |
| `openssl`, `base64`, `ss`, `mktemp` | all `turn*`, `nat*`, `quotas` rows | coreutils/openssl/iproute2 |
| two loopback IPs (`127.0.0.2`, `127.0.0.3`) | `turn-cross` | Linux loopback covers 127.0.0.0/8 by default |
| kernel `quic` module (`CONFIG_IP_QUIC=m`) | `kernel` | `modprobe quic`, `/sys/module/quic` |
| libquic on the loader path, or `OZMA_KERNEL_QUIC_LIB` | `kernel` | `ldconfig -p \| grep libquic` |

The Docker path uses `coturn/coturn` with `--network host` and the image's
default user (`nobody`). TURN/TLS runs the container as the invoking uid so the
throwaway `0600` key can be mounted and read without widening permissions. The
generated config is `0644` inside a `0700` temp directory: the container can
read the mounted file, but other local users cannot traverse the directory. The
temp directory is removed on exit.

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

### `turn-tcp`

Runs the same session and mesh echo tests over TURN/TCP. coturn starts with
`no-udp`; the plain TCP listener uses `listening-port`, so there is no UDP
client-facing listener. TURN stream framing is the RFC 5766 framing: STUN
messages use the STUN header length and ChannelData uses its own length field
(padded to four bytes). There is no extra two-byte prefix. A raw STUN Binding
round trip verifies the framing, and a wrong password must be a typed
authentication failure.

Rows: `turn-tcp/live-session`, `turn-tcp/live-mesh`, `turn-tcp/typed-auth`,
`turn-tcp/framing`, `turn-tcp/secret-hygiene`.

### `turn-tls`

Generates a throwaway CA and server certificate with `openssl`:

- CA key and server key are `0600`; the temp directory is `0700`.
- Server SANs are `localhost`, `127.0.0.1` and `::1`.
- The client validates the server against the generated CA; there is no
  insecure mode. `OZMA_TURN_TLS_CA_DER` points at the DER CA for the test.
- A second, unrelated CA is used for a negative test. `OZMA_TURN_TLS_WRONG_CA_DER`
  makes the allocation fail with a typed TLS error (`TurnError::Tls`), not a
  silent fallback.

coturn starts with `tls-listening-port`, `cert`, `pkey`, `no-udp` and `no-tcp`.
Rows: `turn-tls/live-session`, `turn-tls/live-mesh`, `turn-tls/typed-auth`,
`turn-tls/wrong-ca`, `turn-tls/secret-hygiene`.

### `turn-cross`

Starts two coturn servers on distinct loopback IPs with the same static secret:

```
TURN A  127.0.0.2:3478  relay 127.0.0.2   (node listener)
TURN B  127.0.0.3:3478  relay 127.0.0.3   (client allocation)
```

The listener on A authorizes B's relay IP (`127.0.0.3`) as a TURN permission,
then a client allocates on B and connects to A's relayed endpoint. The echo
proves cross-server relaying works once the peer relay IP is authorized. TURN
permissions are keyed by IP, not port, and expire after five minutes unless
refreshed.

Rows: `turn-cross/permission`, `turn-cross/secret-hygiene`.

### `quotas`

Starts coturn with:

```
user-quota=1
total-quota=1
max-bps=100000
max-allocate-lifetime=10
max-allocate-timeout=10
```

coturn 4.19 has no `--max-allocations` flag. `user-quota` and `total-quota`
are the allocation caps; `max-allocate-lifetime` bounds how long an allocation
may live; `max-bps` caps per-session bandwidth. The row asserts:

- a second allocation over the quota fails with a typed 486/508
  (`TurnError::Server`), and no credential appears in the error;
- closing an allocation releases the quota after coturn's timer tick;
- a refresh after the server-side lifetime is a typed 437.

Rows: `quotas/allocations`, `quotas/refresh`, `quotas/secret-hygiene`.

Production quota guidance:

- Set `user-quota` and `total-quota` from the relay's memory/port budget, not
  from the number of users. Every allocation holds a relay port pair.
- Set `max-bps` per session and `bps-capacity` globally; both are server-side
  limits, so clients cannot opt out.
- Keep `max-allocate-lifetime` short (for example 300–600 s) and let clients
  refresh; this bounds stale allocations after a crash.
- Enforce per-tenant limits in the controller/Connect as well. coturn quotas
  are per username/total, not per account or session class.
- Alert on 486/508 rates. A client that keeps retrying a quota rejection is
  either misconfigured or abusive.
- Treat the TURN REST secret as a signing key. Rotate it, keep it out of logs,
  and issue usernames with short expiry windows.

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

### `nat-fullcone`

Uses the same IPv4 topology, but the direct path is allowed first and then the
QUIC port is dropped before the relay attempt. It proves both halves of a
full-cone-style NAT: direct QUIC succeeds, and TURN fallback works when the
direct mapping is no longer usable.

Rows: `nat-fullcone/direct`, `nat-fullcone/turn`,
`nat-fullcone/secret-hygiene`.

### `nat-symmetric`

Uses the IPv4 topology with the direct QUIC port dropped before the client
starts. This emulates the practical effect of endpoint-dependent (symmetric)
mapping: a direct path learned for one destination is not reusable, so TURN is
the only usable path. It is a deterministic emulation, not a faithful
port-allocation model of every CPE; real symmetric-NAT hardware remains a
hardware-only row.

Rows: `nat-symmetric/blocked`, `nat-symmetric/turn`,
`nat-symmetric/secret-hygiene`.

### `nat-ipv6`

Creates the equivalent IPv6 topology with documentation-prefix addresses
(`2001:db8:203::/48`):

```
client 2001:db8:203:1::10 ── rtr … ── node 2001:db8:203:2::10
                                      host 2001:db8:203:3::1 (coturn)
```

- IPv6 forwarding and `ip6 saddr … masquerade` rules in the router namespace.
- coturn uses an IPv6 `listening-ip`/`relay-ip` and
  `allocation-default-address-family=ipv6`.
- Direct IPv6 QUIC, the nftables drop, and TURN fallback run with the same
  roles as `nat`.
- The row is reported `skip` when IPv6 is unavailable or Docker/coturn cannot
  bind the IPv6 address; the skip detail names the reason.

Rows: `nat-ipv6/direct`, `nat-ipv6/blocked`, `nat-ipv6/turn`,
`nat-ipv6/secret-hygiene`.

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

## Cross-server TURN permission signalling

TURN permissions are per allocation and per peer IP (RFC 5766 §8). A node
listener normally authorizes the TURN server's own address because a client
allocating on the same server presents that address. If the controller places
the client's allocation on a different TURN server, the listener must authorize
that server's relay IP before the client's QUIC Initial arrives.

The runtime carrier is `TurnRelay::permission_ips` (JSON only; the protobuf/SDK
contract does not carry it yet) and `TurnRelayConfig::permission_ips`. The
controller must:

1. Learn the client's TURN relay IP (not its port) from the allocation or the
   relay service's API.
2. Signal it to the node before the offer is published, for example in the
   registration/session preparation response.
3. Refresh the permission before its five-minute lifetime if the session
   outlives it. Recreating the allocation invalidates the old permission.

`QuicServer::bind_relay` authorizes each configured permission IP after the
allocation succeeds; a failed permission is a typed `transport.unavailable`.
`TurnAllocation::create_permission_ip(ip)` is the low-level API for other
listeners. The `turn-cross` live row is the end-to-end proof with two coturn
servers.

## Coturn details

Docker:

```bash
docker run --rm -d --name ozma-live-turn-$$ --network host \
  -v <tmp>/turnserver.conf:/etc/coturn/turnserver.conf:ro \
  coturn/coturn -c /etc/coturn/turnserver.conf
```

The config enables `use-auth-secret`, relay range `49160-49200`,
`allow-loopback-peers` (the loopback TURN rows exchange packets between
allocations on the same host), and the selected client transport. TURN/TCP uses
`no-udp`; TURN/TLS uses `tls-listening-port` plus the generated cert/key and
`no-udp`/`no-tcp`. `--network host` avoids publishing a large UDP relay range.

Local `turnserver` uses the same generated config and readiness check. The
script waits for `ss -lun` or `ss -ltn` on the selected address and port.

## Cleanup and debugging

The exit trap removes coturn containers/processes, the temp state directory,
the TLS material, and the namespaces (which also removes their veths and
nft/tc state). It also removes the host-side veths. Logs are copied to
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
interface names are limited to 15 characters). `OZMA_LIVE_KEEP=1` skips the
automatic trap cleanup and is intended for debugging only.
`OZMA_LIVE_TURN_VERBOSE=1` adds coturn's `verbose` directive for transport
diagnostics; it never prints credentials.

## Common failures

| Symptom | Cause / fix |
|---|---|
| `UDP/3478 is already in use` | set `OZMA_LIVE_TURN_PORT`, or stop the existing TURN service |
| `neither an accessible Docker daemon nor ... turnserver` | add the user to `docker`, start Docker, or install coturn |
| coturn container exits before listening | image pull failure or unreadable mounted config/cert; check `docker logs` |
| TURN/TCP times out but the connection is accepted | the client must use RFC 5766 stream framing (header lengths, no extra prefix); see `live_tcp_stream_uses_standard_turn_framing` |
| TURN/TLS `UnknownIssuer` | the client is not using the generated CA; set `OZMA_TURN_TLS_CA_DER` |
| TURN/TLS `invalid peer certificate` with the correct CA | check the certificate SAN covers the URL host/IP |
| `operation not permitted` creating namespaces | run with root or configure passwordless sudo |
| `tc: qdisc ... netem` fails | load `sch_netem`, or use a kernel with netem |
| NAT direct row fails | check `nft list ruleset` in the router namespace and host veth addresses |
| relay row times out | confirm coturn is reachable from both namespaces and relay ports 49160-49200 are free |
| `nat-ipv6 skip` | IPv6 or Docker IPv6 is unavailable; the skip detail names the failing address |
| `440 Address Family not Supported` from coturn | set `allocation-default-address-family=ipv6` for an IPv6 relay |
| `403 Forbidden IP` from coturn | coturn rejects ULA/link-local peers; use global-scope addresses or an explicit allow rule |
| kernel row `skip` | module or libquic absent; this is expected on ordinary hosts |
| `Cargo.lock version 4 requires -Znext-lockfile-bump` | use Rust/Cargo 1.78 or newer |

## Hardware-only rows

These still need operator hardware or a deployment and are not proven by the
live matrix:

- Real full-cone/symmetric/address-dependent CPE NAT behaviour (the rows
  emulate the usable/blocked outcome, not every mapping/filtering combination).
- IPv6 CPE firewalls and PMTUD black holes over a real path.
- WireGuard kernel-module absence on an SBC/VM boot.
- Multi-seat and per-VM soft-node candidate offers under QEMU/KVM.
- Certificate rotation and allocation refresh across a live session longer than
  the leaf/allocation lifetime.
- Browser WebTransport candidate migration (the browser API has no endpoint
  switching).
