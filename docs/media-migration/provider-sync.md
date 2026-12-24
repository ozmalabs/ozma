# Jellyfin progress: read-only provider sync

The Python controller at `82987150b` has no outbound progress writeback
operation. `controller/api.py` saves authenticated progress through
`MediaIndex.save_playback_progress` in the native index. The progress GET
returns native and provider positions separately. `controller/jellyfin_compat.py`
explicitly excludes provider writeback; its Playing handlers update local
sessions and return `X-Ozma-Progress-Mode: provider-read-only`. Exporting
migration progress and forwarding client traffic through a proxy are separate
operations.

## Offline qualification

From `ozma-media-parity` with the controller Python environment on `PATH`:

```sh
CARGO_BUILD_JOBS=2 cargo test --locked --offline --test provider_sync
CARGO_BUILD_JOBS=2 cargo test --locked --offline --test provider_sync source_discovery_matches_python
CARGO_BUILD_JOBS=2 cargo test --locked --offline --test provider_sync discovery_pages_resume_after_restart
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib discovery_publication_is_fenced_across_worker_replacement
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib discovered_offers_authorize_tcp_playback
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib native_content_from_discovered_offers_over_tcp
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib python_content_cookie_across_worker_replacement
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib native_ticket_http_issuance
# Optional: system Python Playwright and cached Chromium required
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib native_ticket_chromium_storage -- --ignored
# Both Host policy cases and both browser runs (HTTPS also uses /usr/bin/openssl)
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib ticket_test::issuance -- --include-ignored
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib discovery::content::tests::streaming
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib provider_ticks_across_unix_replacement
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib unattended_provider_polls_across_unix_replacement
CARGO_BUILD_JOBS=2 cargo clippy --locked --offline --lib --tests -- -D warnings
```

`tests/provider_sync.rs` starts a disposable Axum peer on `127.0.0.1` with
an ephemeral port for each client. `scripts/provider_sync_fixture.py` runs
the real `JellyfinCatalogAdapter.sync` and `sync_incremental` against it with
a temporary `MediaIndex`. The Rust test client runs the same sequence against
a fresh peer and writes a second Python-created `MediaIndex`. After each of
the 17 calls Rust closes its connection. Python reopens the database and
compares both viewers with the reference run: sync result, cursor, timestamps,
scope and sync revisions, error state, catalog metadata, retained user data,
freshness, source revision, projected provider progress and native progress.
Rust independently reopens the rows and checks its shadow progress projection
against Python. The next request derives its overlap or full-scan decision
from the persisted sync state.

## Disposable SQLite boundary

The parent creates a private directory and starts the Python readback helper
there. The helper accepts no path, creates `sync.sqlite`, seeds Alice's native
position and adds a random run marker. Triggers reject native progress inserts,
updates and deletes. Rust opens the existing file without creation or symlink
following, checks the pinned device and inode, private directory, ownership,
file links and SQLite sidecars, and verifies the marker on open and inside
each write transaction. The parent removes the directory on drop.

The single writer stages each full or incremental page in `media_scan_items`
under a scoped `media_scan_generations` row. No transaction spans a network
wait. A complete count is required before an immediate transaction publishes
the observations, marks missing rows stale for full scans, updates the cursor
and revisions, and removes the generation with its staged rows. On provider
failure a separate outcome transaction discards staging, marks fresh rows
unknown and records the failure while preserving the prior watermark.

`staged_rows_and_failed_commit_never_replace_the_live_snapshot` rejects an
incomplete generation, then forces a deferred foreign-key failure at commit.
An independent connection sees the previous rows, freshness and cursor both
before publication and after rollback. The test explicitly discards the
unpublished generation and compares Python readback with the original state.
It also checks that a mismatched run marker prevents reopening.

## Four-store Unix worker (Linux, `235df3024`)

The dispatch fixture opts in by binding `private/provider.sock` before
activation. Only the private launcher supplies the ephemeral loopback port
and explicit full or incremental ticks. The test uses the same fixed clock,
bounded reader, ordered peer, staging and publication code as the standalone
suite. Each tick verifies `GET /Users/Me` for synthetic Alice before requesting
items. The launcher binds that account to `viewer:fixture-user-1`. The worker
peer and standalone Python comparison both supply `Tmdb`. The shared SQLite
reader accepts the single numeric identifier under any ASCII casing of that
namespace. It rejects conflicting keys and preserves the original key for browse.

