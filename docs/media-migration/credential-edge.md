# MEDIA-JF-STREAM-CRED: controller edge verification

Run from the workspace root. The default Rust test needs no Python environment:

```sh
CARGO_BUILD_JOBS=2 cargo test --locked --offline -p ozma-controller --test media_credential_edge
```

Media Intent must also run the ignored integration test with its Python dependencies
installed and `python3` on `PATH` (or set `PYTHON` to the absolute path of the interpreter):

```sh
CARGO_BUILD_JOBS=2 cargo test --locked --offline -p ozma-controller --test media_credential_edge -- --ignored --exact live_jellyfin_stream_credentials_through_controller_edge
```

Use `-- --include-ignored` in place of the final test arguments to run both tests.

## Recording worker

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

## Live compatibility worker

`ozma-controller/tests/fixtures/media_credential_edge.py` builds a local controller
app with `JellyfinCompatibilityRuntime`, two users, a playback session, SQLite
catalog, verified offer and grant, and a 16-byte file. A local adapter resolves
the file without a provider connection. The helper issues random credentials
at runtime, revokes selected logins and tickets through the runtime, and ages
selected SQLite rows to exercise expiry without waiting. Rust and Python use
separate temporary directories. Credentials travel over private child pipes and
in-memory requests. The helper disables logging and the parent discards child
diagnostics and avoids printing request or response data on assertion failures.

For each alias, the helper sends 19 direct requests through `build_app` using
`TestClient`. Rust sends the same inputs through the shared ControllerEdge probe.
The helper checks the worker's path, alias, stripped transport, ordered credential
values and first credential. It rebuilds the second request solely from that
envelope and runs the same Python middleware and stream handler. Rust compares
the returned HTTP status, bytes, Content-Range, Accept-Ranges, Content-Length
and ETag with the direct response, and pins the expected statuses and byte ranges.

| Live input | Expected result on each alias |
| --- | --- |
| Valid ticket alone or with another viewer's header | 206, `bytes 5-10/16`, body `56789a` |
| Invalid, expired or revoked ticket with a valid fallback header | 206 |
| Invalid ticket with both headers | First header (`X-Emby-Token`) decides: 206 if valid, 401 if invalid |
| Invalid, expired, revoked, wrong-item or parent-revoked ticket alone | 401 |
| Expired or revoked login alone | 401 |
| Another viewer's valid ticket or first header, even with a valid lower-priority credential | 403, catalog belongs to the first viewer |
| Valid ticket without Range | 200, all 16 bytes |
| Valid MediaBrowser login with `bytes=32-` | 416, `bytes */16` |

**Deployment gap:** `legacy::core_descriptor()` advertises ABI 1.5, which cannot
admit this 1.6 probe. Both tests select A4 and use the explicit
`legacy::media_abi16_descriptor()` on a private
Host. The default legacy split path checks controller authentication before
dispatch. The live test buffers a small response in a test worker. It does not
exercise production worker routing, provider connectivity, mid-stream revocation
or streaming backpressure. Neither test changes the production descriptor.

## HLS release decision still open

The direct-stream results above do not establish HLS compatibility. The
[signed worker comparison](progress-dispatch.md#jellyfin-images-and-hls-525374d2c)
records two outstanding differences on the HLS asset routes:

* Repeated query credentials can change the authorization outcome. The Host
  and Python select different occurrences. Once the Host has stripped the
  original query entries the worker cannot reconcile this difference.
* A login header alone yields 401 in both implementations, with different
  response details. The HLS manifest does not declare a login header. A login
  alone must never authorize a scoped HLS asset.

Keep this decision with the core edge, SDK and media owners. Before releasing
HLS, record a single duplicate-parameter policy and expected denial response,
verify both aliases against the agreed contract, and retain the original
comparison results. No candidate policy has been accepted. Keep HLS on the
Python owner until the decision and verification are complete.
