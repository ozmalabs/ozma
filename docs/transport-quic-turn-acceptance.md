# QUIC/TURN transport acceptance matrix

Status: Phase Q4/Q5 hardening, 2026-12-03.
Spec: [`transport.quic-turn.md`](../sdk/spec/prose/transport.quic-turn.md) §4.3, §4.5, §5 Q4/Q5, §6.

This document records what the QUIC session path, the QUIC mesh tunnel and the
candidate model prove in automated tests, and what still requires hardware or a
live deployment. It complements the spec; it does not replace the controller
and Connect acceptance work.

## Live acceptance harness

The in-process tests below are the normal CI gate. Rows that need privileges,
real NAT, coturn or kernel facilities are runnable separately with
[`scripts/transport-live-matrix.sh`](../scripts/transport-live-matrix.sh):

```bash
# Inspect every command without root, containers or namespaces.
./scripts/transport-live-matrix.sh --dry-run all

# Each row independently.
./scripts/transport-live-matrix.sh direct
./scripts/transport-live-matrix.sh turn
./scripts/transport-live-matrix.sh turn-tcp
./scripts/transport-live-matrix.sh turn-tls
./scripts/transport-live-matrix.sh turn-cross
./scripts/transport-live-matrix.sh quotas
sudo ./scripts/transport-live-matrix.sh nat
sudo ./scripts/transport-live-matrix.sh nat-fullcone
sudo ./scripts/transport-live-matrix.sh nat-symmetric
sudo ./scripts/transport-live-matrix.sh nat-ipv6
./scripts/transport-live-matrix.sh mesh-failover
sudo ./scripts/transport-live-matrix.sh kernel

# Whole matrix; results are collected per row.
sudo OZMA_LIVE_TURN_PORT=34780 ./scripts/transport-live-matrix.sh all
```

The harness writes `target/transport-live-matrix.json` and
`target/transport-live-matrix.txt`, preserves failed logs under
`target/transport-live-logs/`, and exits non-zero if any required row failed.
Operator details, prerequisites, cleanup and troubleshooting are in
[`transport-live-matrix.md`](./transport-live-matrix.md).

Live prerequisites in brief:

- Linux, Rust/Cargo 1.78+ (workspace `Cargo.lock` v4), `sdk` submodule.
- `turn`/`turn-tcp`/`turn-tls`/`turn-cross`/`quotas`: Docker with
  `coturn/coturn` (pulled on demand) or a local `turnserver`, plus `openssl`,
  `base64` and `ss`. `turn-cross` needs two loopback IPs; `turn-tls` generates
  a throwaway `0600` CA/server key and validates the server certificate.
- `nat`/`nat-fullcone`/`nat-symmetric`: root or passwordless `sudo -n`, `ip`,
  `nft`, `tc`/netem, and the `turn` prerequisites. Creates client/router/node
  namespaces and a host-side veth for coturn.
- `nat-ipv6`: the same privileges plus IPv6 and an IPv6-capable Docker/coturn;
  missing IPv6 is reported as `skip`.
- `kernel`: root/sudo, the kernel `quic` module (`CONFIG_IP_QUIC=m`, Linux 7.5
  net-next API) and libquic on the loader path or via
  `OZMA_KERNEL_QUIC_LIB`. Missing pieces are reported as `skip`.

Expected rows for a fully capable host:

```
direct                   pass   direct QUIC loopback + native client session
turn/live-session        pass   session echo through two real coturn allocations
turn/stun                pass   STUN binding against coturn
turn/live-mesh           pass   mesh tunnel through real coturn
turn/secret-hygiene      pass   TURN credentials absent from logs
turn-tcp/live-session    pass   session echo over TURN/TCP
turn-tcp/live-mesh       pass   mesh tunnel over TURN/TCP
turn-tcp/typed-auth      pass   wrong password is a typed 401
turn-tcp/framing         pass   RFC 5766 stream framing round trip
turn-tls/live-session    pass   session echo over TURN/TLS
turn-tls/live-mesh       pass   mesh tunnel over TURN/TLS
turn-tls/typed-auth      pass   wrong password is a typed 401
turn-tls/wrong-ca        pass   unrelated CA is rejected
turn-cross/permission    pass   listener on A admits a peer relayed through B
quotas/allocations       pass   second allocation is a typed 486/508
quotas/refresh           pass   expired refresh is a typed 437
nat/direct               pass   direct QUIC through nftables masquerade
nat/blocked              pass   direct QUIC is dropped by nftables
nat/turn                 pass   TURN-relayed QUIC with direct UDP blocked
nat-fullcone/direct      pass   direct QUIC through full-cone-style NAT
nat-fullcone/turn        pass   TURN fallback after the direct port is dropped
nat-symmetric/blocked    pass   direct QUIC unavailable behind symmetric NAT
nat-symmetric/turn       pass   TURN is the only usable path
nat-ipv6/direct          pass   direct IPv6 QUIC through nftables masquerade
nat-ipv6/blocked         pass   direct IPv6 QUIC dropped by nftables
nat-ipv6/turn            pass   TURN-relayed IPv6 QUIC with direct blocked
mesh-failover            pass   WG drain -> QUIC switch; single active transport
kernel                   pass   kernel QUIC stream + datagram echo
```

