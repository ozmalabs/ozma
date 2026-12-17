# Media M0 Python parity capture

This is a sanitized, deterministic first capture for the Rust media migration.
The reference is the current Python controller; no live Jellyfin, Seerr,
Radarr, Kodi, or playback call is made.

Run from the repository root:

```sh
python3 docs/media-migration/m0/capture.py
python3 docs/media-migration/m0/capture.py --check
```

The capture builds the real FastAPI app with temporary state and an ephemeral
JWT key, writes catalog requests through the real scoped catalog routes and
`MediaIndex`, and calls production playback/request state-machine methods with
fake provider and receiver seams. Credentials, signing keys, provider origins,
and machine paths are not serialized. Generated observation timestamps are
replaced by a type-preserving `"<timestamp>"` marker.

`fixtures/inventory.json` records all 38 A3 media-owned paths and all 87
Jellyfin-compatible handlers absent from both OpenAPI specs at controller
inventory SHA-256
`f1c5021806f7c2fcc98ee5a10deddd07df59c7c36042c3ae66db1ac95d483b07`.
The source M0 capture replays against this A3 ownership snapshot, but the
current controller tree has since changed: `capability_map.py --check` reports
live inventory prefix `a814f95a279d` versus A3 prefix `f1c5021806f7`, and
`manifest_gen.py --check --cap media` requires A3 regeneration. The generated
K-media artifacts therefore remain stale. `capture.py --check` verifies the
Python reference fixtures against the checked-in M0 sources; it does not clear
the A3 inventory or K-media artifact gates.
`catalog.json` contains matching-user and denied-user route responses;
`decisions.json` contains ambiguity, provider-failure, matching and mismatched
receiver readback, receiver-lost-reply, and acknowledged-open-without-readback
outcomes; an acknowledged `Player.Open` with no active-player readback remains
unknown and is issued once. A definite resume-option rejection permits one
fallback `Player.Open` without options, with exact-item readback required.
`recovery.json` records
lost Seerr request reply reconciliation with one POST and a successful status
readback, an unknown outcome when readback is absent or fails, and a definite
HTTP 400 rejection. Each ambiguous write has one POST and no retry.
`rust-wire-parity.json` carries acceptance vectors from the passed P1 grid
pilot for ordered JSON keys, integers beyond 64 bits, and NaN rejection. It is
an explicit Rust implementation requirement, not a claim that Rust media
already passes; replay it through the capability edge once `R-media.impl` is
unblocked. It also maps 12 sanitized direct-stream cases into proposed A4.9 /
ABI 1.6 `context.credentials` vectors: canonical and `/emby` ticket-first
fallback, valid-ticket precedence, first-present header ordering, and 401
denials. The expected forwarded requests strip every declared credential
source while preserving `Range` and `PlaySessionId`, and expected logs omit
credential values; these conformance vectors remain pending the SDK revision
and Rust worker. `coverage.json` classifies them as both contract-handoff and
Rust-parity work that remains open. The capture asserts the accepted 206 and
401 outcomes so recapture cannot silently change their semantics.
Each captured JSON route response also has a sanitized `json_text_key_order`
string. It preserves response field order and integer values through fixture
serialization; it supplements the parsed JSON object for Rust parity review.
`seerr-feed.json` captures exact title/year search and viewer-scoped request
status/ID selection, sanitized HTTP 503 find/status failures that do not
become a false no-match or absence result, plus a newest-request bootstrap
with no historical replay and a cursor feed that advances over other-user,
4K, and inactive requests while returning only the configured viewer's
eligible movie request. It now
also records typed request/response projections for `media.seerr.find`,
`.status`, `.request`, and both bootstrap/feed calls to `.requested_movies`,
retaining raw Python adapter results beside their contract field mapping.
Recovery cases project `now_exists`, `outcome_unknown`, and `rejected` outcomes.
Provider requests record only sanitized method/path/query; no credential or
request header is serialized.
`provider-rpc.json` captures Jellyfin search normalization, scoped PlaybackInfo
source facts, paged episode facts, and sanitized provider failure through the
active Python methods used by media's voice RPCs. It also captures Home
Assistant TV state read, conditional wake, and readback, including the
already-on no-write path and a failed state read with no wake write. A failed
`turn_on` HTTP response is attempted once and leaves the captured TV state off.
A lost transport response is not retried; bounded state readback confirms the
wake if the effect applied, or leaves it unconfirmed if the TV remains off.
Fake transports emit only method/path/query and nonsecret request bodies;
bearer credentials and provider error details are excluded. This adds direct
vectors for Jellyfin read methods and Home Assistant's media-router adapter. It also
records Kodi JSON-RPC active-player reads, exact-item `Player.Open` readback,
including a lost `Player.Open` reply reconciled by exact-item readback without
a second open,
pause/resume/seek/stop confirmation, already-paused idempotence, no-active,
ambiguous-active-player, and mismatched-grant no-write outcomes, and command or
post-command-readback ambiguity through the media-router workflows. Lost
`Player.PlayPause`, `Player.Seek`, and `Player.Stop` replies each produce one
effect attempt and no retry. Applied-then-lost replies are resolved by one
readback to `confirmed` or `stopped`; unapplied lost replies remain unknown.
Post-command readback failure for pause, seek, and stop also produces
`outcome_unknown` without retry. Failures while reading the active item or its
initial player state are recorded before the control effect and likewise send
no `Player.PlayPause`. It
also exercises `Player.Open` transport/server failures through both the HTTP
adapter and the workflow, asserting one attempt and `outcome_unknown`, and
captures sanitized HTTP 401/503 read failures, transport failure, malformed
JSON, an invalid JSON-RPC response shape, and a
JSON-RPC error code through the actual adapter. The already-on and failure
cases run through the fake transport. HTTP Basic credentials, bearer
credentials, and provider error bodies are not serialized; dormant Jellyfin
access-grant methods remain outside this fixture.
`radarr.json` also maps the active `download_status` Python tuple into the
K-media method's `{state, message}` response shape beside the exact
`{tmdb_id}` request; the raw provider observations remain available for
transport parity.
`catalog.json` also reopens the Jellyfin compatibility SQLite runtime and
confirms that an active opaque token, server identity, token revocation, and
private file permissions survive runtime reconstruction. The token itself is
never serialized. This verifies local store reopen behavior; it does not
qualify B1 lease delivery, fencing epochs, or stop-then-start owner hand-off.
The same capture verifies that direct-stream requests with an invalid
`api_key` and valid `X-Emby-Token` or `Authorization: MediaBrowser ... Token=...`
header still succeed with HTTP 206 on both canonical and `/emby` routes.
An invalid ticket without a MediaBrowser credential returns HTTP 401 with only
an authentication error on both aliases. When both headers are present, a valid
scoped ticket takes precedence over invalid header values and returns 206; with
an invalid ticket, an invalid `X-Emby-Token` takes precedence over a valid
MediaBrowser `Authorization` header and returns 401, matching the Python
reference's first-present header rule. These vectors preserve legacy fallback
and source order while recording only sanitized credential placeholders. Valid
MediaBrowser credentials also complete PlaybackInfo,
playing, progress, and stop operations on both aliases; the active-session
readback captures the updated position before stop, and a second readback
confirms that the stopped session is absent. Logout returns 204 and revokes the
token on canonical and `/emby` paths using both credential header forms; a
subsequent protected `/System/Info` request with that token returns 401. A
valid `X-Emby-Token` and MediaBrowser Authorization header also reach all six
protected POST operations on both canonical and `/emby` routes. The
`/Sessions/Capabilities/Full` handler is side-effect-free and returns 204;
the stateful playback and session operations have response/readback evidence
as described above. A
protected `/System/Info` request also rejects a
valid controller JWT and a trusted WireGuard source without a MediaBrowser
token. The four shape-ambiguous classes named in MEDIA-JF-OZMA-FALLBACK
(non-UUID item ID, non-UUID user ID, unsupported DisplayPreferences ID, and
unlisted artwork type) are captured on canonical and `/emby` aliases. Additional
nested paths cover non-UUID user IDs and item IDs in user-item and user-data
routes, including `UserItems/{item_id}/UserData`. Controller JWT requests
return 404 on the nested cases. Trusted WireGuard requests return 404 on the
six nested path variants and 403 on the two `UserItems` query variants; all
are denied without a media representation. Valid
`X-Emby-Token` and MediaBrowser Authorization headers return 401 on all 16
shape variants (32 requests) because malformed shapes fall through to Ozma
auth. This is representative denial evidence; it does not replace the full
compatibility-route auth review. Across all 74 protected operations, the
capture also combines a valid controller JWT with an invalid `X-Emby-Token`,
and combines trusted WireGuard with each invalid MediaBrowser header form.
Every combined-context request returns 401, showing invalid MediaBrowser
credentials cannot fall through to the broader controller or network auth
paths. A complementary `Users/Me` check sends a valid MediaBrowser token with a
valid controller JWT and with a trusted WireGuard source, on both canonical
and `/emby` aliases. All four responses identify the MediaBrowser viewer,
confirming the other context does not replace the compatibility principal.
The precedence matrix also replays every protected GET operation with a valid
`X-Emby-Token` alongside a valid controller JWT and, separately, a trusted
WireGuard source. It also pairs Alice's valid `X-Emby-Token` with a different
viewer's valid MediaBrowser `Authorization`. Each response must match the
first credential's valid-token-only baseline byte-for-byte, including
scoped-ticket denials for HLS assets. An expanded
path-shape matrix adds 34
canonical/`/emby` variants across item suffix handlers, user views/items,
artwork index bounds, PlaybackInfo, direct streaming, each HLS path component,
and encoded or double-encoded path separators. Each is probed with a controller
JWT, a trusted WireGuard source, and both valid MediaBrowser header forms (136
probes total); all receive only 401/403/404 responses without media data. The
capture checks JSON error bodies
as well as content types so no successful metadata or byte response can pass
as a denial. These are representative shape partitions; provider-failure
intersections and exhaustive arbitrary path-value review remain open.
`coverage.json` records each dynamic fallback case and its principal/status
count, alongside a static
dispatch classification for all 87 route templates using valid representative
IDs: 13 are public and 74 require a MediaBrowser token, with no valid template
falling through to Ozma auth. All 13 public operations return HTTP 200
anonymously, with a valid controller JWT, from a trusted WireGuard source, and
with an invalid MediaBrowser token; all 39 alternate-context probes return
HTTP 200. The capture also sends a valid controller JWT and a trusted WireGuard source
to each of the 74 protected operations; all 148 requests receive HTTP 401 before
the compatibility handler and return no media data. An invalid MediaBrowser token is also sent to all 74 protected operations;
all 74 return 401. A viewer token is also tested against all 12 canonical and
`/emby` GET routes with a different real synthetic user ID; both credential
forms receive 404 on all 24 requests with no media data. Requests that name
another user's ID through 22 protected `userId`/`UserId` query routes also
return 404 with no media data using both header forms (44 responses). A valid
`X-Emby-Token` and a valid `Authorization: MediaBrowser ... Token=...` header
are each sent independently to all 62 protected GET operations. For each
credential form, 60 reach route-specific responses (200 or 404 for synthetic
item state), while the two HLS asset aliases return 401 because those handlers
require a scoped playback ticket. This verifies both supported header forms
for GET routes. Both forms also reach all 12 protected POST operations
independently. Those empty-body probes establish auth routing only. Separate
valid-payload cases cover PlaybackInfo, capability registration, session
start/progress/stop, and logout for both credentials and canonical/`/emby`
aliases; active-session position and logout revocation are read back. Provider-
failure intersections and dynamic shape coverage across the full facade remain
open, so the broader matrix remains open.
`hls.json` captures one successful two-second 240p HLS VOD package through the
production packager with a generated H.264/AAC input, `libx264`, one manifest
variant, and one validated private segment. This is CPU fixture-generation
evidence; it does not qualify the GTX 1660 SUPER encoder, API session grants,
HTTP segment delivery, or a receiver. It also confirms that a ready session
and package survive an index reopen before expiry; an abandoned `building`
reservation and its staging directory are removed after 30 minutes, an
expired ready session and package are removed by request-time cleanup, and a
separate expired session/package plus abandoned build are removed by the actual
FastAPI startup hook against the reopened SQLite index. Reopen therefore
preserves a ready package only while the index and package root remain available at the
same paths and the grant and expiry remain valid. A path rebind requires the
old session to be closed/reconciled and the package to be rebuilt. This is
local fixture evidence, not a fenced lease or owner hand-off qualification.
`radarr.json` exercises the real Radarr queue adapter against a
mocked HTTP transport for a matching ETA, complete no-match, incomplete queue,
failed import, and timeout. Incomplete or failed provider reads remain
uncertain; no live provider is called. `durability.json` reopens a temporary
`MediaIndex` database and confirms that the scoped catalog row, completed sync
cursor, watermark, and snapshot revision survive reopen. `acquisition.json`
carries one idempotent Seerr acquisition through accepted, queued, imported,
and playable states with reopens between stages; a duplicate begin returns the
existing record and no second provider write. These cover local SQLite
persistence and state-machine recovery, not B1-granted storage lease discovery
or migration to a production media store. It also records nine typed
`media.acquisitions.begin`, `.list`, and `.transition` request/response vectors,
including idempotent replay and an empty cross-principal list. Principal scope
stays in trusted context and out of method payloads. `probe.json` captures a generated
H.264/AAC/forced-subtitle presentation, 8-bit and 10-bit AV1 presentations and
RFC 6381 codec strings, missing/invalid media errors, subprocess
success/failure/timeout/output limits, and FFmpeg build fingerprint stability.
The capture exposed a bug where `discover_ffmpeg_build` omitted the installed
`libaom-av1` encoder; the Python listing parser now accepts hyphenated names,
and the fixture requires the AV1 probe and inventory to agree. The Rust shared
library must preserve this corrected behavior. The same fixture now contains
three deterministic `controller.gpu_order` cases for encoder selection,
command-line selection, and the software-encoder no-op; the cases verify that
the pure `needs_pci_order` predicate selects PCI ordering without reading
environment state, while the child-environment helper changes only
`CUDA_DEVICE_ORDER=PCI_BUS_ID` and preserves other values. The Rust library
test replays all three vectors. This is host-independent helper parity, not a GPU execution
qualification. It also captures the compatibility facade's scoped
PlaybackInfo,
range-stream, session progress/stop, ticket/logout, public-information, catalog
and artwork endpoints. `coverage.json` tracks each inventory operation
individually. `Sessions/Capabilities/Full` has eight body-size boundary
vectors across canonical and `/emby` aliases and both MediaBrowser headers:
65,536 bytes returns HTTP 204 and 65,537 returns HTTP 413. Fixtures retain
only each body length and digest. The `Playback/BitrateTest` query has 24
size-boundary vectors across both aliases and both supported MediaBrowser
headers: sizes one and 5,000,000 return their expected response lengths, while
zero, negative, non-integer, and above-limit values return HTTP 400. `Items`
and `Users/{user_id}/Items` have 72 query-boundary vectors
across four aliases and both supported headers: invalid pagination/search/type
parameters return 422, and unknown parent views return 404. The
`AuthenticateByName` login endpoint has 36 additional sanitized boundary
cases across its canonical and `/emby` aliases: invalid credentials return
401, while malformed or incomplete bodies return 422. These fixtures retain
only redacted request shapes and response status, since validation errors can
otherwise echo submitted values. The
current HTTP capture has at least one sanitized fixture for
43/43 A3 media operations and
87/87 compatibility handlers, including both `/emby` aliases. Catalog metadata
and reviewed identity writes use temporary state. Workflow create/list/readback fixtures use
a synthetic provider-capture definition and do not dispatch or execute it;
they require no tuner. The HLS path fixture records the
fail-closed response when a direct-play session has no HLS package; it does not
qualify a successful HLS transcode session. HLS create and offer-play fixtures
cover unknown-offer rejection, and HLS close/read fixtures cover absent
sessions; they do not qualify successful packaging, segment delivery, or
receiver playback.

