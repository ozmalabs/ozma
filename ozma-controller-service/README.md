# Controller service transport experiment

This isolated Cargo workspace tests the existing typed service RPC v1
framing over a WebRTC DataChannel. Its test creates two in-process
`RTCPeerConnection`s, filters ICE candidates to loopback or private/link-local
IP addresses, uses no ICE servers, and exchanges one bounded request and
response. ICE uses ephemeral UDP sockets and cannot advertise a public
candidate; this test does not expose a fixed service listener.

This only proves local transport framing between two peers in the same test
process. It does not implement Connect grant admission, user authentication,
controller authorization, signaling, TURN, remote access, or a deployable
service endpoint. The test requires no root, TUN, or WireGuard setup.

The `service_rpc` module is included directly from
`../ozma-client/src/service_rpc.rs` so this experiment exercises the exact
public client framing source while retaining a separate dependency lockfile.

Run with:

```sh
cargo test --manifest-path ozma-controller-service/Cargo.toml
cargo fmt --manifest-path ozma-controller-service/Cargo.toml -- --check
```
