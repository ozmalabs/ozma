# Target-issued federation grants: isolated views and required pairs

This opt-in profile runs on the existing offline peer listener. It uses a locally
provisioned [grant store](../../ozma-auth/src/offline_grant.rs) and a trusted
mesh peer mapping. The Python Alice/Bob exercise does not issue these grants.
Matrix room membership and room events convey no authority.

## Provisioning boundary

The [grant tool](../../ozma-node/src/bin/ozma-offline-grant.rs) accepts an optional
`--federation-binding <file>` alongside the existing store, ID and scope arguments.
Provision while the target is stopped. Keep the one-time credential private.
The scope must name one peer, one client and one concrete source, with view as
the only permission and an absolute expiry. The additional JSON file has this shape:

```json
{"target":"lab-node","incarnation":"provider-instance-17","generation":1}
```

The target is the node ID. The incarnation must come from the owning capture
provider and change when a window or camera is replaced. The generation must
increase for the same target, peer, client and source. Revoke a live grant before
issuing another. Keep the original grant store across restarts: it retains retired
generations. This does not protect against restoring an older store backup.

## Admission and teardown

1. The [peer listener](../../ozma-node/src/offline_admission.rs) resolves the
   configured mesh identity and checks the supplied grant via the backend.
2. The [node](../../ozma-node/src/backend.rs) checks the target and currently
   isolated source, accepts one open session per grant, requires local consent,
   and caps the session TTL at the remaining grant lifetime.
3. The [registry](../../ozma-capture/src/provider.rs) requires unique discovery
   and a provider that atomically opens the exact incarnation. The provider must
   stop delivering on replacement. There is no desktop or fake-source fallback.
4. The [QUIC media loop](../../ozma-node/src/transport.rs) observes cancellation
   on grant revocation and enforces the earlier wall-clock or monotonic deadline.
   A replacement requires a new grant and fresh local consent.

## Two required sources on one node

Use `--required-partner <file>` with `--federation-binding` to provision two
mandatory grants in one store write. The second file contains `id`, `scope`
and `binding`, using the same types as the first grant. Choose distinct IDs
and sources with the same target, peer and client. Keep both output lines
private. Revoking either member retires both. A singleton cannot be added to
an existing pair or used to replace a missing member.

On the authenticated mesh listener, send the first credential as the usual
`Authorization: Bearer …` and the second `id.secret` as `X-Ozma-Required-Grant`
on every peer session operation. Treat both headers as secrets in access logs.
Submit two distinct capture tracks in credential order. The node needs a
two-track budget. One local approval covers the pair. The earliest of the
requested lifetime and the two grant expirations applies to the session.

The [pair source](../../ozma-node/src/required_pair.rs) opens both isolated
providers before producing one side-by-side H.264 presentation. Each output
frame requires fresh frames from both providers. Shorter tiles are padded with
black. Packed RGB24, BGRA, YUYV, NV12 and MJPEG input is supported, with combined
geometry bounded to 4096 × 2160. A missing frame for two seconds, unexpected
layout or source failure ends the pair. There is no single-tile fallback.
This joins local sources only; it does not coordinate a distributed commit
between separate target nodes or synchronize independent camera clocks.

## Linux live selections

For process-local selections, use the Rust embedding API **before** serving
peers. Offline CLI issuance cannot predict the incarnation of a future pin.
Select the specific composited window with `IsolatedWindowProvider::select`
and pin the dedicated camera with `v4l2::IsolatedCameraProvider::pin`.
Register both in a dedicated `CaptureRegistry` via `with_isolated_registry`.
Install the store with `with_offline_grants`, then call
`SessionBackend::provision_required_pair` with the two grant IDs, scopes and
generation numbers. This reads each current incarnation directly. Reprovision
after restart; withdraw any prior live grant before issuing a successor.
The Linux daemon supports [explicit local selection at startup](pair-setup.md).

The [window provider](../../ozma-capture/src/isolated_window.rs) requires a
composited local X11 TrueColor window, `/usr/bin/python3` and `python3-xlib`.
The [camera provider](../../ozma-capture/src/v4l2/isolated.rs) opens an explicitly
selected `/dev/videoN` at pin time. Its source ID is `isolated:/dev/videoN`.
One stream consumes the pin. Changes of producer behind a persistent virtual
device cannot be inferred from the kernel endpoint identity.

## Evidence and limits

Run the [DAG](README.md) for the store, capture registry and [peer tests](../../ozma-node/tests/federated_peer.rs).
The peer fixture uses loopback in place of a deployed authenticated mesh.
The QUIC fixture uses synthetic sources. Providers must implement atomic
source pinning and termination to participate. The browser workspace demo
remains separate from the native paired stream.

The private X11 test is separate from the default DAG. With `xvfb-run`,
`xauth` and `python3-xlib` installed, run
`cargo test --locked -p ozma-capture --lib isolated_window -- --include-ignored`.
It creates its own display and tests occlusion, repaint, unmapping, destruction
and ID reuse. The V4L2 unit tests use fixtures, without opening a camera.

The browser Setup viewer is a separate receiver. From `controller/ui`, run
`npm run typecheck` and `python3 scripts/test-setup-viewer.py` with Playwright
Chromium installed (`CHROMIUM_PATH` selects a specific executable). The browser
test checks pixels with a simulated WASM client, including delayed callbacks.
It does not test a browser connected to the native QUIC peer listener.
