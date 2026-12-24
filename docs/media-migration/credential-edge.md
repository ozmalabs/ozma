# MEDIA-JF-STREAM-CRED: controller edge verification

Run from the workspace root:

```sh
CARGO_BUILD_JOBS=2 cargo test --locked --offline -p ozma-controller --test media_credential_edge
```

`ozma-media-parity/tests/production_edge_parity.rs` checks the extractor and
context validator directly. `ozma-controller/tests/media_credential_edge.rs`
sends GETs through the Axum `ControllerEdge::router()` split path, route
ownership check, capability edge and Host. It checks the negotiated ABI is
1.6 and inspects the request received by an in-process recording worker.
Each synthetic route uses the matching `auth: none` and `credential` fields
from `capabilities/media/manifest.json`.

The test reconstructs the 12 sanitized vectors in
[`rust-wire-parity.json`](m0/fixtures/rust-wire-parity.json) for
`/Videos/{item_id}/stream` and `/emby/Videos/{item_id}/stream`. It reverses
header insertion order and adds discarded duplicate values. The worker must
receive exactly the ordered M0 credentials, with the first also exposed as
`context.credential`. Only `Range` and `PlaySessionId` should remain in the
forwarded headers and query. Each request must reach the worker once.

| Fixture inputs on each alias | Synthetic response |
| --- | --- |
| Invalid ticket and valid `X-Emby-Token` or `Authorization: MediaBrowser …` alone as the header | 206 |
| Invalid ticket without either header | 401, empty body |
| Valid ticket and two invalid headers | 206 |
| Invalid ticket, invalid `X-Emby-Token`, valid `Authorization` | 401, empty body |

**Deployment gap:** `legacy::core_descriptor()` advertises ABI 1.5. With
that descriptor the Host rejects the probe at admission. The test raises the
minor to 6 only on its private Host. It makes no controller configuration change.

The worker recognizes fixture markers only. It has no leases, provider
connections, media state or core services. Controller auth uses temporary
storage; requests run in memory. No playback session or ticket is created,
consumed or revoked. A 206 carries synthetic bytes and does not verify range
serving. The test selects the A4 error profile; the default legacy split path
checks controller authentication before dispatch. Deployment routing, real
ticket and viewer validation, provider behavior, and production worker parity
remain unverified.