The parent marks the disposable Python-seeded `index/native.sqlite` with the
scope and peer port and keeps WAL open. The worker checks the pinned index
and sidecars, all four storage grants and their epochs before opening the
index, checks the marker before network access, and repeats the checks after
identity verification and inside each write transaction before work and
commit. The test changes each store's epoch before a tick and changes the
index epoch again between staging and publication. The latter leaves the live
position, cursor and revision intact.

Drain uses the worker's existing cancellation and join mechanism. The test
waits for the peer to receive a second page request, unloads the worker while
the reply is withheld, and checks the stop notification, unchanged sync state
and one unpublished row. The replacement serves the prior 321 ms position
before receiving a tick. Its first explicit tick discards abandoned staging
for this fixture and uses the persisted watermark with five minutes of overlap.
The authenticated progress GET then returns 876 ms alongside the original
899 ms native position. A different principal gets 403. Identity mismatch
and a separate real timeout hide provider progress; only an explicit tick
starts recovery. The script rejects extra requests and outbound mutations.
This injected mode has no background polling interval or public sync route.

### Unattended scans (`8e88dc365`)

The launcher can also create `private/provider-periodic` before activation.
It supplies the marked loopback port once per generation. The worker then
sends status bytes on the socket without waiting for commands. One task runs
immediately and awaits each scan before sleeping, with a maximum of eight
attempts per generation. Storage fencing failure stops the task. Drain cancels
and joins the task during both network waits and the interval between scans.

`controller/media_catalog_runtime.py::run_catalog_sync` waits 60 seconds
after success or failure. The fixture uses a 150 ms Tokio timer in the worker
process and a real 500 ms HTTP deadline. The observation clock remains fixed.
The peer records monotonic arrival times to check the delay after each cycle,
including the full timeout before recovery. There are no catch-up polls,
automatic page retries or provider mutations. The test omits source discovery
and does not simulate a day passing to trigger time-based full reconciliation.

The outer viewer preflight and the adapter each issue `GET /Users/Me`.
A mismatch at the outer check skips the adapter and leaves the snapshot
unchanged. An item-page timeout preserves the watermark and old ticks, marks
the scope unavailable and leads to a full scan after the delay. The test
drains during another delayed page. The replacement recovers the committed
cursor, and authenticated readback verifies mixed-case `Tmdb` progress and
the independent native position.

**Revocation policy:** Python's adapter records `revoked` on HTTP 401/403,
but the Python runtime catches errors and continues its periodic loop. The
default unattended fixture follows this behavior within the eight-poll cap.
Its 16-request test exercises outer credential rejection, an adapter 403,
then a successful full scan when the peer accepts credentials again.

The private `provider-stop-revoked` marker opts the three-generation test
into a stricter stop on credential rejection. An outer
rejection ends that task before adapter state changes. An adapter rejection
persists revocation; the test exercises an item 403 and verifies that a third
generation refuses to poll the revoked scope. The listener remains active
across retirement and for two intervals after final shutdown. Its exact
23-request script rejects any additional traffic.

## Isolated Jellyfin source discovery (`ed828ac62`)

`store::discovery::source_discovery_matches_python` runs separately from the
worker scheduler. It requires FFmpeg on `PATH`. The Python helper creates a
one-second 160×90 MPEG-4 movie with AAC audio from `lavfi` color and sine
inputs. Only the private `media` directory under the disposable workspace is
allowed. The Rust probe accepts exactly `media/movie.mp4`, opens it with
`O_NOFOLLOW`, and bounds each stable file hash to 10 MiB. The fixture creates
the outside-root copy and symlink targets inside the same disposable workspace.

For each of 17 passes the helper calls the real
`controller.media_catalog_runtime.discover_jellyfin_source_offers` with
`limit=1`. Rust independently runs the probe on the marked database. Both
use the same bytes, loopback port and synthetic observation time for that
pass. The peer checks the ordered, bodyless GETs for identity, path, item
metadata, PlaybackInfo and the static video range. It checks the exact token
header and viewer query and observes withdrawal of previous grants before
the first per-item lookup. A successful pass requires ten GETs per client.

