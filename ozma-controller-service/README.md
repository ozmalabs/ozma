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
test substrate: it does not implement user authentication, controller
authorization, a DataChannel listener, TURN, remote access, or a deployable
sidecar. A new `connect_adapter` module provides an mTLS-only HTTP client for
the private Connect pending-session, bounded signaling, consume, and lease-
renew routes. It carries rendezvous metadata only; service bytes remain
end-to-end encrypted between the client and adapter. The new
`adapter_handshake` module binds an open DataChannel to the grant, checks the
pinned signing key and client Finished MAC, waits for encrypted ClientReady,
consumes the grant, then sends Admitted. Its lease supervisor closes both
WebRTC objects on renewal failure. It is not yet wired to Connect signaling or
a controller backend. The transport test requires no root, TUN, or WireGuard
setup.

The client source defines a v2 application-layer channel crypto primitive:
adapter/client transcript authentication, ephemeral X25519, key confirmation,
and sequenced AEAD frames. Private Connect now pins the adapter signing key in
v2 offers and verifies both signatures during atomic consume. The loopback
test exchanges all four bounded handshake messages over its local DataChannel,
gates its mocked consume marker on client Finished, verifies adapter Finished,
then exchanges encrypted RPC frames. The local loopback still uses a mocked
consume marker. The runtime admission component now calls the real Connect
consume API and includes lease renewal, but there is no Connect signaling
answerer, selected controller-user authentication, or authenticated RPC
backend.

The `service_rpc` module is included directly from
`../ozma-client/src/service_rpc.rs` so this experiment exercises the exact
public client framing source while retaining a separate dependency lockfile.

Run with:

```sh
cargo test --manifest-path ozma-controller-service/Cargo.toml
cargo fmt --manifest-path ozma-controller-service/Cargo.toml -- --check
```
