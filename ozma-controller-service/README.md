# Controller service transport experiment

This isolated Cargo workspace contains a transport-independent dispatcher
for the fixed read-only RPC operations and tests the existing typed service
RPC v1 framing inside encrypted frames over a WebRTC DataChannel. Its transport test creates two in-process
`RTCPeerConnection`s, filters ICE candidates to loopback or private/link-local
IP addresses, uses no ICE servers, and exchanges one bounded request and
response. ICE uses ephemeral UDP sockets and cannot advertise a public
candidate; this test does not expose a fixed service listener.

The dispatcher depends on a backend trait and maps backend failures to finite,
sanitized wire error codes. Its fake-backend tests exercise summary, node list,
node status, authorization/not-found errors, and response bounds. It remains
test substrate: it does not implement Connect grant admission, user
authentication, controller authorization, signaling, TURN, remote access, or
a deployable service endpoint. The transport test requires no root, TUN, or
WireGuard setup.

The client source defines a v2 application-layer channel crypto primitive:
adapter/client transcript authentication, ephemeral X25519, key confirmation,
and sequenced AEAD frames. Private Connect now pins the adapter signing key in
v2 offers and verifies both signatures during atomic consume. The loopback
test exchanges all four bounded handshake messages over its local DataChannel,
gates its mocked consume marker on client Finished, verifies adapter Finished,
then exchanges encrypted RPC frames. This remains test substrate: there is no
runtime Connect signaling/consume client, selected controller-user
authentication, production adapter endpoint, or lease-driven channel teardown.

The `service_rpc` module is included directly from
`../ozma-client/src/service_rpc.rs` so this experiment exercises the exact
public client framing source while retaining a separate dependency lockfile.

Run with:

```sh
cargo test --manifest-path ozma-controller-service/Cargo.toml
cargo fmt --manifest-path ozma-controller-service/Cargo.toml -- --check
```
