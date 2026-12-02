# Controller service transport experiment

This isolated Cargo workspace contains a transport-independent dispatcher
for the fixed read-only RPC operations and tests the existing typed service
RPC v1 framing over a WebRTC DataChannel. Its transport test creates two in-process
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

The client source also defines an isolated v2 application-layer channel crypto
primitive: adapter/client transcript authentication, ephemeral X25519, key
confirmation, and sequenced AEAD frames. It is shared into this crate for
tests only. Connect does not yet publish the required adapter signing key, and
no runtime consumes grants or uses this primitive over a DataChannel.

The `service_rpc` module is included directly from
`../ozma-client/src/service_rpc.rs` so this experiment exercises the exact
public client framing source while retaining a separate dependency lockfile.

Run with:

```sh
cargo test --manifest-path ozma-controller-service/Cargo.toml
cargo fmt --manifest-path ozma-controller-service/Cargo.toml -- --check
```