A host without the kernel module/libquic ends with `kernel skip` and exit 0;
a host without IPv6 ends with `nat-ipv6 skip`. The UDP, TCP and TLS TURN rows,
the cross-server permission row, the quota rows and the IPv4/IPv6 NAT rows were
executed on 2026-12-03 with coturn containers and namespace topologies. Kernel
parity remains gated on a kernel-capable runner.

## Test matrix

| Path | Scenario | Automated coverage | Layer |
|---|---|---|---|
| Direct QUIC session | Client connects to the node's host candidate | `ozma-client` candidate tests, `ozma-transport` director tests | In-process |
| Session QUIC over TURN | Client allocates a relay, channel-binds the node's relayed endpoint and echoes a session frame through a fake TURN server | `ozma-transport/tests/quic_relay.rs::session_quic_echo_over_turn_relay` | In-process |
| Session QUIC over live TURN | Two real coturn allocations carry a pinned QUIC control echo; the TURN password and static secret must stay out of logs | `ozma-transport/tests/live_turn.rs`, `scripts/transport-live-matrix.sh turn` | Live |
| STUN over live TURN | Binding against coturn's STUN listener returns a mapped address | `ozma-transport/tests/live_turn.rs::live_stun_binding_reports_a_mapped_address` | Live |
| Mesh QUIC over live TURN | Two mesh peers exchange an inner IPv4 packet through real coturn allocations with no direct path | `ozma-mesh/tests/live_turn.rs`, `scripts/transport-live-matrix.sh turn` | Live |
| TURN over TCP | coturn with no UDP listener; session and mesh echo; wrong password is typed; raw STUN Binding verifies RFC 5766 stream framing | `ozma-transport/tests/live_turn.rs`, `ozma-mesh/tests/live_turn.rs`, `scripts/transport-live-matrix.sh turn-tcp` | Live |
| TURN over TLS | coturn `tls-listening-port` with a throwaway CA; session and mesh echo validate the server certificate; an unrelated CA is a typed TLS failure | `ozma-transport/tests/live_turn.rs`, `ozma-mesh/tests/live_turn.rs`, `scripts/transport-live-matrix.sh turn-tls` | Live |
| Cross-server TURN permission | Listener on TURN A authorizes B's relay IP; client allocates on B and reaches A | `ozma-transport/tests/live_turn.rs::live_cross_server_turn_permission_admits_peer_relay_ip`, `scripts/transport-live-matrix.sh turn-cross` | Live |
| Relay quotas | coturn user/total quota rejects a second allocation with 486/508; close releases it; refresh after max lifetime is 437; no secret leaks | `ozma-transport/tests/live_turn.rs`, `scripts/transport-live-matrix.sh quotas` | Live |
| NAT direct and TURN fallback | Direct QUIC through nftables masquerade; the direct port is then dropped and the same client connects through coturn | `ozma-transport/tests/live_nat.rs`, `scripts/transport-live-matrix.sh nat` | Live/namespaces |
| Full-cone-style NAT | Direct QUIC succeeds, then the direct port is dropped and TURN fallback succeeds | `ozma-transport/tests/live_nat.rs`, `scripts/transport-live-matrix.sh nat-fullcone` | Live/namespaces |
| Symmetric-NAT emulation | Direct QUIC is dropped before the client starts; TURN is the only path | `ozma-transport/tests/live_nat.rs`, `scripts/transport-live-matrix.sh nat-symmetric` | Live/namespaces |
| IPv6 NAT matrix | Direct, blocked and TURN-relayed IPv6 QUIC through `ip6` masquerade; skip when IPv6/coturn is unavailable | `ozma-transport/tests/live_nat.rs`, `scripts/transport-live-matrix.sh nat-ipv6` | Live/namespaces |
| Session relay offer | Node binds a relay listener at startup and advertises the candidate only after the allocation; expiry removes it | `ozma-node/tests/quic_session.rs` | In-process |
| TURN response integrity | Authenticated success must carry valid MESSAGE-INTEGRITY; attributes after it (except a final FINGERPRINT), truncated/overlong header lengths, and bad fingerprints are rejected | `ozma-turn/src/{message,client}.rs` unit tests (`success_without_message_integrity_is_rejected`, `success_with_appended_attributes_is_rejected`, `success_with_truncated_integrity_header_is_rejected`, `success_with_bad_fingerprint_is_rejected`) | Pure/In-process |
| QUIC descriptor pin | Missing, empty or malformed SHA-256 pins fail with `client.certificate-pin`; a well-formed mismatch stays `client.certificate` | `ozma-client/src/cert.rs` unit tests | Pure |
| Controller TURN credentials | HMAC-SHA1 format, TTL/expiry, typed missing secret/not configured, read scope, registration response shape, secret absent from responses/logs | `tests/unit/controller/test_turn_credentials.py` | Pure/API |
| Node TURN credential injection | Registration/prefetch parsing, expired credential rejection, precedence over environment relay for mesh and session config | `ozma-node/src/registration.rs` unit tests | Pure |
| Controller mesh CA | CA creation/reload, `0700`/`0600` permissions, 10-year CA, CSR signing, SAN/CN mismatch, statement expiry | `tests/unit/controller/test_mesh_ca.py` | Pure/API |
| Mesh CA revocation feed | Revoke/unrevoke by node/fingerprint/serial, signed canonical feed verify, tamper/expiry rejection, stale feed keeps the prior set | `tests/unit/controller/test_mesh_revocations.py`, `ozma-mesh/src/revocations.rs` unit tests | Pure/API |
| CA rotation overlap | Current+previous chain advertised, old leaf accepted during overlap, rejected after the deadline; rotation endpoint warnings | `tests/unit/controller/test_mesh_revocations.py`, `ozma-mesh/src/quic_tunnel.rs` unit tests | Pure/API |
| Mesh enrollment auth | Node token required for enroll/revocations/TURN when auth is enabled, one-time registration token, typed fallback | `tests/unit/controller/test_mesh_revocations.py`, `tests/unit/controller/test_turn_credentials.py`, `ozma-node/src/mesh_enrollment.rs` unit tests | Pure/API |
| Registration mesh CA fields | `mesh_ca_csr` request, `mesh_ca_certificate`/`mesh_ca_chain`/`mesh_ca_expires_at` response, bad CSR does not fail registration, disabled CA omits fields | `tests/unit/controller/test_mesh_ca.py`, `ozma-node/src/registration.rs` unit tests | API/Pure |
| Controller-issued identity persistence | PEM leaf/chain parse, chain+SAN+key validation, private files, malformed response leaves the old identity | `ozma-mesh/tests/quic_enrollment.rs` | In-process |
| CA vs self-signed trust mode | `provision_with_issued`/`from_issued` selects `MeshCa`; self-signed config stays `SelfSignedPin` | `ozma-mesh/tests/quic_enrollment.rs` | In-process |
| Mesh CA rotation | Re-enrollment keeps the old QUIC link, new handshakes use the new leaf, listener/connector reload under the same CA; near-expiry renewal threshold | `ozma-mesh/tests/quic_enrollment.rs` | In-process |
| Direct candidate fails | Host candidate is closed; the TURN relay candidate allocates and carries the session | `ozma-client/src/session.rs::direct_candidate_failure_falls_back_to_a_turn_relay_candidate` | In-process |
| Direct candidate wins | A reachable host candidate is selected without allocating the relay | `ozma-client/src/session.rs::direct_candidate_wins_over_a_reachable_relay_candidate` | In-process |
| Explicit relay failure | Relay-only candidate with an unreachable TURN server fails typedly; the direct descriptor endpoint is not dialled | `ozma-client/src/session.rs::failed_relay_candidate_does_not_fall_back_to_a_direct_dial` | In-process |
| Allocation expiry | A lapsed relay allocation returns typed `transport.unavailable` and is no longer advertised | `ozma-transport/tests/quic_relay.rs::expired_relay_allocation_is_a_typed_transport_failure`, `ozma-node/tests/quic_session.rs::expired_relay_allocation_is_no_longer_advertised` | In-process |
| All candidates fail | Typed `transport.unavailable` with per-endpoint attempt details | `ozma-client/src/session.rs::unreachable_candidates_are_a_typed_transport_failure` | In-process |
| Candidate ordering | Host/server-reflexive before relay, priority within a class, expiry and dedupe | `ozma-client-core/src/candidate.rs` | Pure |
| Candidate IPv6 | Bracketed IPv6 host candidate preserved through ordering | `ozma-client-core/src/candidate.rs` | Pure |
| Host gathering IPv6 | IPv4 and IPv6 interface addresses become host candidates | `ozma-transport/src/candidate.rs` | Pure |
| QUIC mesh direct | Two authenticated endpoints exchange inner packets | `ozma-mesh/tests/quic_tunnel.rs` | In-process |
| QUIC mesh relay | No direct path; two endpoints exchange packets through a fake TURN server | `ozma-mesh/tests/quic_relay.rs` | In-process |
| QUIC mesh IPv6 | Version-6 inner packets use the same MTU acceptance/rejection rules | `ozma-mesh/tests/quic_tunnel.rs`, `quic_relay.rs` | In-process |
| MTU 1280 (requested) | Effective MTU is clamped to the QUIC datagram budget and never exceeds 1280 | `ozma-mesh/tests/quic_tunnel.rs::ipv6_packets_use_the_same_mtu_boundary` | In-process |
| MTU 1200 (relay) | Relayed path never exceeds `TURN_RELAY_QUIC_MTU`; boundary accepted, `+1` typed | `ozma-mesh/tests/quic_relay.rs::relayed_ipv6_packets_stay_inside_the_turn_mtu` | In-process |
| WG auto preference | Both transports advertised, `auto` selects WireGuard | `ozma-mesh/tests/transport_failover.rs`, `ozma-mesh/src/transport.rs` | In-process |
| WG failure → QUIC | Drain WG, guard switches to QUIC, packets continue both ways | `ozma-mesh/tests/transport_failover.rs::wireguard_failure_drains_then_quic_takes_over` | In-process |
| Direct QUIC failure → TURN | QUIC-only peer loses direct socket; connector re-dials and relays through fake TURN | `ozma-mesh/tests/transport_failover.rs::direct_quic_failure_falls_back_to_turn_relayed_quic` | In-process |
| Explicit `wg`/`quic` | No silent fallback; typed conflict when failover is requested | `ozma-mesh/tests/transport_failover.rs`, `ozma-mesh/src/transport.rs` | In-process |
| Single active transport | Guard refuses a second transport and switches atomically after drain | `ozma-mesh/src/transport.rs` unit tests | Pure |
| WebTransport offer | Browser flattens offer/descriptor candidates, keeps secure unexpired HTTPS entries, filters TURN allocations, orders host→srflx→relay and falls back to the single descriptor when none are usable; native selection unchanged | `web/session-candidates.test.mjs`; `ozma-client-core/src/session.rs` unit tests | Pure/Node |
| WebTransport profile | Native proof client always pins a SHA-256 certificate hash; the classical `wtransport` browser profile has no certificate-validation bypass feature | `ozma-transport/src/webtransport.rs` build/API surface | Pure |