The test compares the published count and Python readback of both databases:
offer and rendition identity, catalog revision and discovery position, full
destination readback evidence, content and canonical path hashes, tracks,
and scoped `playback.read` grants. Python checks the five-minute expiry
boundary and rejects cross-viewer lookups. Bob's active grant survives each
refresh of Alice's copy of the same item. A refresh can leave an older offer
on disk with no usable grant.

Negative cases cover an outside path, a symlink, substitution of a symlink
after hashing, a different viewer, changed provider ID or rendition, an
incorrect byte and a malformed range. A separate fault changes the catalog
row's source revision during the range request while holding the generation
constant. Publication must recheck the revision and issue no grant. A later
scan succeeds against the new revision. The range verifies one remote byte;
the full digest describes the local file. This original test uses one movie
and one rendition per viewer, with an end-of-page cursor.

### Discovery pages and restart (`e3e2c68f5`)

`discovery_pages_resume_after_restart_and_reject_stale_cursor` seeds five
fresh movies per viewer in reverse ID order. Each movie has a distinct
title, TMDB ID, item ID and private path. All five paths use copies of the
same synthetic FFmpeg clip. A stale row sorts between the first two movies.
Alice and Bob share the catalog IDs but have independent grants and cursors.

The 13 calls compare the real Python runtime function and Rust against the
same ordered loopback script. The peer expects one identity preflight per
valid page, then the exact per-item reads. Limits 0 and 21 fail before any
network request. Accepted limits include 1, 2, 3 and 20. The query filters
fresh rows before taking `limit + 1`, resumes strictly after the saved ID,
and saves the last scanned ID only when a further row exists. Both a short
final page and an exact-size final page clear the ID. The next call starts
at the beginning. A failed byte check still consumes a slot.

The Python helper replaces its interpreter three times with `exec`, reopens
the existing databases and checks the saved state. Rust reopens SQLite on
each call and carries no in-memory cursor. The restart checks cover both
viewers mid-scan and the boundaries of a catalog generation change. A source
revision change prevents publication for that item. A generation change
during the final range request leaves both per-item publications committed
but rejects the page cursor update. The following call ignores the old
generation's cursor and resumes at the first movie. Each call compares all
offers, historical grants, active permissions, revisions and positions, and
checks that off-page siblings and the other viewer remain unchanged.

This qualification covers a single rendition per synthetic movie. It does
not register a production source, exercise general path mappings or restart
the four-store Unix worker.

### Discovery after Unix worker sync (Linux, `647b31d8e`)

`discovery_publication_is_fenced_across_worker_replacement` opts in with
`private/discover`. The launcher creates a separate 0700 `sources` directory
in the disposable workspace. The Python helper generates the FFmpeg clip and
three copies in `sources/media`. One scripted IPv4 loopback listener serves
both catalog and discovery requests. The worker stages the catalog year with
the movie metadata and runs one two-item discovery page only after a successful
sync commit. The shared publisher uses the leased `index/native.sqlite` and
the same fixed viewer as the progress reader. Its observation clock advances
one second from the previous persisted page time.

The first process syncs four movies, publishes A and B and records B as the
last scanned ID. After retirement the launcher starts a new Unix worker on
the same four stores. Before any tick it reads B's evidence. Empty incremental
syncs preserve the catalog revision, so discovery resumes at C. The test
changes each of the four lease epochs in turn **after** C's offer and grant
SQL executes and **before** commit. The final fence rolls both back; the
cursor and prior page survive. Each retry requires an explicit launcher tick.
After restoring the epochs, C and D publish and the cursor wraps. An outside
path and a symlink withdraw A and B's grants without affecting D. A failed
catalog request then hides evidence and produces no discovery requests.

Only in this fixture, a successful authenticated progress GET for the exact
work, edition and item can include `source_evidence`. The test-only lookup
checks the fresh revision, viewer, loopback origin and active playback grant.
It returns the revision and hashes of content and path, excluding raw paths,
grant identifiers and credentials. The test compares both hashes to the
temporary media and checks 401 and 403 denials. This extension does not
change the production response schema. Playback is exercised separately below.

### Authenticated playback of discovered offers (`bd18eac6f`)

