# QUIC/TURN transport acceptance matrix

Status: Phase Q4/Q5 hardening, 2026-12-03.
Spec: [`transport.quic-turn.md`](./transport.quic-turn.md) §4.3, §4.5, §5 Q4/Q5, §6.

This document records what the QUIC session path, the QUIC mesh tunnel and the
candidate model prove in automated tests, and what still requires hardware or a
live deployment. It complements the spec; it does not replace the controller
and Connect acceptance work.

## Test matrix

| Path | Scenario | Automated coverage | Layer |
|---|---|---|---|
| Direct QUIC session | Client connects to the node's host candidate | `ozma-client` candidate tests, `ozma-transport` director tests | In-process |
| Session QUIC over TURN | Client allocates a relay, channel-binds the node's relayed endpoint and echoes a session frame through a fake TURN server | `ozma-transport/tests/quic_relay.rs::session_quic_echo_over_turn_relay` | In-process |
| Session relay offer | Node binds a relay listener at startup and advertises the candidate only after the allocation; expiry removes it | `ozma-node/tests/quic_session.rs` | In-process |
| Controller TURN credentials | HMAC-SHA1 format, TTL/expiry, typed missing secret/not configured, read scope, registration response shape, secret absent from responses/logs | `tests/unit/controller/test_turn_credentials.py` | Pure/API |
| Node TURN credential injection | Registration/prefetch parsing, expired credential rejection, precedence over environment relay for mesh and session config | `ozma-node/src/registration.rs` unit tests | Pure |
| Controller mesh CA | CA creation/reload, `0700`/`0600` permissions, 10-year CA, CSR signing, SAN/CN mismatch, statement expiry | `tests/unit/controller/test_mesh_ca.py` | Pure/API |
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
| WebTransport offer | Browser descriptor selection is unchanged; candidates are not consumed by the browser adapter | `ozma-client-core/src/session.rs` unit tests; see divergence below | In-process |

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
reach the node. Cross-server permission signalling remains future work.

### WebTransport divergence (Q4)

The native and browser clients share the candidate schema and the offer, but
their selection mechanics differ:

- Native QUIC receives UDP `host:port` candidates and can retry a different
  endpoint per attempt. It uses the same ordering as the mesh connector:
  direct first, relay second.
- WebTransport in a browser is constrained by the W3C API: the page is given
  one `https://` origin and does not get local ICE candidate gathering or
  endpoint switching. `webtransport_descriptor()` therefore continues to
  return the node's WebTransport (HTTPS) descriptor unchanged. Session
  candidates remain informational for browser diagnostics; the browser relies
  on HTTP/3 connection migration and the relay origin provided by the node.
- This is a transport-adapter limitation, not a wire change: the offer still
  carries the same candidates, and a native WebTransport client may apply the
  ordering itself.

## Not covered automatically (hardware/live only)

| Area | Why | Required evidence |
|---|---|---|
| Real NAT matrix (full cone, symmetric, UDP blocked) | Needs external NAT topology and a real coturn deployment | Live or containerized network-namespace run with controller-issued credentials |
| Cross-server TURN relay | Node permissions are created for its own relay server; a client relayed through a different server cannot be admitted without signalling | Two TURN servers with a permission-signalling design, then live coturn |
| TURN over TCP/TLS when UDP is blocked | Fake server covers UDP allocation; TCP/TLS sockets are unit-tested but not end-to-end | Live coturn with UDP blocked at the client |
| Kernel QUIC backend | Implemented in `kernel-quic`; live test requires the kernel `quic` module + libquic, so it is env-gated and skipped on hosts without them | `OZMA_KERNEL_QUIC_TEST=1 cargo test -p ozma-transport --features kernel-quic --test quic_kernel -- --ignored --nocapture` | Live |
| Hardware WireGuard module absence | In-process managers use userspace boringtun | Boot an SBC/VM without the `wireguard` module and verify mesh routes/DNS |
| MTU/PMTUD black holes on real links | Loopback does not exercise path MTU discovery | Long-haul/lossy link with 1280/1200 payloads and PMTUD probes |
| Relay quotas, abuse limits, credential TTL enforcement | Controller/Connect policy | Connect/cloud-controller acceptance suite |
| Multi-seat and per-VM soft-node transports | Requires QEMU/KVM harness | `dev/` QEMU stack with per-seat candidate offers |
| Certificate rotation during a live relayed session | Needs wall-clock TTL expiry | Live soak test longer than the leaf/allocation lifetime |
| Browser WebTransport candidate migration | Browser API lacks candidate switching | Manual browser matrix; document the chosen relay origin |

## Acceptance checklist mapping

- Direct and TURN-relayed native QUIC sessions: automated end to end with the
  fake TURN server (session offer, relay listener, client allocation, session
  Hello/echo); a real coturn container remains a live gate.
- Offers carry host/srflx/relay candidates with expiry and the client reports a
  typed path failure: automated.
- Credentials are short-lived and absent from logs/events: controller issuance,
  registration response shape, TTL expiry, typed missing-secret errors, node
  parsing/injection and environment-precedence are automated in
  `tests/unit/controller/test_turn_credentials.py` and
  `ozma-node/src/registration.rs`; coturn's server-side TTL enforcement remains
  a live gate.
- Kernel QUIC parity: the adapter implements bind/connect/accept, bidi and uni
  streams, `QUIC_STREAM_INFO` ids, and RFC 9221 datagrams behind
  `kernel-quic`. UAPI/CMSG layout, PEM hygiene, typed missing-libquic errors and
  auto fallback are automated. The end-to-end echo (control stream + video
  datagram) is env-gated (`OZMA_KERNEL_QUIC_TEST=1`) and skips when the `quic`
  module or libquic is absent; a CI host with both must run it.
- UDP-blocked fallback to TCP/TLS TURN or TCP-interleaved: partially automated
  in `ozma-turn`; full session fallback remains live.
- Metrics expose candidate type, RTT/loss, relay usage and fallback reason:
  transport metrics exist; dashboard wiring is controller work.
- Mesh link over QUIC without WireGuard: automated in-process.
- QUIC through TURN and WG→QUIC failover without an indefinite route drop:
  automated in-process with fake TURN.
- `auto|wg|quic` selection and single-active transport: automated.
- MTU/PMTUD at 1280 and lower: automated at the datagram boundary; real path
  PMTUD remains live.
- Docs/SDK prose: this document plus the spec; SDK prose is a separate publish
  step.