### Failover semantics

- `auto` prefers WireGuard while both peers support it.
- `MeshManager::failover_transport(peer, failed)` is the only switch entry
  point. It requires the failed transport to be the active one, closes the old
  QUIC links (or drops the WireGuard tunnel), and only then dials the
  replacement.
- The replacement is selected from the transports both sides still support,
  excluding the failed transport. A QUIC-only peer keeps QUIC so the
  direct-first/TURN-second connector can choose a relay. A WireGuard-only peer
  gets a typed error.
- `MeshTransportGuard::switch` performs the old→new transition under one lock,
  so a concurrent selector cannot leave both transports marked active.
- `send_to_peer` uses a QUIC link only when QUIC is the active transport, so a
  standby inbound QUIC connection cannot bypass WireGuard selection.
- Explicit `OZMA_MESH_TRANSPORT=wg|quic` never fails over. Callers get
  `MeshError::TransportConflict` and the original transport stays active.

### Client candidate selection

Native `ozma-client` connects through `ozma-client-core::session_candidates`:

1. Merge session-wide and per-descriptor candidates.
2. Drop expired and unsupported-mode candidates; deduplicate by mode/endpoint.
3. Sort direct host/server-reflexive first, then relay; descending priority
   inside each class.
4. Try each endpoint with the descriptor's ALPN and channel map, replacing the
   endpoint and pin with the candidate's when provided. A candidate that
   carries a `TurnRelay` allocates its own TURN relay, channel-binds the
   candidate endpoint, and runs the QUIC handshake through the relayed socket;
   a relay candidate without allocation data is a typed failure and is never
   dialled as a direct host.
