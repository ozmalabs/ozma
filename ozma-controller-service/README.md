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
node status, authorization/not-found errors, and response bounds. The adapter
runtime now provides an mTLS client for pending-session discovery, bounded
signaling, consume, and renewal, plus a direct-ICE answerer for the grant's
offer and one ordered DataChannel. It drops private/mDNS candidates before
applying or publishing SDP, verifies the grant-pinned app key and client
Finished MAC, waits for encrypted ClientReady, consumes the grant, then sends
Admitted. A bounded process loop polls grants and supervises up to sixteen
channels; lease renewal failure closes both WebRTC objects. TURN is not
configured. This is a runtime core, not a deployable sidecar: no production
binary/configuration/secret loader or controller-user login and authenticated
RPC handler is wired in. The transport test requires no root, TUN, or
WireGuard setup.

The client source defines a v2 application-layer channel crypto primitive:
adapter/client transcript authentication, ephemeral X25519, key confirmation,
and sequenced AEAD frames. Private Connect now pins the adapter signing key in
v2 offers and verifies both signatures during atomic consume. The loopback
test exchanges all four bounded handshake messages over its local DataChannel,
gates its mocked consume marker on client Finished, verifies adapter Finished,
then exchanges encrypted RPC frames. The local loopback still uses a mocked
consume marker. Runtime signaling, grant consume, and lease renewal are now
available, but selected controller-user authentication and the authenticated
RPC backend are not implemented.

The `service_rpc` module is included directly from
`../ozma-client/src/service_rpc.rs` so this experiment exercises the exact
public client framing source while retaining a separate dependency lockfile.

Run with:

```sh
cargo test --manifest-path ozma-controller-service/Cargo.toml
cargo fmt --manifest-path ozma-controller-service/Cargo.toml -- --check
```
