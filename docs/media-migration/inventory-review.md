# K-media inventory review evidence · 2026-12-24

This comparison leaves the checklist, generated artifacts and deployment gates untouched.
It covers the default and synthetic configured-receiver runs of the isolated generator.
The receiver scan adjustment and ownership repairs are described in [candidate.md](candidate.md).

## Reproduce from the integration checkout

```bash
TMPDIR=/tmp/opencode PATH=$PWD/../ozma/.venv/bin:$PATH make media-contract-review
TMPDIR=/tmp/opencode PATH=$PWD/../ozma/.venv/bin:$PATH python -m pytest -q tests/unit/test_{prepare_media_contract,review_media_inventory,media_cutover,manifest_gen_guard_scope}.py
```

The reviewer reads `report.json`, `candidate/`, `candidate/opt-in/` and both
`candidate/recaptured-m0/` trees. `verify_outputs` requires the exact 16 paths
per variant and rehashes every file, including the Markdown maps. The reviewer
also compares controller and fixture inventories, capture inputs, core/media ABI
and actual route rows. The report omits local-policy digests, so the reviewer
checks membership and pins the full candidate policy separately. Both variants
use SHA-256 `4466bdf758d0abfc92f819382cc563f3a957067ede6c6c99775ea82555a14784`.
It requires both OpenAPI generation and post-checks to exit 0 in both variants,
compares the OpenAPI files with the report, A3 and inventory digests, and rejects
snapshots from a different shared generator or working-tree wrapper.
For each variant, `inventory.ozma_head` in `ownership-map.json`,
`capability-map.json` and `callback-graph.json` must match `snapshot.git.head`
exactly (40 lowercase hexadecimal characters, nonzero). The reviewer checks
each map's SHA-256 against the report and requires the recaptured M0 ownership
map to match the same ownership-map digest.
The reviewer reconstructs the isolated `nodes.get` alias from pinned core
override bytes and compares its digest with the index. Media still requires
the exact tracked override digest.
Exit 2 indicates unusable evidence; 1 flags unexpected differences in the JSON;
0 means the comparison completed with the expected differences. These are
consistency checks against a local capture, without independent attestation.

Controller SHA-256: `347d84d1fcb8550812efa90cd06bbecd45fd7f64dfd4d764fbb92c28c7cd7a05`.
Reviewed Git SHA: `624b0b66fbbbfb380d1c27a9fb1806f1a3abf380` (379 controller files).
All 440 input digests matched the checkout (379 controller files and 61 other
inputs). All 32 output digests, all six map revisions and both recaptured
ownership copies passed review. The four targeted suites passed (179 tests in 35.79s).
The [checklist](../../capabilities/media/SIGNOFF.md) at SHA-256
`e0d7fbef626b6a753386679bd30a2069d03cc3a9f79715bd96c9710f61718980`
describes ABI 1.4 and inventory `434842ec…`. The tracked media manifest says
1.2 and its inventory file says `f1c50218…`; its fixture provenance says
`434842ec…`. The tracked overrides SHA-256 is `0c2592ed5447a887a46c53387a29c6d85ce20ddb684223c27d5039ef32a246b9`.

| Input | Media manifest SHA-256 |
|---|---|
| Tracked | `185b2ca413594fd92856b73312bcb4ba6ba8879ef8c719a31668cd3662996ae5` |
| Default | `7bcbdcbcd7dc6c96bf34acae8aa8e54549bd9dfacefc909e1e905400fd9d987e` |
| Receiver | `c9cb3b49d8bd82613fe5de99d5d09854fdb0d83d80e0055d85816a6abd26bffa` |

Each core/media pair declares ABI 1.6. Both isolated M0 captures and checks
returned zero, with 14 files each (SIGNOFF §8 says 13; `provider-rpc.json`
is additional). The inventory's `captured_utc_date` remains the override's
2026-12-15; the recapture provenance records 2026-12-24.