Cross-principal fixtures explicitly deny catalog browse, collections, identity
candidates, item detail, artwork, metadata/identity updates, media control, and
placement/optimization policy updates. They provide representative scoped
denial evidence; they are not a full per-route authorization/fault matrix.

The Lane D M0 fixture criterion is met: the required scoped catalog, provider
failure, playback decision, recovery, and receiver outcomes reproduce at the
recorded inventory hash, with fixtures for every indexed route and
compatibility handler. `coverage.json` keeps the additional route scope/fault,
provider-adapter, RPC method-level request/response, granted-resource, and
receiver matrix open for K-media's broader inventory and parity contract; the
current media manifest declares no events. Local SQLite reopen behavior
is captured; B1-granted durable storage and device/port/network lease lifecycle
remain open. Most sanitized fixtures are copied byte-for-byte into
`capabilities/media/fixtures/m0/` with digests in `PROVENANCE.json`, but the
current copies of `acquisition.json`, `catalog.json`, `coverage.json`,
`decisions.json`, `jellyfin-sync.json`, `radarr.json`, `rust-wire-parity.json`, and
`seerr-feed.json` differ from their M0 sources. `provider-rpc.json` is not
copied yet. The other copied fixtures match. Kiro needs to copy these eight
changed files plus the new provider fixture, refresh provenance and the
K-media contract/index from current A3, resolve the credential-context
revision, and record formal sign-off in `capabilities/media/`.
