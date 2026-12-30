# C6: scoped offline peer operation

## Scoped admission

On Linux, set `OZMA_OFFLINE_ADMISSION_CONFIG` to a target-local JSON file:

```json
{
  "grant_file": "/var/lib/ozma/offline-grants.json",
  "listen": "10.200.96.2:17385",
  "quic_port": 17386,
  "interface": "ozma0",
  "peers": {"10.200.96.1": "paired-peer"}
}
```

Use a running mesh with static peers, discovery disabled, and separate ports
from the ordinary node API and QUIC listeners. The target checks the address,
interface and peer mapping against its running mesh before binding. The
userspace mesh validates each inner IPv4 source against its authenticated peer.

With the target stopped, provision a grant using
`ozma-offline-grant <grant-file> <grant-id> <scope-json>`. The scope contains
`peer`, `clients`, `sources`, `permissions` (`view` or `view` and `control`),
and `expires_at` (Unix seconds). Transfer the emitted `grant-id.secret` to its
intended peer. The target stores only the verifier. See the grant file's owning
node as the authority for provisioning and revocation.

For isolated sources and mandatory two-source groups, see the separate
[target-issued federation profile](matrix-lessons/target-grants.md). That profile
requires local approval even for view-only access.

For example, a scope file with an absolute expiry set by the operator:

```json
{
  "peer": "paired-peer",
  "clients": ["desk-client"],
  "sources": ["desktop-x11"],
  "permissions": ["view", "control"],
  "expires_at": 1800000000
}
```

Use the credential as a bearer on the dedicated mesh HTTP listener to create,
inspect, start, resume, or stop that grant's sessions. Name one concrete
capture source in each request. Control requires fresh target-local consent.
Active responses include a short-lived, single-use offer and its native QUIC
connection details. Verify the advertised SHA-256 fingerprint and pin the DER
certificate in the hybrid QUIC client. The target checks that Hello arrives on
the dedicated QUIC listener from the admitted peer and that the grant is live.
The session TTL and attachment offer cannot outlive the grant.

The existing local consent boundary also protects
`POST /api/v1/local/offline-grants/:id/revoke` and
`POST /api/v1/local/offline-sessions/:from/handoff/:to`. Revocation is durable;
it stops affected sessions and releases held input. The target periodically
expires active grants and stops their sessions. Grants survive target restart;
live sessions and previously issued attachment offers do not.

The fixture provisions two reciprocal static WireGuard peer records, places
one `ozma-node` mesh dataplane in each Linux network namespace, and starts no
application coordinator, Connect or relay. Dynamic discovery is disabled. The
namespaces have no default route and are joined only to each other. Native session
admission and pinned QUIC traverse the mesh IPs and TUN interfaces. The harness
checks routes, established peer status and increasing encrypted packet-pump
counters in both directions before and after a bidirectional 100% packet loss
partition on the underlay veth (`tc netem`).

The target runs the scoped API router, session backend and QUIC handler with
synthetic capture and a recording input sink. The other namespace runs multiple
client identities on the same mesh peer. Each control session needs fresh
approval at the target's loopback consent route. The fixture requests a local
handoff only after the replacement decodes a picture. It also starts the
production node with scoped admission enabled and verifies that its mesh
listener rejects the ordinary node bearer. See [C4 evidence](core-c4-handoff.md)
for the separate scene path and application-identity gaps.

## Earlier node-wide bearer fixture: authority and reconnection

- The retained static pairing is a node ID, WireGuard key and overlay IP with
  an explicit underlay address. It is operator-managed and has no expiry in
  this fixture. It provides reachability; it grants no application permissions.
  There are no cached dynamic discovery records or remote policy decisions in
  this run.
- A retained node API bearer authorizes the peer to request sessions. The
  existing bearer is node-wide and has no built-in expiry or per-peer scopes.
  Treat it as an administrative credential provisioned only to the owned test
  peer. Session offers are signed by the target, bound to the session and
  client, permission-scoped and time-limited. An unknown API bearer is rejected
  at admission; an expired session token is rejected on native attachment.
  The target verifier returns `token.expired`. The client can receive either
  that residual or a peer close because the QUIC close can overtake the error.
  View-only offers cannot supply control. New control sessions and the
  replacement require local approval even if the peer is already paired.
- The target serializes input and handoff against one sink. Handoff releases
  held input before the replacement can write. During the link cut no remote
  input reaches the target; the target keeps its last ownership until
  connection loss is detected, then releases held input. The test negotiates a
  four-second QUIC idle timeout from the client; the production default is 30
  seconds. It does not establish an instantaneous release guarantee or a
  partition bound independent of transport timeout.
- When the path returns, the target's native `/resume` route issues fresh
  single-use attachment tokens for the retained sessions. New QUIC connections
  pass Hello again; the superseded session remains a viewer. A fresh decoded picture
replaces the pre-cut presentation observation. The static pairing remains
  configured and new packet observations demonstrate reachability; there is
  no reconciliation of cached discovery, remote revocation, or coordinator
  graph state in this fixture.