Compared with `/tmp/opencode/ozma-media-review.iaDL2F3s` (`2866c3ebf`), only
`controller/api.py` and `controller/auth.py` changed among the inputs. Both
media manifests and both OpenAPI documents match byte-for-byte. In each M0
set only the embedded inventory changed in 13 files; `rust-wire-parity.json`
was identical. The three `_require_scope` lookup records at `api.py:1324`
are unchanged. The [callback comparison](candidate.md#registry-lookup-behind-the-scope-guard)
details the separate `RES-09` ticket authority edge and `key_store` line move.
The refreshed M0 provenance SHA-256 values are
`59673445488ddfc349d2367d55caf0221c1d7310c4d92128ca15dd1889599d4b` (default)
and `39921245a024c6743b74db83fdfb03a5856496f6e455cbd732e90a1ff6a6c019` (receiver).
The run in `/tmp/opencode/ozma-media-review.1FFgZfA8` at `2026-12-24T10:01:18.732253+00:00` passed
both OpenAPI post-checks and the updated inventory CLI (exit 0, `unexpected=[]`). The pinned workflow
schema was byte-identical across seeds; see [reproduction evidence](candidate.md#openapi-reproducibility). Both
cutover checks still report nine blockers each. Sign-off has 58 unchecked items,
no signature date, stale ABI and SDK revisions, and an open direct-stream
credential finding. Formal B1, G-core, Rust parity and single-owner rollback
still require manual evidence. Each pair has zero core issues and 12 media
issues; see [the gate and issue tables](candidate.md#handoff-mapping-each-remaining-finding-to-evidence-required).

## Routes against SIGNOFF §§1–2

| Input | Owned API paths / operations | Read / write / admin | All routes / operations |
|---|---:|---:|---:|
| SIGNOFF and tracked | 38 / 43 | 24 / 18 / 1 | 128 / 130 |
| Default | 43 / 48 | 27 / 20 / 1 | 133 / 135 |
| Receiver | 46 / 51 | 28 / 22 / 1 | 136 / 138 |

| Added operation vs tracked | Default | Receiver |
|---|---|---|
| `GET /api/v1/media/continue-watching` | read | read |
| `GET /api/v1/media/hls-jobs/{job_id}` | read | read |
| `GET /api/v1/media/playback` | read | read |
| `POST /api/v1/media/playback/event` | write | write |
| `POST /api/v1/media/playback/open` | write | write |
| `GET /api/v1/media/receiver` | absent | read |
| `POST /api/v1/media/receiver/control` | absent | write |
| `POST /api/v1/media/receiver/play` | absent | write |

**Removed: none. Changed existing operations: none**, including scope, route ID,
timeout, auth and ordered sources. The only receiver-vs-default additions are the
last three rows. A3 classifies the 38 tracked paths as working-tree-only,
the 43 default paths as pinned, and the receiver set as those same 43 pinned
plus three working-tree-only. The classification in SIGNOFF no longer applies.

The JSON expands multi-method routes by verb and retains exact manifest paths,
including `:path` converters (stripped only for A3/override matching).
GET+HEAD content and POST+DELETE watchlist share IDs; GET/POST progress stay
read/write separately. Health stays admin. `POST /api/v1/media/offers/{offer_id}/content-ticket`
stays read and is in both cookie policy lists. Legacy POST play, control and
offer play stay write. The 300000 ms entries cover HLS creation, content GET/HEAD,
media HLS assets, both PlaybackInfo POSTs and both pairs of stream/HLS GETs.
Other operations inherit the default. The ten literal/parameter ordering cases
remain a dispatch check; comparing method/path sets cannot prove FastAPI ordering.

All three manifests retain 87 `auth: none` compatibility operations outside both
OpenAPI documents (71 GET, 16 POST). The JSON enumerates every member by source
sequence. Policy contains exactly the 16 write IDs and 74 credential IDs.

| Operations | Kind | Sources in order |
|---|---|---|
| 13 pre-login | absent | none; includes lowercase `/users/public` without a matching lowercase `/emby` alias |
| 70 token | `jellyfin_token` | header `x-emby-token`, header `authorization` (whole MediaBrowser value) |
| 2 direct stream | `jellyfin_stream` | query `api_key`, header `x-emby-token`, header `authorization` |
| 2 HLS assets | `jellyfin_stream` | query `api_key` only |

The direct-stream declarations already list multiple sources. ABI 1.6 supplies
ordered `context.credentials` for invalid query plus valid header fallback on
`/Videos/{item_id}/stream` and its `/emby` alias. The checklist's singular
credential warning concerns delivery semantics. Manifest evidence alone cannot
establish 206 behavior, protected Ozma fallback, cookie security or live parity.

## Providers, resources and library (§§3, 6–7)

The generated provider tables reproduce the override table. Secret IDs and network
profiles below are declarations; no deployment leases or live calls were exercised.

| Provider and declared state | Secret IDs | Egress profile |
|---|---|---|
| Jellyfin catalog/search/artwork/playback/progress/library; grants deferred | `jellyfin-api-key`, `jellyfin-admin-api-key` | `media-jellyfin` |
| Seerr search/status/request/feed supported | `seerr-api-key` | `media-seerr` |
| Radarr queue observation limited | `radarr-api-key` | `media-radarr` |
| Kodi launch/control/readback delegated/limited | `kodi-credentials` | `media-kodi` |
| Home Assistant TV power limited, ownership open | `home-assistant-token` | `media-home-assistant` |
| FFmpeg/ffprobe local, limited; synthetic tuner/workflow unintegrated | none | none |
| Plex, Emby, music, audiobooks, generic streaming outside scope | none | none |

No resource was added, removed or changed against either the tracked manifest
or overrides, including access, sharing, names and egress. The 22 rows include
the five network and six read-only secret leases above,
`content-ticket-key` read-write, read-only `settings`, mesh-shared read-write
`nvenc`, mesh-shared read-only `library-sources` and `placement-sources`, and
exclusive read-write `media-index`, `jellyfin-compat-state`, `hls-packages`,
`artwork`, `placement-staging`, `placement-destination`. The network row for
Radarr says GET only in its name but declares read-write access. SQLite fencing,
lease delivery, restart behavior and key provisioning still need separate evidence.

The tracked contract and SIGNOFF list 14 `ozma-media-probe` symbols. Both generated
API tables and the override list 18. The additions are `gpu_order.uses_nvenc`,
`gpu_order.ffmpeg_command_uses_nvenc`, `gpu_order.needs_pci_order` and
`gpu_order.nvenc_child_environment`; no symbol was removed. The Rust crate root
re-exports all 18 names and exposes `pub mod gpu_order`. This textual check does
not verify signatures or runtime behavior; see [probe qualification](probe-qualification.md).
The override's routing-only explanation and the checklist's five-edge account
omit the `media_hls.py:21` import of `gpu_order.nvenc_child_environment`.
Both generated tables show five A2 imports and one A1 tracks route, all in the API.
The tracked manifest still requires video-streams. The two candidates drop that
requirement; only core remains, minimum minor 4 in all three manifests versus
3 in SIGNOFF §4. The same six core methods remain. The candidate maps the
[shared scope guard's registry read](candidate.md#registry-lookup-behind-the-scope-guard)
to `nodes.get` in core. The media `requires_methods` override still excludes it:
no receiver route has a `node_id` path parameter. No new node read permission
or credential access follows from the static callback edge. Each candidate index records
zero core issues (previously three) and 12 open media issues; see [candidate diagnostics](candidate.md#diagnostics-guard-correction-library-edge-a3-ownership).
Provider qualification, dependency review, issue resolution and cutover remain separate decisions.