5. Return `transport.unavailable` with an `attempts` detail list if every
   candidate fails. A relay failure does not retry a direct path for the same
   candidate; later candidates in the offer's ordering may still be tried.

Offers without a `candidates` field keep the legacy single-descriptor endpoint
path, so older node/controller combinations are unaffected.

The node allocates its session relay at startup and binds a second QUIC
listener over it with the direct listener's certificate. Both directions use
the shared `ozma-turn` `TurnRelaySocket`; TURN permissions are created for the
relay server's own addresses, so a client relaying through the same server can
reach the node.

Cross-server relaying is supported when the controller signals the peer relay
IP: `TurnRelay::permission_ips` (JSON runtime field, not in the protobuf/SDK
contract yet) becomes `TurnRelayConfig::permission_ips`, and
`QuicServer::bind_relay` creates the per-IP permission before accepting. The
`turn-cross` live row proves two coturn servers with distinct relay IPs. The
controller must refresh the permission before its five-minute lifetime if the
session outlives it; see the operator guide.

### WebTransport divergence (Q4)

The native and browser clients share the candidate schema and the offer, but
their selection mechanics differ:

- Native QUIC receives UDP `host:port` candidates, allocates TURN for relay
  candidates, and can retry a different endpoint per attempt. It uses the same
  ordering as the mesh connector: direct first, relay second.
