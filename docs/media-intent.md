# Media intent: local playback design

[Browser and native scope](#scope) · [Desktop controls](../ozma-media-desktop/README.md) · [Provider qualification](media-fulfilment-plan.md). A title in the catalogue does not establish playback rights or decoder support. Check the viewer, edition and selected output. When changing clients, stop explicitly and verify the saved position before resuming. Treat progress, completion and track selection as separate observations.

## Scope

The default deployment uses one authenticated Python controller process. It
serves a browser player and a native player. Both use the catalog's existing
viewer, work, edition, offer and grant identities. Jellyfin remains an optional
provider and an independent compatibility client. No new protocol is required
of existing Jellyfin clients.

See [playback ownership across clients and workers](media-owner-deployment.md)
for the optional same-host registry, explicit handoff and deployment limits.

## Build and test

Use stable Rust with `wasm32-unknown-unknown`, Python 3 with `jsonschema`
and the controller test dependencies, Node 22, FFmpeg/ffprobe and mpv on
Linux. The [native terminal client](../ozma-media-native/README.md) uses
mpv's Unix socket interface. The [desktop presentation](../ozma-media-desktop/README.md)
uses Tk and the same Rust client. Its graphical tests need Xvfb and xauth.
Run these
commands from the Ozma repository with the Python environment activated:

```sh
rustup target add wasm32-unknown-unknown
npm ci --prefix controller/ui
make media-client
npm test --prefix controller/ui
make media-test
make media-desktop-test
make media-parity-test
```

`make media-client` installs the built assets into `controller/static/ui`
and builds the native executable. The web entry point is `/ui/media`.
For the isolated browser test, install Playwright with Chromium and run
`python scripts/qualify_media_intent.py`. It uses temporary media and a
loopback controller. See [local service setup](../deploy/media/README.md)
for running against a library.

For migration review, run `make media-contract-review` from a stable checkout.
It creates a fresh directory under `TMPDIR` (default `/tmp`), prints its path
and retains both generated variants for inspection. `inventory-review.json`
compares the operations, scopes, credentials, library and resources against
the pinned inputs. See `report.json` for separate cutover findings. A clean
comparison does not authorize a deployment. Avoid committing during the run:
the reviewer rejects maps generated from different Git revisions.

The [Rust core](../ozma-media-intent/README.md) compiles the play, pause,
seek and stop bindings from the application and interface declarations.
The build uses Python's standard library. Catalog navigation, offer selection,
track selection and resume remain host code. Schema validation and the shared
native/WASM trace cover the portable subset; they do not certify a general
InterfaceIntent resolver or a native graphical renderer.

The Rust playback gate and the [SDK qualification crate](../ozma-media-intent/qualification/README.md)
share a pinned I2 verifier. The runtime checks a proposed playback binding
against the authored interface rules. It requires a current session, one
writer, feedback, a directly reachable Stop action and a separate status
presentation signal. Readiness allows a first play request; only player
observations can confirm playback. The gate cannot establish physical output
from these signals. A safety stop must remain available after a refusal.
The gate excludes the catalog and track-selection rules from playback
admission. The host still handles catalog actions and track selection.
The [Rust parity
harness](../ozma-media-parity/README.md) compares reference traces and the
actual capability credential handling with the sanitized media fixtures.

Keep three identities separate:

* The **offer** identifies a particular source. Its grant authorizes delivery.
* The **HLS session** identifies a package of bytes. Direct playback needs no
  package. Reusing a package does not transfer control of a player.
* The **playback session** identifies a temporary writer reporting what one
  player actually did. Its lease conveys no right to read media bytes.

## Controller contract

Clients use the authenticated `/api/v1/media` namespace. The controller derives
the viewer from the request, never from an owner ID. Use TLS off loopback.

1. Browse or search, select an offer, read its tracks and saved progress.
   Use the existing content ticket or HLS flow for delivery. Keep the bearer
   credential and lease secret out of player URLs, logs and persistent state.
2. `POST playback/open` with `offer_id`, `owner_id`, `encoder_id` and
   `destination_id`. A writer is exclusive for the viewer and named player.
   A conflict must not steal the existing lease. Retain `session_id`,
   `generation` and `lease_token` in memory. A client-supplied name is a
   coordination key, not proof of physical device identity.
3. `POST playback/event` with those three returned fields, strictly increasing
   `sequence` starting at 1, `event` and nonnegative integer `position_ms`.
   Serialize requests within each session. Send `heartbeat` every 20 seconds
   against a 60-second lease. Heartbeat conveys liveness only. `playing`,
   `paused`, `seeked`, `ended` and `failed` come from the player. Send `closed`
   or `lost` on release. `ended` and `failed` also release the writer; replay
   requires a new binding. A seek updates position without changing the last
   observed transport state. Closing a lease and deleting an HLS package are
   separate operations.
4. `GET playback?session_id=…` reads the last authorized observation. Treat
   a missing or expired session as unknown. A successful open or accepted
   play request cannot establish that media has started.

For direct playback the browser renews its path-scoped cookie at 75% of
the ticket lifetime, measured from the start of the issuance request. Each
renewal must still match the current offer and writer generation. A refusal
stops playback and releases the lease. This renewal policy applies to the
browser; physical Kodi clients still need a long-playback test.

The [standalone service](../deploy/media/README.md) can use a dedicated
signing key for these tickets via `OZMA_MEDIA_TICKET_KEY_FILE`. Without
that setting, the controller continues to sign both types of credential.
The media audience and the viewer, offer, grant and source revision checks
apply in either configuration. Changing the key does not change the cookie's
scope: a different port on the same host can receive the same cookie.

For HLS, both clients request [asynchronous preparation](media-migration/playback-inventory.md#asynchronous-hls-preparation).
They accept an immediate session or poll the exact same-origin status URL
for the returned job. Polling has a deadline. A timeout leaves the server
free to finish the job; the clients do not resubmit automatically.

Read `GET continue-watching` for up to 20 unfinished editions, newest first.
The catalog must still be fresh and the current viewer must have a valid
grant. Recheck the chosen offer before playback, even for a listed edition.

Persist viewer progress through the existing `progress` endpoint with the
**offer ID or HLS session ID**. A playback lease is transient. After restart,
retrieve progress, select and authorize the source again, obtain a new lease,
and require explicit playback intent. Never replay a previously pending action.

## Local state and failure handling

The portable player reducer uses an independent local binding generation and
ordered action/feedback sequence. The controller generation and sequence are
opaque to that reducer. Capture the local generation with callbacks. Ignore
late observations from the previous binding even if the selected work is
unchanged. Invalidate before switching output, replacing a player or losing
feedback. A replacement receives a fresh binding; do not infer that it is
playing from the former player's state.

The default registry coordinates clients in one process. The optional SQLite
registry coordinates processes on one Linux host. Delivery and progress APIs
remain independently authorized. Distributed fencing across hosts,
authenticated remote receiver identity, durable command dispatch and
multi-controller failover need separate qualification. An HLS package ID can
identify a rendition for this local flow; it cannot witness physical encoder
removal. Live I5 evidence requires the decoder, encoder and destination adapters
to report identity and loss independently.

## Release boundaries

Exercise direct and transcoded sources, track replacement, seek, pause,
resume, access revocation, stale callbacks and controller restart. Check player
time advancement and the controller observation separately. A simulated owner
test does not establish real audio or video output.

The new playback operations change the route inventory. Reconcile them with
the media contract owner before regenerating A3 and the M0 fixture provenance.
Keep Python as the only writer until the [migration gates](controller-capability-migration-plan.md)
and [media sign-off](../capabilities/media/SIGNOFF.md) are satisfied. Compare
read-only results in shadow mode; exercise playback and provider mutations
once under a single owner. Drain sessions and fence the outgoing owner before
rollback. No automatic Rust cutover is part of the local client build.

## Local acceptance evidence (2026-12-24)

Base: `74ecd54ca` with the media intent changes in this tree. All media was
synthetic. These are local checks, not an installed household deployment.

| Check | Observed result |
|---|---|
| `make media-test` | 83 Rust and 805 Python tests passed with the project virtual environment. |
| `npm test --prefix controller/ui` | 70 tests passed, including runtime admission, direct ticket renewal, asynchronous preparation, lease loss and managed receiver controls. |
| Desktop suite under Xvfb | 45 tests passed. Tk drove the release Rust client and headless mpv against the packaged service for direct playback and HLS with alternate audio and burned-in subtitles. Track pickers use the selected offer's track list. Reconnecting starts an idle owner. |
| `scripts/qualify_media_intent.py` | Chromium used the production API and the real WASM exports. Removing the status surface refused Play while Stop remained usable. Direct playback, visible pause/seek/play, asynchronous HLS with alternate audio and burned-in subtitles, restart and Continue Watching succeeded. A three-second test ticket renewed during playback. An injected renewal denial stopped playback and closed the lease. |
| `ozma-media-native/tests/real_controller.rs` | Headless mpv played direct and HLS content through the real controller. A second CLI process recovered saved progress. |
| Dedicated ticket signatures | Chromium's initial and renewed cookies verified only with the media key. The simulated Kodi receiver used its cookie to read bytes 32–95 from the exact synthetic offer (HTTP 206). Neither test used a physical receiver. |
| `tests/unit/test_ozma_media_service.py` | The isolated service authenticated a named user, served ranges and packaged HLS. A separate browser check loaded the scanned catalog and WASM through the service. |
| `make media-parity-test` | 280 passed: 6 controller, 23 probe, 1 consumer, 54 capability, 173 parity and 23 intent qualification tests with external SDK inputs enabled. Child processes count toward their parent test only. M0 source fixtures reproduced. The [isolated descriptor check](media-migration/descriptor.md) rejected both generated core tables. |
| `make media-admission-test OZMA_MEDIA_REVIEW_DIR="$OUT"` | Four tests passed, including the synthetic case in the parity suite. Both media manifests were admitted on the served ABI 1.6 descriptor with candidate policy. [Policy gaps](media-migration/provisional-handoff.md) still prevent deployment. |
| `make media-cross-owner-test` | 69 tests and two crash rehearsals passed. Python recovered the committed progress, original Jellyfin viewer, HLS session and shared playback lease. Replacing the session fenced the prior generation. The Rust test writer changed only the synthetic progress record. |
| `make media-confined-owner-test` | The standalone writer refused inherited writable descriptors and could write only within the index directory. Python recovered 500 ms before commit and 1750 ms after commit with the original media cookie. The signed Unix worker separately confined SQLite writes to the prepared index and registry databases and their WAL/SHM files. Python recovered 899 ms before commit and 1000 ms after commit with the original playback lease and Jellyfin login. |
| `make media-storage-isolation-test` | The Linux Landlock test passed on ABI 4. It denies writes outside a worker's root. The old process must exit before its own writable state can be transferred. |

To repeat the external checks, point `OZMA_SDK_COHERENCE` and `OZMA_B5_SDK`
at the revision 9 SDK checkout and `OZMA_CAPABILITY_VECTORS` at its
`conformance/golden` directory before running `make media-parity-test`.
The media workflow uses SDK revision `fb2e7736a0c18bae45ece475f659e311d4c66aa0`
for the reference vectors. Its Git object database must also contain the I2
source revision. For a shallow checkout, fetch it without changing HEAD:

```sh
git -C "$OZMA_SDK_COHERENCE" fetch --no-tags --depth=1 origin ac4f7cd7e59e2b2618de3bbd8f42f87f1bab5144
```

Without those inputs some external comparisons can return early.

The [additional operations](media-migration/playback-inventory.md) are outside
the historic 128-route report. Use `python scripts/check_media_cutover.py`
to inspect the remaining blockers. Expect a nonzero result until the generated
contract, reviewed evidence and manual gates are reconciled.