`discovered_offers_authorize_tcp_playback_across_replacement` uses the normal
TCP playback open, event and session GET routes. The private launcher pins
the peer port in each worker before sending requests. The test disables the
`source_evidence` extension and uses no progress requests. It takes the offer
ID from the leased index and checks the selected grant, event sequence and
invalidation in the playback registry.

Only the marked Linux test binds `fixture-user-1` to the discovery viewer
for playback. The shared SQLite reader checks the port against the scoped
database marker and requires the exact `http://127.0.0.1:<port>` location.
The supported synthetic rendition is `source1`, 160×90 MPEG-4, audio track
`"1"`, no subtitles, and a lowercase SHA-256 revision. IDs, reference,
evidence, timestamps, work and edition must agree. The scoped grant must
have its derived ID, exactly `playback.read` and a five-minute lifetime.
The fixture uses persisted discovery time for evidence and grant checks;
the owner registry retains its separate test clock. Other readers retain
their original location, track and wall-clock rules.

After replacement, the same session reads back its first event and accepts
the next sequence. Invalid location, track, rendition, revision and evidence
formats return 503 without consuming an event or invalidating the lease.
The test also rejects malformed grants, checks cross-viewer isolation, and
withdraws grants through real discovery refreshes against unsafe synthetic
paths. GET and event reauthorization invalidate the affected sessions while
a sibling remains usable. A changed catalog revision and the exact grant
expiry boundary deny further access. The ordered peer script allows no
additional provider requests for playback authorization. This test covers
session authorization and state, not media transport or general source formats.

### Native content over TCP (`9bda7ed91`, DAG I)

`native_content_from_discovered_offers_over_tcp` includes the manifest's
`media.offers.offer_id.content.read` route in the signed four-store test
worker. The client sends authenticated GET and HEAD requests to
`/api/v1/media/offers/{offer_id}/content` through the loopback controller
edge. The test uses the URL-encoded offer ID from the leased index. No
progress extension, content ticket, or Jellyfin compatibility route is used.

The worker checks the four storage epochs and pinned index, then uses the
discovery playback authorization reader and fixture clock. For an authorized
offer it rechecks the viewer and item path with the scripted Jellyfin peer.
Only the expected private movie path is accepted. The worker compares its
canonical path hash with discovery evidence, opens a nonempty regular file
without following a final symlink, and checks device, inode, size and mtime
against the descriptor and path after reading. It verifies the full SHA-256
before evaluating conditional or range headers. A second authorization
lookup must still return the same grant, offer fingerprint, item and hashes.
The response reads from the same verified descriptor.

Generation one verifies full MP4 bytes, HEAD metadata, anonymous rejection,
read scope and viewer isolation. The replacement serves ranges from the
persisted offer before another catalog tick. Tests cover inclusive, open,
suffix and clipped ranges; 416 responses; strong and weak tag comparisons;
If-Match precedence; and If-Range fallback. A last-byte change denies even
a prefix range and a conditional request. A substituted path hash, local
symlink, outside-root hint, provider symlink or wrong viewer denies delivery.
The peer also withdraws a grant during path resolution. A later discovery
refresh withdraws another grant while an independent sibling remains readable
until its exact expiry boundary.

The small GET and HEAD corpus retains its single-block responses and
conditional checks. No live source root or provider configuration is consulted.

### Multi-block native GET (`4e7e676d2`)

`native_multiblock_content_over_tcp` appends a deterministic MP4 `free` box
to the private FFmpeg movie before discovery. The test client holds the
expected bytes for comparison. Discovery and delivery hash the full file in
64 KiB blocks with a 10 MiB file limit. Changing the last byte before a GET
for the first two blocks yields 404 before any media is delivered.

For GET spans over 64 KiB the worker returns a Host response stream with
the selected content length. It reserves its one-slot channel before each
positional read. The Host window is two chunks. Each block rechecks the
leased index, catalog revision, offer fingerprint, exact grant, expiry and
revocation. Descriptor and path identity, size, modification and change times
are checked around reads, with a final storage fence before enqueueing.
No SQLite transaction spans a network wait. A failed check ends the response;
bytes already queued cannot be recalled.