- A browser WebTransport client can only dial `https://` origins.
  `web/session-candidates.mjs` flattens the offer and descriptor candidates,
  keeps secure unexpired QUIC/WebTransport entries with an HTTPS endpoint, and
  drops TURN allocation candidates (`mode: "relay"`, a `relay` object, or a
  `turn:` endpoint). Host, server-reflexive and relay origins sort in that
  order, then by descending priority, with duplicate endpoints removed.
  `web/main.js` tries each candidate with a cloned single-descriptor offer,
  reports per-endpoint attempts on failure, and keeps the legacy
  single-descriptor path when no candidate is usable.
- A relay candidate that the node publishes as an `https://` origin is usable:
  the node owns the relay and the page dials the URL like any other WebTransport
  origin. The W3C API cannot allocate or drive TURN itself, so a TURN allocation
  candidate is never attempted in the browser.
- This is a transport-adapter limitation, not a wire change: the offer carries
  the same candidates for both clients. Mid-session migration remains HTTP/3
  connection migration; candidate selection happens at connect time.
- WebTransport is an explicit **classical browser profile**, not the native
  hybrid profile. The listener uses `wtransport`'s ring defaults and a
  generated ECDSA P-256 identity; the native proof client and browsers pin its
  SHA-256 through `serverCertificateHashes`. It does not negotiate
  `X25519MLKEM768`. The former `webtransport-insecure` feature and
  `connect_without_validation` API are removed, so release builds have no
  certificate-validation bypass path. Qualifying browser hybrid TLS is
  separate work.

## Not covered automatically (hardware/live only)

