# Ozma Media Indexing and Fulfilment Plan
**Status:** Proposed plan
**Scope:** Evolve Ozma's media routing and provider integrations into a
provider-independent media application that can coexist with, interoperate
with, and eventually replace Jellyfin, Plex, and similar systems.

**Release gates:** Provider-backed fulfilment first; native server replacement
once Ozma-owned delivery, migration, and recovery are qualified. An
evidence-backed format and transformation model is foundational to Ozma-owned
delivery and processing. Delegated delivery can ship using the provider's
negotiation and observed receiver outcomes.

## First runtime acceptance work

Follow the [P4 and S3 checklist](alpha-integration-review.md#p4-and-s3-make-media-decisions-measurable)
for FFmpeg inventory compatibility, bounded scoped search and atomic catalog
publication. Keep a complete scan in one batch until the index can distinguish
an entire scan from its last page. Verify delegated receiver playback before
using the same evidence to prioritize native transforms.

## 1. Goal

Build an Ozma media application that finds, indexes, requests, prepares,
delivers, and plays media across personal libraries, streaming services,
broadcast sources, acquisition systems, and user-authored workflows.

Users should get value before replacing an existing media server. Ozma should
first connect to existing providers, unify discovery and fulfilment, and
coordinate playback. It should then offer compatibility APIs for existing
clients and progressively add native catalog, storage, delivery, transcoding,
and client capabilities.

Jellyfin is the first implementation and acceptance target because it is the
current deployment. Plex, Emby, Kodi, Audiobookshelf, Music Assistant,
Navidrome, broadcast sources, streaming services, and acquisition tools are
design inputs and provider targets. The shared model must not make Jellyfin's
identifiers or behavior canonical.

## 2. Product boundary

Media fulfilment is broader than playback. It connects a request to one or
more possible outcomes:

1. Find an existing item in a local or remote library.
2. Link to or launch a streaming provider's item.
3. Request acquisition and wait for import into a library.
4. Capture or record an input through a declared workflow, then index the
   resulting asset.
5. Prepare a compatible representation and deliver it to a receiver.
6. Report the evidence and remaining limitations of the outcome.

The graph also keeps libraries ready ahead of a request: it can maintain a
right-sized working set on a smaller always-on server and reclaim space by
producing verified, more efficient encodes where policy permits.

Ozma's graph coordinates identity, relationships, capabilities, access,
workflow dependencies, receivers, and evidence. Media bytes remain in files,
provider servers, capture systems, or object storage. The graph references
those assets and their routes; it is not itself a media byte store.

The media path must be planned as a graph of typed representations and
transform capabilities. Format discovery, quality constraints, conversion,
resource selection, and delivery are core graph operations. They must not be
bolted onto the end of item selection as a single opaque "transcode" step.

## 3. Design principles

- **Provider-independent identity.** Represent works, releases, editions,
  episodes, tracks, live programs, assets, and renditions independently of
  provider IDs. Retain every provider ID and the provenance of imported facts.
- **Do not erase provider differences.** Model provider-specific features as
  capabilities and extensions. Report unsupported or unknown behavior instead
  of implying parity.
- **Separate listing, asset, and playback.** A provider's catalog listing is
  not proof that Ozma can access its stream. An asset is not a playback
  session. A command being accepted is not proof that playback started.
- **Composable fulfilment.** Search, acquire, capture, transform, index,
  authorize, deliver, and observe are distinct operations that workflows may
  combine.
- **Formats and transforms are graph-native.** Every source, processing
  capability, transport, and receiver declares typed input/output formats and
  constraints. Planning can compose these at the requested graph aperture,
  from one conversion edge to a complete source-to-receiver or source-to-asset
  path.
- **Quality is multidimensional.** Bitrate is a resource and delivery
  constraint, not a complete measure of quality. Preserve and compare codec,
  profile, level, resolution, frame rate, bit depth, chroma, colorimetry, HDR
  metadata, audio tracks, subtitles, and measured or declared quality loss.
- **Execution engines are replaceable providers.** FFmpeg is the first broad
  transform backend, not the format model and not a mandatory dependency.
  Hardware engines and other tools register the same capabilities and
  evidence. The graph chooses an eligible execution path.
- **User-defined workflows are first-class.** Users may compose supported
  adapters, device inputs, and their own bounded operations into sources and
  fulfillment paths. Workflows declare inputs, outputs, capabilities,
  permissions, dependencies, and evidence.
- **Compatibility is qualified.** Track compatibility by API profile, client,
  operation, and version. A Jellyfin-shaped endpoint does not imply that every
  Jellyfin client feature works.
- **Durable state for durable work.** Catalog identity, request progress,
  acquisition and capture jobs, playback sessions, and workflow checkpoints
  must survive controller restart where their semantics require it.
- **Authority follows the resource.** Source access, recording, derived assets,
  sharing, and playback each have explicit principals and scopes. A workflow's
  technical ability to produce an output does not itself grant permission to
  expose that output.

## 4. Shared domain model

The initial schema should include these entities or equivalent typed records:

| Concept | Meaning |
|---|---|
| `Work` | Abstract creative work, such as a film, series, episode, album, book, or video. |
| `Release` / `Edition` | A particular cut, season/episode release, format, language, or publication version. |
| `ProviderItem` | A provider's own catalog record, with provider namespace, ID, raw reference, and sync cursor. |
| `Asset` | A concrete file, remote item, live source, recording, or generated representation. |
| `Rendition` | An available encoding or track set, with codec, resolution, bitrate, languages, subtitles, and constraints where known. |
| `LibraryView` | A named, scoped view of works or representations, with explicit, query-based, or composed membership. |
| `DeliveryOffer` | A provider's method for delivering one representation, with its own readiness, prerequisites, expected time to first usable bytes, and evidence. |
| `MediaFormat` | Typed representation details for container, video, audio, subtitles, captions, and metadata. Unknown properties remain unknown. |
| `TransformCapability` | A supported input-to-output conversion with preconditions, quality effects, resource needs, latency, and evidence. |
| `TransformInstance` | An executable graph participant, such as an FFmpeg build, hardware encoder, remuxer, or subtitle processor, exposing discovered capabilities. |
| `Source` | A library, streaming service, tuner, capture endpoint, filesystem, or workflow output. |
| `Availability` | Whether and how an item can be accessed by a principal at a time and location. |
| `StoragePlacement` | An observed copy of a specific asset revision or rendition at a storage location, with role (authoritative, replica, or evictable cache), actual bytes, integrity, freshness, and retention state. |
| `PlacementPolicy` | A desired per-location working set: library scope, selection grain, rendition and track constraints, freshness target, storage and transfer budgets, pins, and eviction rules. |
| `OptimizationPolicy` | A library-scoped rule for offline processing, with eligible inputs, target codec and device coverage, preservation and quality constraints, minimum savings, resource budget, and source-retention rules. |
| `Capability` | A declared operation such as search, deep-link, play, pause, record, transcode, subtitle selection, or session observation. |
| `FulfillmentRequest` | Durable media workflow state linked to the SDK intent/outcome, constraints, deadline, consent and continuation policy. |
| `FulfillmentJob` | Durable execution state for acquisition, capture, processing, import, or delivery. |
| `PlaybackSession` | Item and rendition selected, receiver, state, position, provider session, and observation evidence. |
| `PlaybackSequence` | A scoped ordered queue or saved playlist, with stable entry identities, revision, order policy, and viewer-specific cursor/checkpoint. |
| `Watchlist` | A durable, viewer-scoped list of works to revisit, including unavailable works. Adding an entry neither acquires media nor schedules playback. |
| `PlaybackPreference` | Edition and rendition preferences, including start-now/upgrade-when-ready behavior and an interruption allowance. |
| `Workflow` | A typed composition of source and processing operations with version, permissions and output contracts. |

Identity reconciliation must preserve ambiguity. Matching records by title
alone must not silently merge remakes, editions, episodes, or similarly named
videos. Every imported or inferred fact should retain source, timestamp,
confidence, and whether it was observed, reported, or derived.

### 4.1 Media format and quality model

The existing routing format model is a starting point, not a sufficient media
compatibility contract. Its video shape includes codec, resolution, frame rate,
color-space string, bit depth, a boolean HDR flag, chroma subsampling, bitrate,
profile, and level. Media planning needs explicit, independently known fields
for at least:

- **Container and delivery:** container, stream protocol, segmentation,
  encryption/DRM state when observable, seeking and live-window properties.
- **Video coding:** codec, profile, level, tier, pixel format, dimensions,
  frame rate, chroma subsampling, bit depth, interlace and frame-rate mode.
- **Color and HDR:** color primaries, transfer function, matrix coefficients,
  range, mastering-display and content-light metadata, HDR10+, HLG, and Dolby
  Vision profile/compatibility/base-layer facts when probeable. Do not reduce
  these distinctions to `hdr: true` or infer valid HDR from tags alone.
- **Audio:** codec/profile, sample rate, channel layout, bit depth, bitrate,
  language, role, loudness metadata, and passthrough/decoder support.
- **Text and timed data:** subtitle/caption codec, language, forced/SDH role,
  image versus text subtitles, and whether a receiver can render or must burn
  them in.
- **Quality and cost:** source and output quality evidence, expected losses,
  bitrate/bandwidth, decode/encode capacity, memory, startup latency, power,
  and concurrent-session capacity.

Distinguish declared, probed, measured, and inferred values and their
confidence/freshness. Unknown bitrate or color metadata must not be treated as
a known constraint-satisfying value. Quality decisions should use explicit
hard constraints and ranked preferences, with a loss budget or Pareto set for
tradeoffs such as HDR retention versus resolution, bitrate, startup time, or
device support.

The graph should support planning at different apertures over the same facts:
selecting a source rendition; negotiating one transform; evaluating a live
source-to-receiver path; choosing an offline derived rendition; or satisfying
the playback constraints of a compatibility client. An aperture limits which
participants and facts are considered by that planning query; it must not
silently change format semantics. Keep this planning subgraph distinct from
the SDK's limiting aperture, which bounds what a relationship may perceive,
disclose, authorize, guarantee, and execute. A broader local graph view cannot
widen the caller's SDK aperture.

### 4.2 Transform graph and execution providers

There is a concrete gap between the format-system draft and the current
planner: the draft describes converter insertion, while
`controller/routing/router.py` currently reports zero conversion hops and says
converters are not modeled. `VideoFormat` version 2 now serializes distinct
color and HDR fields and preserves unknown HDR state; negotiation ranges and
transform execution still do not reason over those fields. Video and audio
properties now carry basis, source, confidence, and freshness timestamps; a
shared helper classifies evidence as unknown, fresh, or stale. Hard-constraint
checks on concrete transform targets now reject unknown or stale evidence.
The general routing `ConstraintChecker` does not yet consume concrete media
facts, and subtitle evidence remains open.
Phase 0 and Phase 1 close this remaining model/runtime gap before relying on
format negotiation for media fulfillment.

An initial exact-format chain planner is available in
`controller/routing/transforms.py`. It composes deterministic paths from
verified provider pairs and enforces hop and quality-loss budgets. The router
does not yet consume these plans. `controller/routing/ffmpeg_provider.py`
inventories the exact selected build, codec wrappers, and filters; listings
remain discovery evidence and do not become verified transforms. The executor
bounds each step to a fingerprint of the version, build configuration, and
encoder/decoder/filter tables, checks that the selected encoder is listed,
materializes verified remux/video/audio encode steps, then probes and checks
each output. A fixture-based video verifier now checks the declared source,
encodes with that selected build, probes the target, and checks container and
audio/subtitle continuity before producing a verified capability. Its caller
supplies loss and latency estimates; it does not measure perceptual quality or
qualify a broad source matrix. Measured quality, tone mapping, subtitle
rendering, and hardware path selection remain open. Phase 1 acceptance remains
open until the router integration and those capabilities are qualified. The initial
quality-loss budget is normalized from 0 (no loss) to 1 (complete loss),
pending calibration against measured media-quality metrics.

Model decode, encode, remux, scale, frame-rate conversion, color conversion,
HDR-to-HDR conversion, tone mapping, audio downmix/resample, subtitle
rendering, and packaging as explicit transforms with typed input and output
ports. A transform declares preservation and loss behavior, required metadata,
supported formats, resource requirements, latency/capacity estimates, and
verification evidence. A plan may compose multiple transforms and transports,
then compare feasible paths deterministically against user constraints.

FFmpeg is the initial wide-coverage execution provider. Its installed version,
build configuration, codecs, filters, hardware accelerators, devices, and
runtime health should be discovered and projected into the graph. The planner
selects an FFmpeg operation only when that concrete build can execute the
declared transform. Other engines—including hardware APIs or specialized
tools—can register equivalent capabilities. A generic graph plan must not
depend on FFmpeg command-line details.

Execution and planning share the same transform description, but remain
separate stages: the graph plans and admits a transform chain; an executor
materializes it, observes its output, and reports actual format and quality
evidence. A successful process exit is not sufficient proof that color tags,
HDR metadata, audio layout, or the requested quality survived.

### 4.3 Library placement and offline optimization

**Keep the right data at each location.** Define placement as continuously
reconciled desired state, not a playback-time cache fill. For example, keep a
permitted work-grain catalog on the always-on server, preserve edition and
rendition identities in the index, and put playable bytes there for new
releases, next unwatched episodes, and pinned titles. Select TV at episode
grain so a policy can keep the latest two episodes without copying the whole
series; materialize each selection at rendition grain (for example, up to
1080p with the required audio and subtitle tracks). Catalog grain, placement
grain, and video resolution are independent settings. Define what “latest”
means per rule (release date, newly imported, or latest verified source
revision). Set separate targets for discovering a source change and making
its rendition playable at the destination. Measure discovery lag from the
source change when its time is known, and playable lag from discovery to
verified destination readiness. Catalog refresh and byte replication have
independent grants and observed freshness.

On provider changes and periodic reconciliation, compare the desired set with
verified inventories. Account for actual bytes, estimated output and temporary
space, free-space headroom, and transfer bandwidth. Explain why each copy is
kept, queued, deferred, stale, or evicted. Prefer an existing eligible rendition
over producing one; otherwise plan an offline transform and transfer, choosing
where to execute based on storage, compute, and network costs. A scheduled
sync may wake the bulk store only if policy permits it, within its allowed
window. When the store is offline or a scan is incomplete, show the last
verified revision and check time, known lag or unknown source freshness, and
the next eligible refresh. Report missed targets and wake failures; do not
reset the freshness clock or count an unreachable source as current. Keep
usable copies within their grants; incomplete evidence is not a deletion.

Copy or encode into staging, verify the source revision, integrity and output
contract, then publish the new placement and offer. Make interrupted jobs
restart-safe and deduplicate by source revision, policy target and destination.
Retain the last verified usable copy until its successor is published when
policy and capacity allow; reserve space in advance and evict eligible cache
copies first. Protect pins, active playback, and authoritative originals.
If the budget cannot accommodate a safe update, report the blocked placement.
Revocation or expiry withdraws access independently of refresh and cleanup.

**Reduce library size with offline jobs.** Offer a [Tdarr-style](https://docs.tdarr.io/docs/welcome/what)
scan, policy, queue and worker flow using the same transform graph as playback.
Identify candidates by measured size and format, then plan a compatible remux
or re-encode (for example, H.264 to HEVC or AV1 where the target clients can
decode it). Prefer stream copy for tracks that meet policy; preserve edition,
duration, chapters, required audio and subtitles, and usable HDR unless policy
explicitly allows a change. Compare output bytes with the original, verify
playability and the policy's quality floor, and discard results that miss the
minimum savings or fail verification. Skip already-compliant assets and avoid
re-encoding an existing derivative when an eligible original is available.

Dry-run plans show candidate counts, estimated savings, affected clients and
expected resource use. Queue durable, cancellable jobs under storage, worker,
compute, and schedule limits, with interactive playback given priority. Default
to retaining the original and publishing a derived rendition; report that as
rendition savings, not reclaimed library space. Reclaiming source space needs
an explicit replacement policy and recorded exclusive Ozma write ownership
of the source file. Importing, indexing or adopting a path in place does not
transfer ownership. Shared paths and files needed to roll back a migration
are ineligible for retirement. Record an explicit operator handover after the
rollback window closes and verify the source is no longer needed by another
library or active session before making it eligible. For external libraries,
qualify imports into explicitly managed destinations; leave original retirement
to the owning provider.

Publish and verify the replacement in the serving catalog before retiring
the original. Restore the recovery copy to staging and verify its integrity
and expected media identity before reclaiming the original's space. Persist
publication, catalog verification, recovery verification, and retirement as
separate checkpoints. After interruption, reconcile actual files and catalog
state before proceeding; if publication or recovery cannot be verified, keep
the original. Record the location and retention of the recovery copy for
rollback.

## 5. Provider and workflow categories

Implement adapters against capability contracts rather than one universal
provider interface. The release matrix below sets which operations Ozma owns,
delegates, or defers; inclusion here does not imply first-release support.

### 5.1 Library and media servers

Jellyfin first, then Plex and Emby. Import catalog metadata, library
membership, user-scoped availability, playback state, and provider IDs where
the provider exposes them. Support rescan, change feeds or polling, deletion,
and stale-state handling. Kodi is both a possible library source and a
receiver/control endpoint.

### 5.2 Streaming services

Support official APIs and documented integrations when available. Also model
limited and unintegrated services, where Ozma may only search public metadata,
open a deep link, or launch an installed provider application or browser.
Declare per-provider capabilities such as `search`, `resolve_item`,
`deep_link`, `launch`, `control`, `observe_session`, and `select_rendition`.
Do not claim playback state or stream access when the provider path does not
expose it.

An example request such as “watch the latest Colin Furze YouTube video on the
TV” should resolve a channel and latest item, select a compatible YouTube app
or browser on the TV, and report whether Ozma confirmed only launch or actual
playback.

### 5.3 Acquisition and request systems

Integrate request and acquisition tools such as Seerr/Ombi and Radarr/Sonarr
as separate providers. Track request acceptance, approval, queue state,
download, import, library availability, and playback readiness as distinct
evidence. An estimated download completion is not an estimated playable time.
Require confirmation and policy checks where configured; make retries
idempotent and avoid duplicate requests.

### 5.4 Metadata, subtitles, and enrichment

Treat metadata, artwork, subtitle, and identification sources as enrichment
providers. Keep provenance and conflicts. Metadata enrichment must not change
the identity or access policy of an asset without an explicit reconciliation
rule.

### 5.5 Broadcast, capture, and user-authored workflows

Represent live broadcast sources, tuners, capture devices, and workflow
outputs. A user-authored workflow may compose steps such as:

```text
provider app or tuner
  → capture or record
  → optional transcode / remux / subtitle processing
  → identify and index resulting asset
  → apply asset access policy
  → serve or play on selected receivers
```

Netflix and free-to-air are different source types, but both can be represented
through declared capabilities and device/provider bindings. The design must
not assume every app exposes a capturable stream. A workflow records which
capture path it uses, which output it creates, and what evidence it has. Ozma
must apply the operator's source and redistribution policy to workflow inputs
and outputs; access to a source does not automatically authorize sharing a
recording.

Workflow steps should have typed inputs and outputs, bounded permissions,
versioned definitions, resource requirements, cancellation behavior, durable
checkpoints, and observable outcomes. Arbitrary scripts must not receive
ambient access to provider credentials or unrelated graph resources.

### 5.6 Media-type specialists

Include music, audiobooks, and podcasts without forcing their semantics into a
movie/series schema. Use shared identity, provider, request, access, and
session primitives with media-type-specific metadata and operations.

## 6. Fulfilment lifecycle

Resolve the request, evaluate eligible offers, and admit a plan before
dispatching effects. Persist independent state and evidence for each participant:

| Participant | State and completion rules |
|---|---|
| Viewing intent | Pending, admitted, satisfied, cancelled, expired, or failed. A request to play is satisfied by observed playback; a request to open an app is satisfied by confirmed launch. An expired viewing intent does not cancel an approved acquisition. |
| Acquisition or capture job | Approval, dispatch, queue, execution, import, and failure/cancellation are distinct milestones. A request to submit is satisfied by confirmed provider acceptance; a request to obtain media is satisfied by verified import or recording output. Neither establishes playability. |
| Delivery offer | Ready, activatable, starting, unavailable, or unknown, with grant, freshness, prerequisites, and scope. An imported item is playable only when there is an eligible usable offer. |
| Playback session | Launch accepted, delivery observed, playback observed, and ended are distinct facts; report unknown where observation is absent. Track upgrade preparation independently so an outstanding upgrade does not undo observed playback. |

Derive user-facing status from these facts rather than advancing every request
through one sequence. A delegated launch may have no observable delivery or
playback. Report the confirmed launch and the unknown playback outcome. Cancel
the viewing continuation separately from any provider-side request.

The plan should return selected item and edition, source, receiver, chosen
operation, permission decision, expected wait class, evidence freshness, and
residual limitations. Before dispatch, persist the effect identity, target,
principal, and idempotency key or provider correlation data. After a lost reply,
reconcile with provider request history, job status, or receiver readback before
retrying or switching routes. Retry only with an effective idempotency guarantee
or evidence that the effect did not occur; otherwise keep it `unknown` and
surface the limitation.
User intent such as “now” or “when available” determines whether a pending
request remains authorized to continue after the immediate interaction ends.

Availability belongs to each delivery offer and is time-dependent. A source
that is currently powered off but can be started is not the same as a missing
source; record its expected startup time, evidence, and confidence. Cache
placement is a planning decision across storage capacity, requested quality,
access scope, recency, popularity, and the cost of waiting for a source to
become ready. A cache policy or candidate placement does not prove residency:
the cached offer becomes `ready` only on fresh evidence. Caching a rendition is
a fulfillment job with its own progress, space reservation, freshness,
retention, and eviction policy. Catalog retention and media-byte caching have
separate grants. An offline cache is usable only within the applicable offline
disclosure and playback grants; expiry or revocation withdraws that offer.

For a preferred higher-quality offer that takes time to activate, a user may
choose to start an eligible lower-quality rendition now and upgrade when the
preferred offer is ready. Bind upgrade preparation to the playback session,
edition, current seek generation, tracks, and maximum interruption. Recheck
authority and alignment at handoff; otherwise keep the current rendition if it
remains permitted and usable.

## 7. API surfaces

Expose the same underlying contracts through multiple surfaces:

- **Ozma Media API:** canonical catalog, availability, search, requests,
  workflows, jobs, sessions, capabilities, and explanations.
- **Provider adapters:** scoped APIs to import state, request work, control
  playback, and report evidence.
- **Compatibility facades:** Jellyfin first; Plex and other client profiles
  selected by demand and feasible contracts. Document compatibility per
  operation and client.
- **User-facing application:** browse, search, request, resolve ambiguity,
  inspect fulfillment progress, manage sources/workflows, and continue
  playback.
- **Storage administration:** inspect actual and desired placement, byte usage,
  lag, job backlog and blockers; preview placement and optimization changes;
  approve source replacement under the library's policy and inspect verified
  savings and rollback state.
- **Graph integration:** project media entities and typed relationships into
  Ozma's graph so media decisions can use location, receiver, identity,
  permissions, availability, and capacity.

Keep streaming bytes and high-volume media metadata out of generic graph
endpoints. Use purpose-built stores and APIs with graph references where the
volume or query shape requires it.

## 8. Delivery phases

Phases 0–1 are the native format and execution track. Phases 2–5 can proceed
in parallel using provider-reported capabilities and delegated delivery. A
provider-backed path must report gaps in stream and format evidence and must
not advertise native conversion or guarantee the provider's output.

**Provider-backed fulfilment release gate:** On one deployed Jellyfin server,
one Seerr instance, and one named receiver, qualify scoped discovery and existing
item playback; confirm a missing-movie request; survive a restart during the
availability watch; reconcile a lost request reply without submitting a
duplicate; and observe playback after import with valid continuation authority.
Keep Radarr status optional and report its evidence separately from readiness.
Exercise an expired viewing intent that leaves the acquisition outstanding, and
a receiver that returns only launch evidence. Phases 3–5 deliver the applicable
parts of this gate; native encoding, byte caching, app launch for other providers,
and protocol emulation are not prerequisites.

**Native server replacement release gate:** Complete the native delivery,
client qualification, migration, restore, and media placement and optimization
criteria in Phases 7–8 for the first household profile. Publish the exact
supported client and media matrix and document capabilities still delegated or
deferred. Cross-offer rendition handoff is optional for this gate;
adaptive bitrate within HLS is required. Phases 0–1 are prerequisites for
Ozma-owned processing and delivery.

### Release scope compared with existing systems

| User job and baseline | Provider-backed release | First native replacement release |
|---|---|---|
| Cross-source discovery and saved intent ([Plex Discover/Universal Watchlist](https://support.plex.tv/articles/universal-watchlist/)) | Search scoped offers. Qualify an Ozma-owned watchlist in the cross-provider follow-on: save an unavailable work, rediscover it when an offer appears, and require a separate action to request or play it. | Keep the same watchlist across migration, independently of playback queues and history. |
| Acquisition ([Seerr](https://docs.seerr.dev/)) | Delegate movie requests and approvals to Seerr. Read optional Radarr evidence. Individual season requests via Seerr/Sonarr are a follow-on with distinct season identity, deduplication, and partial-import tests. | Continue delegation; no native downloader requirement. |
| Library management and recovery ([Jellyfin libraries](https://jellyfin.org/docs/general/server/libraries/), [Jellyfin backup/restore](https://jellyfin.org/docs/general/administration/backup-and-restore/), [Kodi NFO metadata](https://kodi.wiki/view/Video_library)) | Read provider libraries, metadata, and scoped progress; retain provenance. | Own first-profile movie and series libraries, metadata edits, progress, permissions, migration, and backup/restore. |
| Media size and location management ([Tdarr](https://docs.tdarr.io/docs/welcome/what) for offline optimization) | In the placement follow-on, maintain a scoped catalog and a bounded working set of existing eligible renditions on the always-on server. | Keep the working set fresh even when an encode is needed. Qualify queue-based offline optimization and explicit, recoverable source replacement for Ozma-owned libraries. |
| Live TV/DVR ([Jellyfin Live Broadcast](https://jellyfin.org/docs/general/server/live-tv/)) | Delegate to an existing server where supported. | Separate broadcast release: own one tuner, EPG/channel mapping, one-off recording and conflict handling. Defer series recording and live timeshift; document retention for recordings. |
| Specialist audio ([Music Assistant](https://www.music-assistant.io/), [Audiobookshelf](https://github.com/advplyr/audiobookshelf)) | Delegate through declared capabilities. Qualify audiobook resume across two devices in the receiver follow-on. | Keep specialist delivery delegated. Use server-side queue transfer as the music benchmark and episode subscriptions/downloads as the podcast benchmark for later profiles. |
| Away-from-home and offline viewing ([Plex Remote Access](https://support.plex.tv/articles/200289506-remote-access/), [Plex Downloads](https://support.plex.tv/articles/downloads-overview/)) | Delegate to provider apps where offered. | First profile is LAN-only; defer Ozma remote access and client downloads. Server cache residency does not imply either. |

### Phase 0 — Format, quality, and transform inventory

Audit `docs/routing/formats.md`, the current format negotiation code, plugin
contracts, existing FFmpeg/HLS paths, and the HDR-to-HDR conversion work in
`~/code/setup/docs/hosts/kodilounge.md`. Build a format and transform matrix
covering codec/container, resolution/frame rate, chroma/bit depth, color/HDR,
audio, subtitles, quality effects, hardware requirements, and evidence level.
Identify model/runtime gaps before qualifying native processing and delivery.
Provider-backed catalog expansion does not depend on this inventory.

The current format model now has versioned video/audio shapes, property-level
evidence freshness, and a composed media presentation with independent audio
and subtitle tracks. A bounded local `ffprobe` adapter supplies observed facts
and source-revision evidence. This does not qualify transform output: freshness
enforcement in graph negotiation and the required source × transform × receiver
matrix remain outstanding.

**Acceptance:** versioned media-format and transform contracts; a source ×
transform × receiver support matrix; explicit known/unknown/probed/measured
states; representative direct-play, remux, codec transcode, HDR10 preservation,
Dolby Vision Profile 5 to HDR10, HDR-to-SDR tone-map, audio conversion, and
subtitle cases. Each matrix cell names evidence and limitations.

### Phase 1 — Executable transform graph

Extend graph planning so conversion is represented by actual transform
participants rather than counting codec changes as an estimated cost. Add a
generic transform-provider contract and an FFmpeg provider that discovers the
specific installed build and exposes only verified operations. Include
hardware decode/filter/encode paths and software alternatives as separate
capabilities. Keep execution backends replaceable.

**Acceptance:** deterministic plans for passthrough, remux, transcode, color
conversion, tone mapping, and audio/subtitle transforms; reject impossible or
under-specified paths; account for quality loss, bandwidth, capacity, and
latency; execute selected plans and probe outputs to verify negotiated fields.
Show that a qualified transform has consistent format and loss semantics in a
local-link query and a full source-to-receiver query. The full query may choose a
different eligible chain when downstream constraints change the best path.
Exercise this separately from SDK disclosure and execution apertures. For the
Dolby Vision Profile 5 case, publish a repo-accessible fixture or reproducible
source description, tool/build settings, reference comparison and tolerances,
and target display result. Verify output metadata, decoded colour against the
reference, and playback on the named display.

### Phase 2 — Provider contract and capability inventory

Inventory existing Ozma media code and choose representative contracts from
Jellyfin, Plex/Emby, Kodi, Seerr/Ombi, Radarr/Sonarr, YouTube, one streaming
provider with limited control, a tuner/capture source, and an audio or
audiobook server. Record each operation, identity, auth scope, state source,
rate/latency behavior, and compatibility limitation.

**Acceptance:** versioned domain model and capability vocabulary; provider
matrix distinguishes supported, limited, unintegrated, delegated, and
unsupported operations; no implicit provider-specific identity assumptions.
The current repository audit is tracked in
[Media Provider Contract Inventory](media-provider-contract-inventory.md);
its baseline explicitly distinguishes implemented operations from deployment
qualification and placeholders.
Version 1 machine declarations live in `controller/media_contracts.py`; they
are repository evidence only and do not satisfy live qualification.

### Phase 3 — Durable unified index and Jellyfin ingestion

Build provider-independent records and a durable sync/job store. Import one
Jellyfin server's scoped catalog, user availability, playback progress, and
provider IDs. Reconcile updates and removals while retaining provenance and
stale/unknown state. Link catalog items to actual assets only when evidence
supports that relation.

**Acceptance:** repeatable full and incremental sync; duplicate and ambiguous
title fixtures; user-scoped visibility; provider outage and credential
revocation; deletion and stale-data handling; no writes to Jellyfin during
read-only indexing. Seed the two-centre scenario with an always-on 720p offer
on a small store and an activatable 2160p offer on a bulk store with estimated
300-second startup. Preserve both offers, their rendition differences,
evidence, and grants. Searching or reading the index must not wake the bulk
store, assert a guaranteed activation time, or disclose an out-of-scope copy.

`controller/media_index.py` now supplies a durable SQLite observation store
with provider-namespaced item identities, exact principal-scope queries,
provenance fields, transactional updates, and stale marking only after a
completed full scan. Provider outages and revoked credentials update sync
status without deleting records or refreshing source observations. This is the
storage foundation only: a Jellyfin full/incremental API adapter, durable
acquisition and playback jobs, ambiguity-resolution workflow, and the
two-centre readiness/placement model remain unimplemented.
`controller/jellyfin_catalog.py` adds a bounded, viewer-scoped, read-only
Jellyfin paged full-snapshot adapter. It commits only after all pages succeed,
rejects changed page totals and malformed pages, and records unavailable or revoked
credentials without replacing the last catalog. It requests the viewer's
`UserData` progress together with catalog identity. The adapter deliberately does
not claim incremental sync: Jellyfin change tracking and durable job state are
still required for the acceptance gate.

### Phase 4 — Cross-provider discovery and request fulfilment

Add source ranking, edition disambiguation, time-aware availability, and
provider capability reporting. Reuse the existing Seerr request and Jellyfin
watch workflow, and optional Radarr observations. Make requests durable,
confirm consequential actions, deduplicate retries, track transitions through
import, and offer continuation when media becomes available. Each acquisition
adapter is independently scoped; add Sonarr and season requests in a follow-on.
After basic fulfilment, add a watchlist and qualify source activation and cache
placement wherever real wake, copy, grant, and residency evidence is exposed.
For the first working-set profile, copy existing eligible renditions from the
bulk centre to a dedicated managed media root on the smaller centre's Jellyfin
instance. Stage the copy outside the scanned root, verify its bytes and source
revision, then move it into the root and request or observe a library scan.
Record residency after the copy is verified. Mark the offer playable only
after destination readback confirms the intended edition and rendition and
the destination can serve it under the intended viewer's grant. Report
transcode-dependent entries as pending optimization until an eligible execution
path is available.

**Acceptance:** available elsewhere, unavailable everywhere, duplicate
request, delayed import, rejected request, stale queue, lost reply, canceled
continuation, and user-isolated request cases. Status language distinguishes
accepted, queued, imported, playable, and unknown. In the cache and activation
follow-on, select the ready 720p offer when it satisfies the request and the
delayed 2160p offer when required or preferred enough to wait. Admit wake only
for an authorized operation, observe actual readiness, and fall back on wake
failure where another eligible offer exists. Verify placement within capacity,
eviction, and withdrawal on grant expiry. A fresh, authorized and compatible
cache hit removes the boot dependency; a placement plan does not.

**Working-set acceptance:** Configure the small centre to keep a scoped
work-grain catalog, pinned movies, and the latest two episodes of a selected
series up to 1080p with required tracks. Import a new episode on the bulk
centre and replace an existing source revision. For the qualification fixture,
allow one nightly wake and use separate targets: discover changes within 15
minutes of the next successful wake and serve the verified destination copy
within 60 minutes of discovery. Also record end-to-end change-to-playable lag
when the source timestamp is known. Confirm playback from the smaller server
as the intended viewer and denial for an unauthorized viewer. Delay or fail
destination indexing to verify that a resident copy is not advertised as a
playable offer. Verify no unrelated episodes or 2160p copies are placed and
that overlapping editions remain distinct. Import just before shutdown, after
the last completed small-centre sync, and miss the next scheduled wake: show the last
verified revision, unknown freshness if the change is not visible, the
missed refresh and the next eligible wake; verify catch-up without an
out-of-window wake. Exercise an interrupted copy, an update too large for the
budget, policy-driven eviction, and a revoked grant. Verify the graph does not
evict pins or treat an incomplete scan as a deletion.

### Phase 5 — Receiver selection and streaming-provider launch

Use graph context to select a receiver and a provider playback method. Start
with Jellyfin/Kodi and local display paths. Add deep-link/app launch for a
streaming provider as a follow-on. Track launch confirmation separately from
playback state.

**Acceptance:** resolve a request across multiple sources; choose among
receivers using declared capabilities and user policy; handle unavailable app,
unsupported control, ambiguous item, and lost command reply; expose the exact
confidence/evidence level to clients.

**Receiver follow-on:** With Kodi on the target LAN display as the first
qualification target, exercise the SDK's start-now/upgrade-when-ready scenario
after Phase 4 can activate the 2160p offer. Start 720p, upgrade the same edition
at the current presentation position with the selected tracks and within the
fixture's 500 ms interruption allowance, and verify output playback. A seek
invalidates preparation for the old position; an expired grant withdraws that
offer; a wake or handoff failure keeps the current playback if still permitted
and usable. If the receiver cannot meet the interruption or observation
contract, leave upgrade unsupported on that route. Native replacement may
ship without cross-offer handoff; Phase 8 can qualify it separately on an
Ozma-owned client. Separately, qualify delegated audiobook resume:
advance on one device, continue on another for the same viewer, and verify that
another viewer's progress is unaffected.

### Phase 6 — User-authored capture and media workflows

Introduce a typed workflow definition and execution boundary. Support a
free-to-air tuner/recording path and an operator-defined capture workflow
through explicitly bound devices or providers. Add processing, indexing,
access policy and serving as separate steps. Keep credentials and device
bindings scoped to individual steps.

**Acceptance:** workflow validation, least-authority execution, resumable job,
resource exhaustion, cancellation, unavailable input, partial processing,
output indexing, authorization denial, and explicit provenance from source to
derived asset. Verify that an output's sharing policy is independently
evaluated.

**Broadcast profile:** Qualify one tuner and guide source, channel mapping, a
scheduled one-off recording, and overlapping requests with a single tuner.
Make conflict handling, recording visibility and retention observable. Test an
EPG update, missed recording, and expiration. Use the SDK's live clock model
for tune-in; series rules and live timeshift are later profiles.

### Phase 7 — Jellyfin client compatibility facade

Expose a bounded Jellyfin-compatible API profile over the unified model and
fulfilment engine. The first qualification target is
[Jellyfin Media Player 1.12.0](https://github.com/jellyfin/jellyfin-media-player/releases/tag/v1.12.0)
on Linux (Ubuntu 24.04), configured by entering the Ozma server URL on the LAN.
Automatic discovery is outside this profile. Pin the exact client build and OS
in the qualification report, and qualify newer clients separately.
Add Plex-compatible profiles only after equivalent client and operation
matrices are agreed. Maintain native Ozma APIs as the richer interface.

**Acceptance:** use the real client to qualify manual setup, login and token
revocation, libraries, search, item details, artwork and stream URLs, playback
info and device-profile negotiation, direct play/transcode selection,
sessions, progress, subtitles, and errors. Verify stable client-visible IDs
across rescan and credential rotation. For provider-backed libraries, the
provider remains the authority for progress; write back only under the
viewer's scoped identity where supported and declare read-only progress
otherwise. For native libraries, Ozma owns progress. Qualify each backend
separately: run the provider-backed profile in Phase 7 and rerun the client
matrix against Ozma-owned assets in Phase 8. Publish the tested client and
server versions, operation results, and unsupported capabilities.

### Phase 8 — Native media delivery and application

Implement Ozma-owned library management, asset storage integrations, direct
delivery, remux/transcode, subtitle/audio selection, playback sessions,
administration, and native clients. Preserve external provider adapters and
compatibility facades. Move capability by capability; do not require existing
users to migrate all media or clients at once.

**First household profile:** One Jellyfin household migrating movie and series
libraries on the LAN, with multiple local viewers and existing media files.
Qualify current Chromium on Linux for the native web client and the Phase 7
client for compatibility; record exact builds and the supported format matrix.
Remote streaming, client downloads, native specialist audio, and native DVR
are outside this replacement profile.

**Native delivery acceptance:** Support authenticated HTTP byte-range delivery
for compatible files and segmented HLS VOD with an adaptive ladder for the
qualified Chromium profile. Publish the container, codec, audio, subtitle,
and HDR combinations per client, using [Jellyfin's playback modes](https://jellyfin.org/docs/general/post-install/transcoding/)
and the [Apple HLS authoring specification](https://developer.apple.com/documentation/http-live-streaming/hls-authoring-specification-for-apple-devices)
as comparison points. Exercise direct play, remux, audio-only conversion,
full video transcode, alternate audio, text subtitle rendering, and image
subtitle burn-in as distinct paths. Test byte-range seek and segmented seek,
bandwidth-triggered rendition change, A/V and subtitle alignment, disconnect
and resume, controller restart, and grant expiry during active delivery.
Check authorization on new range, manifest, segment and track requests; bound
and publish how much already-buffered playback can continue after expiry.
Measure time to first rendered frame, time from seek to correct presentation,
and playback interruption against published targets and a reproducible LAN
fixture with named hardware, client build, media set, load, and sample count.
Initial qualification targets on that fixture: p95 startup within 2 s for
direct play and 5 s for HLS transcode, p95 seek within 2 s, and at most 500 ms
interruption when qualifying the explicit edition-aligned continuity handoff
from Phase 5. Qualify that handoff separately from adaptive bitrate switching
within a single HLS presentation.

**Migration and operations acceptance:** Dry-run and repeat an import from
Jellyfin, adopting files in place without modifying the source. Reconcile
multiple media roots and carry over supported movie and series metadata,
editions, artwork, collections, per-viewer watched/resume state, and library
grants. Mark adopted paths shared and ineligible for source retirement until
exclusive ownership is verified under [§4.3](#43-library-placement-and-offline-optimization).
Map each viewer explicitly to an Ozma account without copying provider
credentials, and report unmapped identities, permissions, and metadata before
cutover. Verify a file move and rescan preserve item IDs and progress, and a
rescan preserves manual metadata corrections. Back up the catalog, mappings,
local edits, playback history, grants, and durable job state; document how
operators protect the media and recover or reauthorize credentials separately.
Restore to a clean instance; verify the migrated library, viewer isolation,
state recovery, and playback of the adopted files. Rehearse reverting clients
to the original Jellyfin server without modifying that library, and explain
how progress recorded after cutover is handled. Report native operation
independently of provider delegation.

**Placement and optimization acceptance:** Extend the Phase 4 fixture with a
new episode that has no eligible small-centre rendition. Produce and place a
verified encode within the policy's freshness and storage budgets; confirm
playback while the bulk centre is asleep. Qualify one optimization profile:
1080p SDR H.264/AAC MP4 to AV1/AAC MP4, copying audio and preserving required
tracks and chapters. For each published result require at least 25%
smaller total file size and mean VMAF of at least 95 against the decoded source; pin the
VMAF model, tool versions and comparison settings. Require direct play without
server conversion on Jellyfin Media Player 1.12.0 on Ubuntu 24.04 and the
exact Chromium build pinned in the native qualification report. Verify the
same startup and seek targets as the direct-play baseline on the test LAN.

Run a batch with a compatible candidate, an already-efficient file, an encode
that saves too little, and a candidate whose output drops a required track or
fails the quality floor. Verify only conforming results are published and
rerunning does not create another encode. Interrupt a job and exhaust staging
space without exposing partial output or affecting active playback. Attempt
retirement of a shared migration path and verify denial. On an Ozma-owned
path, interrupt after output publication and after reindex but before
retirement; verify recovery either safely completes the qualified replacement
or retains the original. Then restore the retired original from the verified
recovery copy. Measure stored bytes before and after, per location and across
the whole deployment, including recovery copies. Report rendition size
reduction, reclaimed managed-volume space, and net deployment-wide savings
separately.

## 9. SDK contract alignment

The media application should consume and extend SDK contracts rather than
create a parallel authority, service, storage, or workflow model.

| Media plan concept | SDK contract to reuse | Alignment and remaining work |
|---|---|---|
| Provider operation and evidence | [Service contracts](../sdk/spec/prose/core/service-contract.md) and [fulfilment declarations](../sdk/spec/prose/core/fulfillment-declaration.md) | Describe each adapter operation as a scoped service contract and bind its contribution to an exact outcome and evidence type. The current fulfilment declaration is a single bound contribution; dynamic discovery and arbitrary end-to-end composition are explicitly outside its current guarantee. Define media-specific composition and qualification before claiming these semantics. |
| Possible, ready, delayed, or unknown centre/provider | [Service catalog](../sdk/spec/prose/core/service-catalog.md) | Use catalog entries for possible services/hardware and their activation prerequisites. Preserve `ready`, `activatable`, `starting`, `unavailable`, and `unknown`; list/search never wakes a centre. Represent five-minute boot as an estimated activation step, not an availability guarantee. |
| Libraries, representations, copies, caches and search | [Object storage and indexed search](../sdk/spec/prose/profiles/object-storage.md) | Map libraries to scoped views, editions to identity, encodes to representations, and provider/cache delivery paths to offers. Preserve query grain, coverage, freshness and disclosure aperture. Search discovery does not grant byte access. Catalog retention and media-byte caching require separate permissions. |
| Viewing order, live media and playback continuity | [Media continuity](../sdk/spec/prose/profiles/media-continuity.md) | Extend the plan's `PlaybackSequence` and session model with stable entry IDs, scoped viewer history, explicit live versus on-demand clock semantics, and sequence revisions. The shared-media fixture already captures a ready 720p cache offer, an activatable 2160p bulk offer at 300 seconds, and start-now/upgrade-when-ready with a 500 ms interruption limit. |
| Request timing and user attention | [Temporal intent](../sdk/spec/prose/core/temporal-intent.md) and [attention](../sdk/spec/prose/core/attention.md) | Keep “now”, “when available”, deadlines, continuation authorization, progress updates, and optional future-behavior offers distinct. A durable media job does not itself authorize autoplay or extend an expired intent. |
| Resource placement and transformation budgets | [Infrastructure](../sdk/spec/prose/profiles/infrastructure.md) and [fabric assurance](../sdk/spec/prose/core/fabric-assurance.md) | Treat storage, compute, network, energy, startup delay, reservations and switching interruption as scoped resources and assurance inputs. Estimated capacity and activation time are not observed guarantees. |
| Desired library placement and offline optimization | [Object storage and indexed search](../sdk/spec/prose/profiles/object-storage.md) and [Infrastructure](../sdk/spec/prose/profiles/infrastructure.md) | Reuse scoped views, revisions, representations, copies, and resource placement. Keep refresh and optimization policy separate from observed inventory, verified output, and savings; qualify copy, transform, publish, and retirement as distinct effects. |
| Authority, effects and evidence | [Control](../sdk/spec/prose/core/control.md), [scoped access](../sdk/spec/prose/core/scoped-access.md), and [fabric assurance](../sdk/spec/prose/core/fabric-assurance.md) | Separate possible, permitted, and guaranteed; constrain discovery, reads, cache use, transforms, sharing and playback at their enforcement points. Record acceptance separately from observed fulfilment. Reconcile an outcome-unknown side effect before retry or route replacement. |
| Media stream and transform graph | [Signal routing](../sdk/spec/prose/profiles/routing.md), transport graph and protocol profiles | Treat conversion and bridging as explicit operations with input/output semantics, limits, resource needs and evidence. Existing SDK signal routing is a draft and does not define codec/color/HDR negotiation or transform execution. |

### SDK gaps to close

The SDK currently has strong adjacent contracts for service offers, scoped
storage/search, control, playback continuity and signal routing, but no
canonical multimedia format/quality IR or executable transform capability
profile. `docs/routing/formats.md` is a runtime-side draft, and the current
planner does not model converters. Before claiming portable media negotiation,
add a versioned media profile to the SDK: typed formats and unknown values,
source/output transform capabilities, preservation/loss declarations,
resource requirements, evidence, and conformance vectors. Register schemas in
the SDK registry and qualify the runtime as a consumer of that pinned revision.
The SDK is the canonical home for these contracts: release the SDK change first,
then pin and consume it here rather than maintaining a second editable schema
in the runtime repository.

Do not treat “aperture” as one interchangeable scope: the media planner may
select a local or end-to-end subgraph, while SDK Control's limiting aperture
governs admitted perception, disclosure, authority, execution and guarantees.
All plans and cached results remain constrained by the latter.

The existing [shared media library fixture](../sdk/conformance/golden/shared-media-library.json)
is a direct acceptance seed for the two-centre scenario. It is synthetic
contract evidence, not runtime qualification. Extend its checks for actual
cache residency, storage capacity and eviction, cache grants, observed startup,
and successful or rejected rendition handoff. The
[media-continuity profile](../sdk/spec/prose/profiles/media-continuity.md)
also supplies sequence, viewer-progress, live-TV and handoff semantics that
this plan must preserve.

## 10. Cross-cutting requirements

- **Security and privacy:** scoped provider credentials; no secret propagation
  into user workflows; per-source, per-asset, per-user, and per-receiver
  authorization; auditable access and sharing decisions.
- **Operational truth:** distinguish specified, reported, commanded,
  acknowledged, read back, and measured state. Expire observations and retain
  unknown when evidence is missing.
- **Reliability:** idempotency keys for mutations, durable jobs, retry policy,
  reconciliation after timeouts, bounded queues, cancellation and cleanup.
- **Resource planning:** account for storage and staging reservations, network,
  tuner occupancy, decoder/encoder capacity, startup delay, and concurrent
  sessions. Bound background refresh and optimization so they preserve
  resources for interactive playback.
- **Interoperability:** version all adapters and compatibility profiles; retain
  raw provider references where useful; provide migrations for indexed state.
- **Policy:** make capture, recording, derived-asset sharing, and redistribution
  explicit workflow and access-policy decisions. Never infer redistribution
  permission merely from technical access to a stream or device.
- **Observability:** explain selected source, edition, fulfillment path,
  receiver, blockers, evidence, and fallbacks to both users and operators.

## 11. First implementation slice

Extend the existing [Jellyfin and Seerr workflow](home-assistant-mesh-coverage.md#request-a-missing-movie-through-seerr),
including its effect graph and recoverable availability watches, into the
provider-backed release gate. Start with movie requests, optional Radarr queue
evidence, and Kodi on the target LAN display for playback observation. Keep
Jellyfin as catalog and delivery authority, Seerr as request and approval
authority, and Ozma as coordinator. Preserve the existing voice playback path.
Record which operations are demonstrated on the deployment and which have
only automated test evidence.

In parallel, define provider-neutral contracts using Plex/Emby and streaming
examples, and qualify the SDK format profile and executable transform graph
with FFmpeg. Preserve Dolby Vision Profile 5 source facts and verify a real
conversion to HDR10 or SDR against the target receiver. Promote this work to a
dependency when Ozma takes ownership of processing or delivery. Claim API
compatibility only for a qualified client profile.

## 12. Related documents

- [Media routing draft](routing/media.md)
- [Format system](routing/formats.md)
- [Transform plugin contracts](routing/plugins.md)
- [Graph primitives](routing/graph-primitives.md)
- [System architecture](architecture.md)
- [Jellyfin and Seerr workflow evidence](home-assistant-mesh-coverage.md#jellyfin-playback-on-an-ozma-virtual-display)
- [Media provider contract inventory](media-provider-contract-inventory.md)
- [SDK media continuity profile](../sdk/spec/prose/profiles/media-continuity.md)
- [SDK object storage and indexed search profile](../sdk/spec/prose/profiles/object-storage.md)
- [SDK shared media library fixture](../sdk/conformance/golden/shared-media-library.json)

**Media worker handoff and I5 executable reference (2026-12-17):** Before
editing, recorded the inherited tree at `0bd28a6d4`: 126 tracked paths modified
and 234 untracked paths. The original `git status --short --branch`, tracked
diff summary, and HEAD were observed before edits in the session baseline
capture; the attempt to archive the full patch under `/applications/data` was
denied by permissions. A compact baseline note is at
`/tmp/media-fulfilment-baseline-record.txt`. No inherited paths were reset,
staged, or rewritten.

Added `controller/media_owner_trace.py` and
`tests/unit/controller/test_media_owner_trace.py` as a bounded Python
readiness model for I5, not as an I2 resolver, playback adapter, Rust worker,
or qualification result. Its vectors bind playback owner, encoder and audio
destination to independent identity/generation witnesses. Encoder removal and
destination change cancel queued deltas; encoder fallback increments the
encoder generation but cannot confirm playback state; feedback withdrawal
cancels queued work and refuses new controls; only a current full-binding
receipt from the playback owner changes confirmed state and increments effect
count. Four focused tests pass and assert stale/invalid receipt refusals (the combined I5/HLS selection is 14 tests).
The JSON vectors at
[`i5-readiness-vectors.json`](media-migration/i5-readiness-vectors.json) encode
the same transitions for Rust parity: stale receipt refusal, unchanged owner
across fallback, zero effects on invalidation/refusal, and exactly one effect
after a valid owner receipt. This file is a readiness input, not evidence of a
Rust run. I5 remains open until an I2 Rust resolver candidate and media-owned
trace run against it provide independently reviewable evidence. The executable
model additionally requires receipt witnesses for the exact current owner,
encoder and destination generations, checks the exact queued delta payload, and
consumes each accepted delta once; old, forged, or replayed receipts cannot
confirm state even when they assert the newly selected destination.

**Controller/K-media handoff:** Current read-only worktree evidence remains
B1.1 `b3a568390` and B1.2 `a37db92d3`; B1.2 reports ABI 1.4. The Kiro-owned
artifact worktree remains `9dba8c6ed`, with `SIGNOFF.md` at A4.7/ABI 1.4 and
unchecked items. SDK A4.9/ABI 1.6 candidate `1a6d8b17` has Python conformance
and M0 credential-vector replay recorded above, but no local host/worker
interop host implements the ordered credentials edge. Handoff to Kiro:
regenerate A3 and K-media against A4.9 revision 9 / ABI 1.6; copy current M0
fixture files and provenance; record complete `gpu_order` exports in the
library edge and remove `video-streams` only after B5 exact-edge validation;
run canonical and `/emby` invalid-ticket/valid-header and ticket-only denial
vectors against a compatible Rust host/worker; then request independent review
and signoff. In this media worktree, `tools/controller_migration/manifest_gen.py`
and `capability_map.py` are absent, so the attempted current-tree diagnostics
cannot execute here; do not substitute the other worktree's stale report for a
fresh result. Formal B1 handoff, G-core, R-media implementation/parity, shadow
reads, single-Python-owner rollback, and cutover remain distinct gates.

**M0 capture limitation:** `python3 docs/media-migration/m0/capture.py --check`
was attempted on this snapshot and is blocked before fixture comparison:
`docs/controller-migration/ownership-map.json` is absent from this worktree.
The existing source/copy assertions in the prior ledger do not replace a
successful current-tree replay. Restore the required ownership-map input in
this worktree or rerun after the controller migration docs snapshot arrives;
no file was copied from another worktree.

**Jellyfin delta-page validation correction (2026-12-17):** Tightened
`JellyfinCatalogAdapter._sync` to reject JSON booleans for `TotalRecordCount`;
Python treats `bool` as an integer subclass, but the provider contract requires a
nonnegative item count. This prevents `true` from opening a scan with an implied
count of one and `false` from being accepted as a zero-item page. Added both
boolean vectors and asserted that a malformed response marks the existing
snapshot unknown/unavailable without deleting its rows. Focused
`tests/unit/controller/test_jellyfin_catalog.py`: 39 passed in 0.71 seconds.
No live provider was contacted. Later combined focused verification of I5,
HLS encoder behavior, and Jellyfin catalog sync passes 53 tests in 5.50 seconds
on the final edited tree; the readiness-vector JSON parses successfully. This
includes exact-delta/one-shot owner receipt checks.

**Current executable-slice regression (2026-12-17):** The focused I5 trace plus
HLS encoder tests pass: 14 passed in 4.90 seconds on the final implementation. The current Python
media/Jellyfin/voice reference selection passes 368 tests and has one unrelated
inherited-fixture failure: `test_shared_library_fixture_drives_verified_cache_capacity_grant_and_eviction`
expects `sdk/conformance/golden/shared-media-library.json`, absent from this
snapshot. The same command reports 368 passed, 1 failed in 55.37 seconds; it
cannot qualify the missing cross-worktree shared-library fixture. No fixture
was copied. A focused 95-test run for catalog discovery, Jellyfin metadata
synchronization, media-router API and workflow delivery passes in 24.08 seconds;
this is deterministic Python reference coverage, not live provider
qualification. `capture.py --check` also cannot replay here because
`docs/controller-migration/ownership-map.json` is absent, as recorded above.

**Attempt 7 sanitized evidence check (2026-12-17):** Read only the protected
attempt-7 report and log; did not contact, stop, restart, or duplicate the
observer. The latest read contained 254 complete observations through
`2026-12-17T00:50:22.696713Z`; sync was complete at revision 103 with zero
fresh items, maximum poll gap 60.596 seconds, no failure, and no completed full
scan after the baseline. `finished_at` remains null. `passed` is false; its
scheduled full scan and 24-hour endpoint (`2026-12-17T14:10:57.734195Z` and
`2026-12-17T20:35:25.557628Z`) were still pending. This is not a pass.

**Migration-inventory count validation regression (2026-12-17):** The
`inspect_migration_file_inventory` pagination path also used Python's
`isinstance(value, int)` without excluding booleans, allowing `true`/`false` to
masquerade as item counts. Added the same strict integer guard used by catalog,
collection and placement inventory pagination, with `true` and `false` refusal
vectors. `tests/unit/controller/test_jellyfin_catalog.py`: 41 passed in 0.74
seconds. The Rust readiness acceptance list now mirrors the count validation guard
for its planned parity port. Final combined verification of Jellyfin catalog,
I5 trace and HLS encoder tests passes 55 tests in 5.36 seconds; the JSON vectors
parse successfully. No live provider was contacted.

**Viewer inventory pagination edge vectors (2026-12-17):** Added focused
`true`/`false` JSON count refusal tests for Jellyfin collection pagination and
viewer-visible destination-path lookup, closing the guard's currently untested
branches without changing inherited implementation. The readiness acceptance
list already names both surfaces. Combined verification of collection/path count
vectors, catalog sync, I5 receipt transitions and HLS encoder behavior passes 59
tests in 5.56 seconds; the JSON readiness vectors parse successfully. No live
provider was contacted.

**Composed I5 invalidation trace (2026-12-17):** Added a single sequential
readiness vector and executable test covering queued work invalidated by encoder
loss with fallback, audio destination change, and feedback withdrawal. The trace
keeps playback owner identity/generation stable, records three cancelled deltas,
leaves confirmed playback and effect count unchanged, refuses a later seek, and
never reuses the stale output destination. Combined verification of both I5
trace files, catalog sync, inventory count refusals, and HLS encoder behavior
passes 60 tests in 5.35 seconds; I5 JSON parses successfully. This remains a
Python reference trace, not I2 Rust resolver or host qualification. No live
provider was contacted.

**Discovery, catalog, and delivery regression recheck (2026-12-17):** The
current focused selection of `test_discovery_fields.py`,
`test_media_catalog_runtime.py`, and `test_media_delivery.py` passes 53 tests in
12.70 seconds. The discovery-only file passes 15 tests in 0.30 seconds. These
are offline Python reference checks and do not qualify provider-backed or Rust
behavior. The focused migration and workflow selection passes 43 tests in 2.25
seconds; these validate deterministic archive/runtime behavior only and do not
clear live-provider migration or cutover qualification. The runtime-wiring,
identity and library selection passes 8 tests in 5.55 seconds. No external
provider or receiver was contacted.

**Playback placement/optimization regression and fixture dependency (2026-12-17):**
The focused placement, placement-worker, optimization, optimization-worker,
media-router API and plugin selection reports 86 passed and 1 failed in 15.56
seconds. The sole failure is the inherited
`test_shared_library_fixture_drives_verified_cache_capacity_grant_and_eviction`,
which cannot open `sdk/conformance/golden/shared-media-library.json` because
that file is absent from this worktree. Rerunning the same selection excluding
only that one fixture-dependent test passes 86 tests in 14.76 seconds. I did not
copy or synthesize the SDK fixture; rerun the excluded assertion once the
authoritative fixture is available. This is offline Python reference evidence,
not provider-backed playback qualification.

**Playback source dimension guard and UI bundle regression (2026-12-17):** Hardened
Jellyfin viewer `PlaybackInfo` source selection to reject boolean and non-positive
video dimensions instead of accepting JSON booleans as Python integers. Added four
invalid-dimension vectors. The Jellyfin catalog suite plus the SPA deep-link test
passes 46 tests in 2.74 seconds after building the expected UI bundle with
`npm --prefix controller/ui ci --cache /home/matt/.cache/npm-media-fulfilment
--no-audit --no-fund && npm --prefix controller/ui run build`; the build's pinned
intent model/runtime assets verified. The generated bundle was used only for the
test and removed with temporary dependencies afterward; no build outputs are
retained. The Vite build emitted its existing >500 kB chunk-size advisory.

**Playback dimension vectors and final behavior rerun (2026-12-17):** After
relocating the four invalid-dimension parameter cases beside the existing
`PlaybackInfo` tests, `tests/unit/controller/test_jellyfin_catalog.py` passes 45
tests in 2.11 seconds. The final combined catalog, I5 owner-trace and HLS suite
passes 60 tests in 9.57 seconds, and the readiness JSON parses successfully.

**Current gate recheck (2026-12-17):** M0 `capture.py --check` in this worker
snapshot is blocked because `docs/controller-migration/ownership-map.json` is
missing; no fixture was regenerated here. Running the authoritative source
checkout with `PYTHONDONTWRITEBYTECODE=1 TMPDIR=/applications/data/projects/ozma
python3 docs/media-migration/m0/capture.py --check` exits 0 with `M0 fixtures up
to date`. The replay prints three expected Jellyfin search failures while
exercising negative cases. In the read-only `ozma-artifacts` worktree, the K-media
manifest report still exits with `libraries['ozma-media-probe']:
routing.probe.probe_av1_rfc6381_codec is not a top-level definition`; its
`SIGNOFF.md` remains unchecked at A4.7 / ABI 1.4. The current attempt-7 report is
mode 0600 with 306 observations through `2026-12-17T01:42:34.430203Z`; latest
sync revision 103 has zero fresh items, but the full-scan watermark is still the
pre-run baseline, `finished_at` is null, `passed` is false, and no failure is
recorded. The observer process remains active and untouched. These gates remain
open.

**Broad offline media-reference regression (2026-12-17):** The focused selection
of all `test_media_*.py`, `test_jellyfin_*.py`, and discovery-field unit tests,
excluding only the separately documented test that requires the absent
`shared-media-library.json` SDK fixture, passes 312 tests in 45.96 seconds.
This covers offline Python media, Jellyfin, and discovery reference behavior; it
does not establish Rust parity, live-provider qualification, or deployment
readiness.

**Contract and API governance regression recheck (2026-12-17):** A focused
selection of media contracts/index, Jellyfin auth/compatibility, API origin and
governance suites reports 99 passed and 1 failed in 29.45 seconds. The failure
is inherited `TestRouterScopeGuard.test_ui_deep_link_serves_spa_shell_and_assets_without_api_auth`,
which expected `/ui/media` to serve the SPA shell but received HTTP 404. No
changes were made to UI assets or auth policy; treat the governance group as not
fully green until that pre-existing asset/route mismatch is resolved.

**Attempt 7 read-only refresh (2026-12-17):** The protected report advanced to
261 observations through `2026-12-17T00:57:24.247416Z`; the latest sync remains
complete at revision 103 with zero fresh items and a 60.596-second maximum poll
gap. No failure is recorded, but `finished_at` is null, `passed` is false, and
the full-scan watermark is still the pre-run baseline. The scheduled full scan
and 24-hour endpoint remain unproven; observer left untouched.

**Discovery camera TXT validation (2026-12-17):** Both `DiscoveryService` and
`UniversalDiscovery` share `_camera_streams_from_txt`; malformed JSON,
non-array JSON, non-object array entries, and non-string values for consumed
stream fields are discarded as an empty stream list. Valid string-valued stream
records remain unchanged. Dedicated malformed-TXT vectors exercise both
registration paths. The focused discovery/peer and camera tests pass 160 tests
in 0.87 seconds. The combined discovery, camera, I5 owner-trace and HLS group
passes 175 tests in 5.95 seconds. The readiness JSON parsed and
`discovery_engine` imported successfully. No network discovery was run.

**Attempt 7 termination and attempt 8 start (2026-12-17):** The protected
attempt-7 report now records `failure: TimeoutExpired`, `passed: false`, and
`finished_at: 2026-12-17T02:06:44.394357Z`; its last full-scan watermark is
still `2026-12-16T14:10:57.734195Z`. The user reports attempt 8 is active. Its
mode-0600 report currently has three observations; the latest sync completed at
`2026-12-17T02:52:29.953394Z`, revision 103, with zero fresh items. It has no
failure or finish time; its full scan is due `2026-12-17T14:10:57.734195Z`, and
the minimum observation endpoint is `2026-12-18T02:50:39.233449Z`. These are
read-only report observations; neither observer was contacted, stopped, or
restarted. Attempt 8 remains unqualified until its own report records all
acceptance conditions and `passed=true`.

**Discovery input-validation commits (2026-12-17):** Commits
`1ad9776fb5` and `b1591c6305` on `media/fulfilment-omp` add the shared
camera-stream TXT validator and explicit malformed-input vectors for both
`DiscoveryService` and `UniversalDiscovery`. Post-commit offline verification
passes all 160 focused discovery/peer/camera tests in 0.83 seconds; the broader
175-test discovery + I5 + HLS group passed before the final parity-test-only
commit. No network discovery was performed.

**Standalone Rust probe qualification (2026-12-17):** The clean
`ozma-media-probe` worktree remains at `2be96c6ee0c8`; with build and temp
artifacts under `/applications/data/projects/ozma`, `cargo test --locked
--offline` passes 18 tests across three suites (one ignored),
`cargo clippy --locked --offline --all-targets -- -D warnings` passes, and
`cargo fmt --all -- --check` passes. This qualifies only the isolated crate at
that source revision; it does not satisfy K-media, B1, G-core, ABI 1.6 host
interop, media parity, or cutover.

**Attempt 8 read-only observer refresh (2026-12-17):** Its protected mode-0600
report contains seven observations; the latest completed at
`2026-12-17T02:56:31.162841Z`, revision 103, with zero fresh items. It has no
failure or finish time and `passed=false`; the full-scan watermark remains
`2026-12-16T14:10:57.734195Z`, next full scan is due
`2026-12-17T14:10:57.734195Z`, and the minimum observation endpoint is
`2026-12-18T02:50:39.233449Z`. Report read only; observer left untouched.

**Current L-media-probe and K-media boundary recheck (2026-12-17):** At
`2be96c6ee0c8`, the standalone probe's full locked offline tests, formatting,
warning-free Clippy, and ignored real 10-bit AV1/libaom test pass; artifacts
remain under `/applications/data/projects/ozma`. The artifact checkout remains
at `9dba8c6edb5f` with only its migration plan modified. Its generated media
manifest remains contract 1.2 and requires `video-streams`; `SIGNOFF.md` is
unchecked and still records A4.7 / ABI 1.4. Its read-only manifest generator
fails on stale `routing.probe.probe_av1_rfc6381_codec` API metadata before the
previously identified `gpu_order` API omission can be reviewed. B1.2 evidence
at `ozma-b12/ozma-controller/gate/B12-RESULTS.md` is dated 2026-12-15 and
supports only ABI 1.4. Do not infer K-media, formal B1 handoff, G-core,
R-media implementation/parity, or cutover from the isolated Rust pass.

**Current media/Jellyfin regression recheck (2026-12-17):** The broad selection
initially reported 381 passed and one failed in 60.53 seconds because this
worktree lacks `sdk/conformance/golden/shared-media-library.json`. The A4.9
coherence checkout contains a different, cache-less revision, so it cannot
satisfy the placement test. The authoritative matching cache-capable fixture
at `/applications/data/projects/ozma/sdk/conformance/golden/shared-media-library.json`
was linked read-only into the expected path for verification; the targeted cache
placement case passed, and the full selection later passed all 388 tests in
59.05 seconds after the provider-ID regression cases were added. The symlink and
temporary directories were removed by cleanup traps. No fixture was copied and
no provider or receiver was contacted.

**Jellyfin metadata identity validation (2026-12-17):** `_convert` retains
external provider identifiers only when key and value are non-empty, unpadded
strings; malformed numeric, boolean, collection, mapping, whitespace-only and
padded identity fields are excluded from normalized identity while raw
projected metadata remains available for audit. Ten malformed/mixed-shape
cases pass. Catalog, media-index, identity and metadata tests pass 107 cases.
The post-commit full media/Jellyfin/voice selection, with the authoritative
cache-capable shared fixture linked read-only into the expected path, passes
392 tests in 59.36 seconds. The symlink and temporary directories were removed
by the cleanup trap. No provider was contacted.

**Attempt 8 read-only observer refresh (2026-12-17 03:11 UTC):** The protected
mode-0600 report contains 22 observations. Latest sync completed at
`2026-12-17T03:11:35.420718Z`, revision 103, with zero fresh items. There is no
failure or finish time and `passed=false`; the last full-scan watermark remains
`2026-12-16T14:10:57.734195Z`, next full scan is due
`2026-12-17T14:10:57.734195Z`, and the minimum observation endpoint is
`2026-12-18T02:50:39.233449Z`. Report read only; observer untouched.

**Superseded attempt-7 observer snapshot (2026-12-17):** Earlier read-only
snapshots recorded the observer as active, but its current protected report now
records `TimeoutExpired`, `passed=false`, and a finish time (see the attempt-7
termination entry above). Treat the earlier snapshots below as historical only.

**Host and K-media recheck (2026-12-17):** The available B1.2 results remain
from 2026-12-15 and describe ABI 1.4 / A4.7, not the ordered-credentials ABI
1.6 candidate. The read-only artifact worktree's generated media manifest is
still ABI 1.2, still requires `video-streams`, and its sign-off checklist
remains unchecked at A4.7 / ABI 1.4. The known `gpu_order` library export gap
and SDK-to-host interop requirement are unresolved; no B1 handoff, G-core,
R-media implementation/parity, or cutover gate is inferred from these reports.

**Attempt 7 latest sanitized observation (2026-12-17):** Read only the protected
report, still mode 0600. It now contains 291 observations through
`2026-12-17T01:27:31.002790Z`; the latest completed sync is revision 103 with
zero fresh items, and the full-scan watermark remains
`2026-12-16T14:10:57.734195Z`. `finished_at` is null, `passed` is false, and no
failure is recorded. The scheduled full scan (`2026-12-17T14:10:57.734195Z`) and
24-hour observation endpoint (`2026-12-17T20:35:25.557628Z`) are still future
requirements. The observer remains untouched.

**Independent discovery and router regression (2026-12-17):** The discovery
peer/field tests and media router API/plugin, runtime wiring, and workflow suites
pass 92 tests in 14.66 seconds. This is local deterministic regression evidence;
it does not change the open Rust host, K-media, or live provider qualification
gates.

**I5 stale owner-receipt vectors and M0 replay (2026-12-17):** Added readiness
vectors now also encode removed-encoder and combined wrong-owner/destination
receipts as explicit Rust parity cases; the Python reducer tests show these
receipts cannot confirm state or cause effects. A pytest parameterized runner
now executes every declared I5 readiness vector against the Python reducer; all
9 corpus cases pass within the 16-test owner-trace suites. The authoritative source
checkout's read-only `docs/media-migration/m0/capture.py --check` reports `M0
fixtures up to date`; its benign unavailable-mnemonic/Jellyfin-search notices do
not affect the deterministic result. K-media still fails read-only manifest
generation on stale `routing.probe.probe_av1_rfc6381_codec` metadata; attempt 8
remains mode 0600, `passed=false`, with full-scan and 24-hour conditions pending.

**Attempt 8 protected status refresh (2026-12-17):** Read-only inspection of the
mode-0600 report found 39 observations through `2026-12-17T03:28:48.369813Z`;
the latest sync is complete at revision 103 with zero fresh items. No failure or
finish time is recorded and `passed=false`. The full-scan watermark remains
`2026-12-16T14:10:57.734195Z`; the minimum observation endpoint is
`2026-12-18T02:50:39.233449Z`. The observer was not interacted with. The K-media
generator remains blocked on stale `routing.probe.probe_av1_rfc6381_codec`
metadata in the artifact checkout.

**Isolated K-media input candidate (2026-12-17):** Reproduced the stale API
metadata in `/applications/data/projects/ozma/ozma-artifacts-kmedia-repro`.
Its `controller/routing/probe.py` omitted `probe_av1_rfc6381_codec`; the current
media worker source defines it. A candidate input refresh in that isolated
copy removed the stale-symbol finding. The refreshed source also introduced
`media_owner_trace`, so the candidate A3 ownership map now lists that module as
media-owned. Re-running the candidate report exposed a separate genuine shared
library API omission: `gpu_order` was consumed by `media_hls.py` but absent from
the declared library API. The candidate declares its four public symbols.
Candidate artifacts and input patch are under
`/applications/data/projects/ozma/kmedia-candidate-out/`; summary:
`README.md`, input patch SHA-256
`8199dc9097969282d9e706a20dc4e75f13ea92751094d8cebc967a329561a9f7`.

The candidate passes all four A3 generators and deterministic out-of-tree
manifest generation (`manifest_gen.py --check`, up to date); manifest,
contract and schema hashes are recorded in its README. Candidate M0 replay
against the authoritative source migration fixtures reports `M0 fixtures up to
date`. The isolated report drops the stale probe and GPU API findings; 12
issues remain, `reviewed=0`, route set equal. The regenerated contract remains
ABI 1.2 and requires core ABI >=1.4; `SIGNOFF.md` remains byte-identical and
unchecked at A4.7 / ABI 1.4. This is a tested input candidate only: it does not
resolve A4.9 / ABI 1.6 ordered credentials, host compatibility, B1 handoff,
G-core, or media Codex review/sign-off. I5 parity regression is 17 passed.
No generated artifact or source worktree was changed; candidate work and build
outputs remain in `/applications/data`.

**Attempt 8 and R-media gate refresh (2026-12-17):** Read-only inspection of
the protected attempt-8 report now finds 55 observations. The latest sync
completed at revision 103 with zero fresh items; `passed=false`, with no failure
or finish time. The full-scan watermark remains `2026-12-16T14:10:57.734195Z`;
the scheduled scan and minimum observation endpoint
`2026-12-18T02:50:39.233449Z` are still pending. The observer was not touched.

R-media remains gated on all of: media Codex disposition of the 12 remaining
K-media issues and signed regenerated contract; A4.9 / ABI 1.6 generation with
the canonical and `/emby` ordered-credential M0 vectors; formal B1 handoff and
Rust host/worker interop against that ABI; G-core; and the Rust media worker's
implementation, Python parity, shadow-read and single-owner rollback checks.
The isolated candidate only clears the stale source-symbol and library API
metadata findings; it does not satisfy any of those gates. Do not start
`R-media.impl` or `R-media.cut` until their documented prerequisites pass.

**Current handoff blockers and protected attempt-8 refresh (2026-12-17):**
Read-only inspection of `/home/matt/.config/ozma/media-qualification/evidence/jellyfin-continuous-viewer-sync-2026-12-17/attempt-8.json` found mode `0600`, 78 observations through `2026-12-17T04:07:57.038463Z`, latest sync complete at revision 103 with zero fresh items, and `passed=false` with no failure or finish time. Full-scan watermark remains `2026-12-16T14:10:57.734195Z`; scheduled next full scan is `2026-12-17T14:10:57.734195Z`, and minimum observation endpoint is `2026-12-18T02:50:39.233449Z`. Attempt 8 was not interacted with.

The read-only host/candidate inventory still identifies B1.2 at `a37db92d3` (ABI 1.4), A4.9 SDK candidate at `1a6d8b1` (ABI 1.6 Python conformance only), K-media artifact worktree at `9dba8c6ed`, and media-probe crate at `2be96c6ee`; no ABI 1.6 Rust host or R-media worker worktree is available. Concrete host-worker handoff: implement ordered `context.credentials` at ABI 1.6, run canonical and `/emby` M0 invalid-ticket/valid-header fallback vectors through Rust host and media worker, and record exact trace, source revisions, and results before formal B1. Media handoff remains candidate-only: review the isolated refreshed-source and `gpu_order` API input patch, refresh A3 and copied M0 provenance in the artifact-owner tree, dispose of the 12 remaining K-media issues, and obtain media Codex review plus signed contract. I5 has 11 Python-executed readiness vectors for encoder loss, destination change, stale owner/encoder/destination receipts, feedback withdrawal and no-fallback refusal; port these same vectors to I2 Rust native/WASM verifier and capture independent media-owner trace before claiming I5 parity. G-core, Rust media implementation/parity, shadow-read and single-owner rollback remain separate gates. Do not start `R-media.impl` or cutover.

**Final local discovery-path verification (2026-12-17):** The strict raw TXT-port check was applied to both legacy `DiscoveryService` paths and already-strict `UniversalDiscovery` remains validated before conversion. Focused origin, peer-discovery and TXT-field suites pass 82 tests; `py_compile` passes for both discovery modules and the origin helper. Test inputs use deterministic mocks; no network discovery was run. The worktree still contains 116 untracked files and 64 modified files from the inherited media snapshot plus narrowly edited discovery files; no blanket staging was used. Attempt 8 remains running/pending and was only read. Current R-media blockers and the exact ABI 1.6/I5 Rust handoff are listed above; none is waived.

**Kodi JSON-RPC response correlation (2026-12-17):** The Python playback
adapter previously accepted any JSON object containing `result` or `error`,
without checking the JSON-RPC version or matching request ID; a stale or
malformed reply could therefore be interpreted as current receiver state. It
now requires version `2.0`, the exact integer request ID (rejecting booleans),
and exactly one of `result` or `error`. Error objects must contain an integer
code and string message. Malformed read replies are refused; malformed replies
after an effectful command are classified outcome-unknown and are never retried.
The focused playback/API and broader playback, API, plugin, runtime-wiring,
workflow and Jellyfin-compatibility verification passes 79 tests.
No live receiver or provider was contacted. This strengthens only Python
reference RPC semantics; it does not qualify Rust parity, K-media or host gates.

**Discovered controller endpoint validation (2026-12-17):** `api_port` from
mDNS is now checked as an ASCII decimal integer in the valid TCP port range
before constructing a peer origin. The HTTP fallback brackets IPv6 literals,
so legacy endpoints remain parseable. Regression cases reject out-of-range,
boolean, floating-point, whitespace, malformed and non-ASCII numeric ports.
Origin-helper, peer-discovery and TXT-field suites pass 78 tests. No network
discovery was run; this is deterministic local validation only. K-media,
Rust-host and live viewer-sync gates remain open.

**Raw mDNS port validation on both discovery paths (2026-12-17):** Auditing
found the legacy `DiscoveryService` in `controller/discovery.py` converted the
advertised port with `int()` before calling the shared strict validator, so
malformed strings could raise out of the callback and non-ASCII decimal input
could bypass the intended ASCII-only contract. Both callback and scan paths now
validate the raw TXT value before conversion. Added callback vectors for
malformed, padded, non-ASCII, and out-of-range ports. The shared origin helper,
peer-discovery, and TXT-field suites pass 82 tests. Deterministic mocks only; no
network discovery. `discovery_engine.py` remains separately strict. This Python
reference hardening does not qualify Rust parity or any K-media/host gate.
The implementation change touches the inherited uncommitted `_kodi` response
parser hunk in `controller/media_router.py`; selective commit replay interleaves
that pre-existing change and emitted an invalid patch. I left the change and its
isolated test file in the worktree, uncommitted, rather than checkpoint inherited
or malformed content.