The TCP client limits its receive buffer, pauses reads and checks that the
producer has not queued the entire file. It then compares every byte for
both full and unaligned ranged GETs. A private Unix socket pauses other
transfers after block one. Revision drift, each of the four lease epochs,
exact expiry, grant withdrawal, file mutation and worker retirement each
leave the block count at one and close the incomplete response. Drain joins
the producer before retirement finishes.

The TCP disconnect case requires producer channel closure after at most
eight 64 KiB blocks in this setup, followed by a successful range GET.
Completing the entire file after disconnect fails the test. Separately,
`native_content_receiver_drop_stops_before_read_ahead` drops the worker
response receiver with one block queued and verifies no second read occurs.
The streaming test uses a controller bearer JWT.

### HTTP response cancellation (`365413761`)

The axum response body owns the Host feed directly. Dropping it closes only
that HTTP response stream. Unread data frames and later frames on the closed
stream receive the existing `not_found` fault. `CapabilityRuntime` observes
the refusal while waiting for window credit or channel input and drops the
worker receiver. Producers that reserve channel capacity or watch for closure
can then stop. This does not undo the handler, retry the request, or change
receipt handling. RPC discard, request bodies and WebSockets retain their own
acknowledgement rules.

The wire ABI has no standalone HTTP response cancellation operation. When
all frames have already been acknowledged, the next frame communicates the
closure. An idle producer can remain open until then or until retirement.
TCP detection, buffered bytes and in-progress source reads can precede
cancellation; the fixture's block count is not a general network bound.
`ozma-capability/tests/runtime.rs` covers an unread window, a blocked sender,
an idle sender after a refused frame, a concurrent response and normal unload.

### Python content tickets across Unix worker replacement (`35f0ba6b1`)

`scripts/provider_content_tickets.py` creates a fresh in-memory Ed25519
`MediaTicketAuthority` in a private temporary workspace. It calls the
controller's `_media_content_ticket_binding` and `_create_media_content_ticket`
helpers with the discovered offer, grant, scope and revision. Only the public
verification key is saved for the replacement edge. Ticket strings travel
over private pipes to the test client and in the loopback HTTP Cookie header.
The helper signs an already-expired example using a past issuance time.
Signature and expiry verification use `ozma_controller_auth::jwt::verify`,
the media-content audience and the real clock. The fixture's discovery
clock continues to govern the underlying grant.

The test authenticator gives a valid controller bearer priority, including
when that principal lacks the required scope or viewer binding. If bearer
authentication fails, a single `ozma_media_content` cookie can authenticate
only GET or HEAD on its exact offer content path. Duplicate tickets fail
closed. The Host strips cookies and authorization headers. The test uses the
opaque authenticated session field for a digest of the five binding values.
The worker recomputes it from the live viewer and SQLite authorization before
any provider lookup. It receives neither the signed ticket nor raw claims.

The TCP corpus checks full GET, HEAD and ranged GET, wrong path and route,
foreign viewer, wrong signing key or audience, expired ticket, stale scope,
grant and revision, and rejection of a media ticket as a bearer. The original
cookie and controller JWT work after replacement; a revoked controller JWT
remains rejected. Discovery withdrawal denies both authentication paths.
After a fresh grant is published, the old cookie stays denied while the JWT
can read the bytes. Responses and provider requests are checked for credential
leakage. This test isolates cookie consumption from HTTP issuance.

### Native HTTP ticket issuance and Chromium (`6b0b36e94`)

`native_ticket_http_issuance` runs the signed four-store Unix fixture as
`media` so the Host applies its request-bound media cookie policy. Only the
manifest's `POST /api/v1/media/offers/{offer_id}/content-ticket` route can
set `ozma_media_content`. Other fixtures retain their `probe` identity.
The worker checks the bound viewer's controller JWT identity and read access,
then checks the live discovery binding before and after signing. A dedicated
`JwtKeyRing` in the disposable private workspace survives worker replacement
within the test. The edge verifies tickets with its public key. The signing
key is separate from the controller login key.