| Area | Why | Required evidence |
|---|---|---|
| Real CPE NAT mapping/filtering | `nat-fullcone` and `nat-symmetric` emulate the usable/blocked outcome, not every vendor's port-allocation and filtering rules | Operator CPE matrix with full-cone, address-restricted and symmetric devices |
| IPv6 CPE firewalls and PMTUD | `nat-ipv6` uses namespaces with a documentation prefix, not a real IPv6 access network | IPv6 CPE/router with PMTUD and firewall logs |
| Cross-server TURN in the controller | The live row proves the transport; the controller must learn and signal `permission_ips` and refresh permissions before the 5-minute lifetime | Controller/Connect acceptance with two TURN regions and a session longer than 5 minutes |
| Kernel QUIC backend on real kernel | The live echo is env-gated and needs the kernel `quic` module + libquic; ordinary hosts skip it | `sudo ./scripts/transport-live-matrix.sh kernel`, or `OZMA_KERNEL_QUIC_TEST=1 cargo test -p ozma-transport --features kernel-quic --test quic_kernel -- --ignored --nocapture` on a kernel-capable host | Live |
| Hardware WireGuard module absence | In-process managers use userspace boringtun | Boot an SBC/VM without the `wireguard` module and verify mesh routes/DNS |
| MTU/PMTUD black holes on real links | Loopback does not exercise path MTU discovery | Long-haul/lossy link with 1280/1200 payloads and PMTUD probes |
| Production quota tuning and abuse response | coturn flags are exercised live; account/tenant policy and alerting live in Connect/cloud-controller | Connect/cloud-controller acceptance suite with 486/508 alerts and per-tenant caps |
| Multi-seat and per-VM soft-node transports | Requires QEMU/KVM harness | `dev/` QEMU stack with per-seat candidate offers |
| Certificate rotation during a live relayed session | Needs wall-clock TTL expiry | Live soak test longer than the leaf/allocation lifetime |
| Browser WebTransport TURN/candidate migration | Browser API cannot allocate TURN or switch ICE candidates mid-session; selection is connect-time only | Manual browser matrix with host/server-reflexive candidates and a node-published HTTPS relay origin |

## Acceptance checklist mapping

- Direct and TURN-relayed native QUIC sessions: automated end to end with the
  fake TURN server (session offer, relay listener, client allocation, session
  Hello/echo); a real coturn container remains a live gate.
- Offers carry host/srflx/relay candidates with expiry and the client reports a
  typed path failure: automated.
- Browser WebTransport candidate selection: the pure selector test covers host
  to server-reflexive to relay ordering, priority, expiry, dedupe, malformed
  offers and TURN-allocation filtering; connect-time per-endpoint retry is
  wired in `web/main.js`. Because the W3C API cannot allocate TURN, a real
  browser matrix for the chosen HTTPS relay origin remains manual.
- Credentials are short-lived and absent from logs/events: controller issuance,
  registration response shape, TTL expiry, typed missing-secret errors, node
  parsing/injection and environment-precedence are automated in
  `tests/unit/controller/test_turn_credentials.py` and
  `ozma-node/src/registration.rs`; the live harness also asserts the generated
  coturn password and static secret never appear in logs. coturn's server-side
  TTL enforcement remains a live gate.
- Kernel QUIC parity: the adapter implements bind/connect/accept, bidi and uni
  streams, `QUIC_STREAM_INFO` ids, and RFC 9221 datagrams behind
  `kernel-quic`. UAPI/CMSG layout, PEM hygiene, typed missing-libquic errors and
  auto fallback are automated. The end-to-end echo (control stream + video
  datagram) is env-gated (`OZMA_KERNEL_QUIC_TEST=1`) and skips when the `quic`
  module or libquic is absent; `scripts/transport-live-matrix.sh kernel` is the
  operator entry point on a kernel-capable host.
- UDP-blocked fallback to TCP/TLS TURN: automated live in `turn-tcp` and
  `turn-tls` (session and mesh echo, typed auth, RFC 5766 stream framing and
  wrong-CA rejection). TCP-interleaved RTSP remains a separate adapter.
- Metrics expose candidate type, RTT/loss, relay usage and fallback reason:
  transport metrics exist; dashboard wiring is controller work.
- Mesh link over QUIC without WireGuard: automated in-process; the live TURN
  row proves a relayed mesh link with real coturn.
- Mesh CA revocation and CA-rotation overlap: signed feed verification,
  tamper/expiry rejection, stale-feed retention, revoke/unrevoke and the
  current+previous trust window are automated; a live soak across the overlap
  deadline remains an operator gate.
- QUIC through TURN and WG→QUIC failover without an indefinite route drop:
  automated in-process with fake TURN.
- `auto|wg|quic` selection and single-active transport: automated.
- MTU/PMTUD at 1280 and lower: automated at the datagram boundary; real path
  PMTUD remains live.
- Docs/SDK prose: this document plus the spec; SDK prose is a separate publish
  step.
