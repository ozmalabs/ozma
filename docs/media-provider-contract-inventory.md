# Media Provider Contract Inventory

**Contract revision:** 1 (inventory baseline, 2026-12-12)
**Status:** Initial repository audit; not a claim of provider parity.

This inventory records the provider behavior that is evidenced in the current
repository. A configured endpoint or a passing fake-provider test is not proof
that a live provider deployment or client profile is qualified. Each operation
must retain its provider identity, authority, observed state source, and
evidence level.

The machine-readable version 1 declarations are in
`controller/media_contracts.py` (`repository_baseline_contracts`). They contain
repository evidence only; deployment and client qualification must be added
from their own reports rather than inferred from adapter code.

## Capability vocabulary

| Capability | Meaning |
|---|---|
| `search` | Find provider items from a query under a declared principal and scope. |
| `resolve_item` | Resolve a provider reference to a specific item or edition. |
| `read_catalog` | Read item metadata and library membership. |
| `read_availability` | Observe whether a provider can serve an item to a principal now. |
| `request` | Submit an acquisition request; acceptance is not import or playability. |
| `read_job` | Observe provider-side request, download, or import state. |
| `play` | Ask a provider or receiver to start a selected item. |
| `control` | Pause, seek, stop, or otherwise control a session. |
| `observe_session` | Read session or progress state, with its source and freshness. |
| `deep_link` | Return a provider-owned link without claiming stream access. |
| `launch` | Launch an app or link on a receiver; launch evidence is not playback evidence. |
| `record` | Capture or record a declared input under a scoped grant. |
| `transcode` | Materialize a declared format transform with output evidence. |

Capability state is one of `supported`, `limited`, `delegated`,
`unintegrated`, or `unsupported`. The state applies to an operation and profile,
not to a provider in general. Credentials are scoped independently from
capability declarations. Each observed result should carry provider, operation,
principal/scope, timestamp, freshness, and whether it is reported, observed,
measured, or inferred.

## Current repository evidence

| Provider or category | Repository implementation and evidence | Current operation states | Principal and state authority | Gaps before qualification |
|---|---|---|---|---|
| Jellyfin | `controller/media_router.py`, `controller/voice_jellyfin.py`; deployed playback described in [mesh coverage](home-assistant-mesh-coverage.md#jellyfin-playback-on-an-ozma-virtual-display) | `search` supported; `read_catalog` limited to interactive search; `read_availability` limited; `play` delegated through provider stream plus configured receiver; `observe_session` limited to Kodi/player readback | API key, optionally Jellyfin user ID; Jellyfin owns catalog, entitlement, and playback info | No durable unified index, full/incremental ingestion cursor, sync deletion semantics, or general session store is evidenced here. Test evidence and deployment evidence must remain distinct. |
| Seerr | `controller/voice_seerr.py`, `controller/voice_terminal.py`; deployed request flow described in [mesh coverage](home-assistant-mesh-coverage.md#request-a-missing-movie-through-seerr) | `search` supported for exact movie title/year; `request` supported after confirmation and duplicate check; `read_job` limited to request feed/status | API key plus configured Seerr user ID; Seerr owns request and approval state | Movie-only; no season/Sonarr workflow. Lost POST reply is reported unknown and needs reconciliation against authoritative request history before another effect. |
| Radarr | `controller/voice_seerr.py:download_status` | `read_job` limited to bounded queue observation | API key; Radarr owns queue state | Optional evidence only. A missing queue row proves neither no download nor playable ETA. No request or download write operation. |
| Kodi | `controller/media_router.py` | `play` delegated; `control` limited; `observe_session` limited to active player/readback | JSON-RPC credentials; Kodi owns receiver/player state | Receiver selection is deployment-bound. Command acceptance, observed active player, and rendered playback need separate evidence. |
| Plex | `controller/integrations/media.py` | `read_catalog` unsupported in practice; `status` is a placeholder returning zero counts and `unknown` version | Token is accepted by constructor; no live API call is implemented | No search, ingestion, playback, capability discovery, or qualification. |
| Emby | No adapter found in repository search | `unintegrated` | None | Contract and auth scope not inventoried from a live instance. |
| YouTube / streaming services | No provider adapter found in repository search; generic bounded catalogue contract in `controller/voice_catalog.py` is deployment-provided | `search` limited through an external catalogue; `play` delegated; `deep_link` and `launch` unintegrated | Catalogue supplies offers and destination; playback provider owns stream/session | No official YouTube or streaming-service integration, deep-link/launch adapter, or playback observation evidence. |
| Tuner / capture workflow | No media tuner adapter or typed media workflow executor found in repository search | `record` unintegrated | None | Requires typed inputs/outputs, per-step permissions, durable jobs, cancellation, and provenance. |
| Music / audiobook server | No specialist media adapter found in repository search | `search`, `play`, `control`, and `observe_session` unintegrated for these provider types | None | Keep specialist semantics in provider-specific contracts; audiobook cross-device resume is not qualified. |
| FFmpeg / transform execution | `ozma-encode/src/ffmpeg.rs`; existing routing format model in `controller/routing/formats.py` | `transcode` limited to existing encode code paths; not registered as a generic discovered transform provider | Local executable/build and job runner | No shared transform capability graph, installed build discovery matrix, or source-to-receiver output verification evidence is established by this inventory. |

## Contract requirements for new adapters

An adapter declaration must identify:

1. A stable provider namespace and contract revision; provider item IDs remain
   opaque and do not become canonical work or edition IDs.
2. Each capability and operation profile, including whether it is native,
   limited, delegated, or unavailable.
3. Authentication principal and grant scope for catalog reads, requests,
   capture, derived assets, and playback separately.
4. The authoritative state source, update method (event, cursor, or polling),
   rate/latency constraints, and stale/unknown behavior.
5. Evidence returned by each effect: accepted, queued, imported, ready,
   launched, or observed playing are distinct outcomes.
6. Idempotency or reconciliation behavior after a timeout or lost response.
7. Explicit compatibility limitations for clients, media types, and operations.

This revision is an audit baseline. It does not satisfy the provider-backed
release gate: live deployment qualification, durable indexing, and the named
receiver scenarios remain outstanding. Update the rows as adapters are
implemented, and keep the evidence reference for each changed state.