The client requires `Cache-Control: no-store` and JSON containing only
`content_url` and `expires_in`. The single host-only cookie has `HttpOnly`,
`Max-Age=300`, the canonical encoded offer content `Path` and `SameSite=Strict`.
This HTTP loopback fixture permits omission of `Secure` only on the issuance
route. A private fault injects a broader cookie
path and verifies that the Host discards the cookie. Neither a content cookie
nor its token presented as a bearer can issue a ticket. Revoking the controller
JWT blocks further issuance across replacement. An existing ticket remains
usable for its own lifetime while its grant is active. Withdrawal blocks both
issuance and delivery.

The optional `native_ticket_chromium_storage` runs `/usr/bin/python3 -EPB`
with Playwright and cached Chromium, using `--disable-gpu`,
`--disable-software-rasterizer` and `--disable-accelerated-video-decode`.
The client receives credentials over stdin and suppresses browser output.
Only the fixture page is supplied by Playwright; POST and GET go to the
loopback Host. A fresh browser context checks stored attributes and expiry,
absence of the cookie on a sibling ticket POST, and a cookie-only range GET
returning 206 with the exact content range and bytes. No browser download,
live provider or persistent browser profile is required.

### HTTPS and HTTP downgrade (`76d84958e`)

`native_ticket_secure_host_policy` disables the Host's plain HTTP mode and
leaves the insecure cookie allowlist empty. The signed Unix worker adds
`Secure` based on private fixture configuration. The Host drops an otherwise
valid cookie when the worker deliberately omits `Secure`. The test repeats
the exact attribute, path, authorization, replacement and revocation checks.

`native_ticket_https_chromium` adds a temporary Python TLS terminator on
IPv4 loopback. OpenSSL creates a disposable certificate and key; the files
are removed after loading. Chromium's certificate exception is limited to
that public key. Only Chromium maps `media.ozma.test` to `127.0.0.1`; no
system DNS or trust settings change. The relay passes the ticket POST and
content GET to the private HTTP Host, preserving `Set-Cookie`. TLS ends at
the relay. Chromium verifies storage of the host-only, `Secure`, `HttpOnly`,
`SameSite=Strict` cookie with the encoded content path and five-minute expiry,
then receives the exact 206 range using that cookie alone.

The same browser context loads an HTTP page on a second loopback port with
the same hostname. It checks `isSecureContext` is false, avoiding localhost
exceptions, and makes a same-origin range request to the identical path.
The HTTP listener requires exactly one non-Secure `SameSite=Strict` control
cookie and no authorization header. This proves the request reached the wire
while Chromium withheld the still-stored ticket. The listener never proxies
the downgrade request.

## Catalog sync loopback transport

The peer accepts only the scripted bodyless `GET /Users/Me` and `GET /Items`
requests. It checks one viewer-specific MediaBrowser Authorization header,
the requested fields, page offsets, viewer and incremental date filter.
Synthetic tokens pass to Python on stdin. Neither client uses a configured
origin, proxy or live credential. Private path, source, URL and token markers
in responses must stay out of stored Python references, diagnostics and
projected results. A redirect targets an unexpected local path; following it
fails the request trace.

## Observed behavior

- Two viewers share an item ID and TMDB identity. Alice's native position
  stays at 899 ms as her provider position changes from 321 to 876 ms. Bob's
  played state is independent. UserData alone does not change the fallback
  source fingerprint. `DateLastSaved` takes precedence when present.
- Incremental polling overlaps the previous watermark by five minutes.
  An omitted item survives a delta. A completed full scan marks missing
  items stale. Stale and unknown rows yield no provider progress.
- HTTP 401 during identity lookup and 403 during item fetch produce `revoked`.
  A mismatched viewer, redirect with an invalid page, inconsistent total or
  timeout produces `unavailable`. Previously fresh rows in that scope become
  unknown. A failed second page leaves the original tick values intact and
  no staged scan rows in either database. The next explicit incremental call performs a
  full scan after failure.
- The timeout case withholds a valid second page for two seconds against a
  500 ms deadline. The ordered request trace rejects extra calls, retries,
  redirect follows and writes. The fixture drives individual adapter calls;
  it does not start `run_catalog_sync`, which has its own identity preflight
  and periodic polling loop.

Coverage is limited to synthetic ASCII movie metadata, fixed-length JSON,
one item per page, up to four items and a fixed observation clock. The Rust
model does not implement a persistent sync daemon, provider mutations or
general Jellyfin transport. No production route or dependency is added.