## Earlier node-wide bearer results (2026-12-03)

**C6 overall: PARTIAL.** The owned native video fixture passed over actual
encrypted mesh traffic with the coordinator and Connect absent. Production
Setup handoff and continuity of a live application window are outside this
fixture. The retained API bearer is node-wide; a persistent scoped per-peer
admission grant with expiry and offline revocation policy was not exercised.

| Exit criterion | Result |
| --- | --- |
| New permitted session and authorized handoff offline | **PASS for the mesh fixture.** New HTTP admission, fresh target consent, pinned native QUIC Hello, decoded 640×480 video and input acknowledgement for both presentation clients. |
| Unknown, expired or insufficient authority | **PASS for the fixture; PARTIAL for client-visible expiry detail.** Unknown API bearer returned 401; pending consent blocked start; remote approval returned 403; view-only and obsolete clients could not send input. The exact expired offer failed transport admission and the target verifier returned `token.expired`; the peer can see a close before the error. |
| Exclusive input and release through partition and reconnect | **PASS for bidirectional packet loss and carrier down/up.** The sink was empty immediately after handoff, approximately **4.12 s** after the packet-loss cut, and **4.09 s** after the latest carrier cut. The peer could not reach the target HTTP endpoint during loss. On recovery the old grant only viewed, while the replacement could control again. |

The passing trial ran against `2e37d3d05` plus the C6 fixture on Linux
`6.8.0-147-generic`, iproute2 `6.1.0`, Rust `1.100.1`, boringtun `0.7.1`,
`tun-rs` `2.8.18`, and Quinn `0.11.9`. Tunnel-to-TUN packet totals advanced from
**1 → 1261 → 1870** on the peer and **1 → 584 → 831** on the target (baseline,
before partition, after restore). The two isolated test processes each passed.
The ordinary QUIC and scene suites reported **12 passed**, with the two
namespace-only cases ignored by design.

## Earlier recovery reruns

The follow-up on `96005dc77` passed both bidirectional packet loss and
carrier down/up. Transient underlay route errors did not stop the WireGuard
packet pump. Both isolated roles passed, and packet counts increased again
after restoration in both directions. The target released held input 4.11 s
after the carrier cut. Scoped peer admission is still open.

The 2026-12-05 carrier rerun on `80053cf55` passed both isolated roles.
Tunnel-to-TUN totals advanced **1 → 2839 → 4171** on the peer and
**1 → 1199 → 1732** on the target. Held input was released **4.09 s** after
the cut, with the fixture's four-second QUIC idle timeout.

## Reproduce scoped admission

### Scoped qualification (2026-12-06)

Both isolated roles passed with the coordinator and Connect absent. The peer
presented fresh offers after restore and obtained decoded video. The target
released the old owner's input on handoff, denied input from that client after
handoff and restore, and retained the replacement's ability to control.

| Underlay cut | Held-input release | Tunnel-to-TUN packets: peer | Tunnel-to-TUN packets: target |
| --- | ---: | --- | --- |
| Bidirectional packet loss | 4.13 s | 5 → 18008 → 19351 | 7 → 8126 → 8761 |
| Carrier down/up | 4.15 s | 5 → 17385 → 19021 | 7 → 7661 → 8401 |

The same runs checked wrong peer and client identities, wrong source, denied
control, cross-grant resume and remote approval. The target reopened the
grant store before admission and after revocation. Grant expiry and revocation
each released held input with a connection open; expired and revoked grants
could not resume, and an outstanding offer could not attach after revocation.
Loss recovery timing uses a four-second client idle timeout. Earlier scoped
runs hit intermittent HTTP and QUIC connection timeouts before the link cut;
the fixture reports bounded retries for QUIC connection timeouts, using the
same hybrid policy and certificate pin for every attempt.

### Commands

After syncing PR #141 with `main`, the carrier rerun on `8b85355bb` passed
both roles again. Tunnel-to-TUN totals advanced **1 → 2868 → 4495** on the
peer and **1 → 1168 → 1866** on the target. Held input was released after
**4.13 s**. The focused scene and QUIC suites reported **13 passed**, with
three opt-in fixtures ignored by the ordinary test invocation.

The packet-loss rerun on `0f503e390` passed both isolated roles.
Tunnel-to-TUN totals advanced **1 → 2698 → 3999** on the peer and
**1 → 1214 → 1800** on the target. Held input was released **4.15 s** after
the cut, with the fixture's four-second QUIC idle timeout.

From a checkout with the pinned SDK populated, a supported Rust toolchain and
workspace dependencies cached:

```sh
scripts/core-c6-offline.sh
C6_LINK_CUT=carrier scripts/core-c6-offline.sh
cargo +stable test --locked --offline -p ozma-node \
  --test scene_reconnect --test quic_session -- --nocapture
```

The script uses Linux unprivileged user/network/mount namespaces, a usable
`/dev/net/tun`, `ip`, `tc` with `netem`, `ping`, `curl`, `jq`, and Python
`cryptography`. All link changes are scoped to disposable namespaces.
