# Ozma Media Indexing and Fulfilment Plan
See [picture policy and mixed dynamic range](picture-policy.md) for the executable decision graph, native receiver and browser paths.
**Status:** In progress; runtime and deployment qualification remain open

**2026-12-24 evidence update:** The retained continuous viewer sync report
`jellyfin-continuous-viewer-sync-2026-12-17/attempt-8.json` now records a pass:
1,434 observations in 86,417.365 seconds, maximum poll gap 60.603 seconds,
full scan at 2026-12-17 14:11:44 UTC, final state `complete` at 2026-12-18
02:50:56 UTC. This supersedes the pending attempt-8 notes below for sync only.
The run ended with zero fresh items; it does not demonstrate continuous
playback, discovery of new content, or a live I5 binding. See the
[media intent design](media-intent.md) for the local client and service boundary.

**Scope:** Evolve Ozma's media routing and provider integrations into a
provider-independent media application that can coexist with, interoperate
with, and eventually replace Jellyfin, Plex, and similar systems.

**Rust delivery dependency:** Deliver media fulfilment as a Rust capability
under the [Rust controller core](controller-capability-migration-plan.md).
Use Python qualification work as the parity baseline. Capture scoped catalog,
Jellyfin, routing, fulfilment, recovery and receiver fixtures now. Start the
isolated port (`R-media.impl`) after `B1`, `K-media` and the `K-core` contract.
Media owns the standalone
`ozma-media-probe` Rust port (`L-media-probe`); video-streams may consume that
library. Production cutover (`R-media.cut`) requires `G-core`, qualified
`ozma-media-probe`, and passing implementation and parity checks. K-media must
validate the library-only dependency in generated contracts before this
replaces the earlier served-video-streams gate. Shadow reads only; never
duplicate playback or provider mutations. Rehearse rollback to a single
Python owner. Track Rust parity separately from live provider and receiver
qualification.

The refreshed M0 `catalog.json` (3,304 cases, SHA-256
`0dec350a1c6b236bb024ca1bbd43bf657e7d8a3368513eb8080b4a237f72316b`) now
captures four successful HLS `PlaybackInfo` responses across canonical and
`/emby` aliases and both MediaBrowser header forms. `Path` and `StreamUrl`
are absolute server URLs; `DirectStreamUrl` stays relative. The sanitized
vectors redact ticket and session values. K-media must copy these vectors and
the other current M0 fixture digests before sign-off.

**Credential-context contract dependency:** The direct-stream ticket/header
fallback requires ordered `context.credentials`, so it cannot be represented by
A4.5 or any ABI 1.2–1.5 single-value context. The SDK candidate that defines
this is A4.9 / ABI 1.6 (revision 9). K-media must regenerate against that
revision and include the canonical and `/emby` invalid-ticket plus valid-header
vectors before sign-off. The available B1.2 host is ABI 1.4 and cannot qualify
that wire behavior; retain the sign-off and cutover gates until a compatible
Rust host/worker interop run passes.

**Current library-edge handoff note for Kiro:** The Rust crate now exposes the
stable `gpu_order` module and crate-root exports `uses_nvenc`,
`ffmpeg_command_uses_nvenc`, `needs_pci_order`, and
`nvenc_child_environment`. The first three support consumers that already
construct a child environment; `needs_pci_order` is pure and does not copy the
process environment. The generated media `libraries[].api` still omits this
module, and the current report does not classify
`media_hls.py:21`'s `nvenc_child_environment` use as part of the library edge.
Regenerate the API record with the complete consumed `gpu_order` surface,
include it in contract and consumer review, then rerun B5's exact-symbol
check. Keep the Python helper as the parity reference and Rust as its port;
retain the video-streams manifest requirement until the generated library
edge and B5 checks pass.

**Release gates:** Provider-backed fulfilment first; native server replacement
once Ozma-owned delivery, migration, and recovery are qualified. An
evidence-backed format and transformation model is foundational to Ozma-owned
delivery and processing. Delegated delivery can ship using the provider's
negotiation and observed receiver outcomes.

**Interface-intent I5 media-owner fixture (open; handoff 3b832d0):** Track the
media work package in the [interface-intent delivery plan](https://github.com/ozmalabs/ozma-sdk/blob/d4d96e3d52e7582a63d59f60fb29a8f584e0d2be/docs/interface-intent-plan.md)
and its [draft profile](https://github.com/ozmalabs/ozma-sdk/blob/d4d96e3d52e7582a63d59f60fb29a8f584e0d2be/spec/prose/profiles/interface-intent.md).
I5 depends on I2 and a media-owner fixture; it is an additional qualification
track and does not change or satisfy the existing A4.9 / ABI 1.6, K-media,
B1, G-core, Rust parity, or cutover gates.

The fixture must bind playback owner, decoder/encoder, and audio destination
by stable identity and binding generation, keeping the effect owner distinct
from the output destination. Exercise a playing/transcoding session while the
selected encoder is removed, the audio destination changes, and its feedback
channel is withdrawn. For each transition, record the before/after owner state,
identity and generation witnesses, accepted/cancelled deltas, owner receipt,
and effect count. Require confirmed state to come from the bound owner; cancel
stale deltas at invalidation; do not silently retarget the playback owner or
audio destination. Record any encoder fallback as a new binding/generation and
do not report it confirmed without owner evidence. Refuse or mark unknown
operations whose required feedback is unavailable. Classify the result as
partial only for independently usable scopes, and record which playback/control
operations are refused. Keep this
fixture and its evidence open until the I2 resolver candidate and media-owned
trace are available.

**Earlier release-gate snapshot (2026-12-16, 20:10 AEDT):**

- **M0:** Re-ran `python3 docs/media-migration/m0/capture.py --check`; it
  reports `M0 fixtures up to date`. Source `catalog.json` has 3,304 cases
  across all 87 Jellyfin-compatible handlers and 74 protected routes. All 12
  protected write routes have byte-for-byte response parity across the four
  captured credential contexts. The 43-case provider-RPC fixture covers
  Jellyfin reads and sanitized failures, including the real voice sequence
  boundary. Current SHA-256 values: catalog
  `ff64c86e671a81228b94a085cf0601d5be279381327dc47737e23be143d6ba84`,
  provider-RPC
  `7db2fa971ac3a67bd6cf25971437b667809fe92d35816130384db7a7e77eb690`,
  coverage
  `b1982e8892e5776bb537d295f9225c272c549dc3018bd3e846a86a130ecce6ac`.
- **Python regression:** 365 media/Jellyfin/voice tests passed in 97.21
  seconds; all 635 routing and FFmpeg planner/executor tests passed in 19.69
  seconds. These qualify the Python reference only.
- **L-media-probe:** Clean worktree at `2be96c6ee`. `cargo test --locked`
  passes 11 unit and 7 non-ignored integration tests; the ignored real 10-bit
  AV1/RFC 6381 probe also passes when explicitly run. The stable `gpu_order`
  API and its pure PCI-order predicate pass their Rust and M0 parity tests.
- **K-media:** Unsigned, with 13 report issues and `reviewed=0`. The live
  generated manifest declares ABI 1.2 and still requires video-streams;
  `SIGNOFF.md` remains A4.7/ABI 1.4 with singular `context.credential`.
  Inventory and copied catalog/coverage fixture provenance are stale; the
  copied HLS fixture matches the source. The report identifies
  the missing `gpu_order.nvenc_child_environment` entry in the declared
  `ozma-media-probe` library API. Do not start `R-media.impl` before
  consistent K-media regeneration/sign-off and formal B1 handoff. The A4.9 /
  ABI 1.6 draft is `1a6d8b1`; its ordered credentials still need Rust
  host/worker interop.
- **Video-streams consumer:** Dirty candidate `343aa5cc4` compiles against
  `ozma-media-probe`; its 21 unit tests and manifest fixture check pass. Six
  behavior cases fail before execution because the B1.2 host at `a37db92d3`
  rejects ABI 1.5 `forward.content_types`. The live B5 edge test also skips
  because its host serves contract minor 4. Host and candidate revision 8
  support must align before B5 behavior qualification.
- **Controller gates:** B1.2 and P1 passed; formal B1 handoff and G-core did
  not. Rust media implementation, parity, shadow reads, single-owner rollback
  and cutover remain pending. Kiro's migration-plan checkpoint at
  `9dba8c6ed` records C6.1 as still open: the last completed full C6.1 gate had
  520 pass, 8 refused, 46 replaced, and 11 unclassified failures; a later run
  was paused before a final result. G-core still requires the C0 lifecycle
  replay plus C5/C6 completion and contract cutovers. The B1.2 host remains
  limited to ABI 1.4.
- **Home Assistant:** `OZMA_HA_URL`, `OZMA_HA_TOKEN`, and `OZMA_TV_ENTITY`
  are currently unset. Live wake, authorization, and egress remain
  unqualified.
- **Viewer sync:** Attempt 2 stopped without a recorded pass or failure. Its
  last report has 785 observations through `2026-12-16T13:00:01Z`, no
  `finished_at`, and `passed=false`; the process was absent at the next check.
  Its 24-hour endpoint was `2026-12-16T23:52:06Z` (Dec 17 10:52 AEDT), not
  Dec 16 23:52 AEDT. Attempt 3 is running as detached PID `2447932`, started
  at `2026-12-16T13:04:00Z`. Its scheduled full scan is
  `2026-12-16T14:10:29Z` (Dec 17 01:10 AEDT); its 24-hour endpoint is
  `2026-12-17T13:04:00Z` (Dec 18 00:04 AEDT). The controller remains healthy,
  the full-scan watermark is still `2026-12-15T14:10:29Z`, and the gate stays
  open until attempt 3 records both conditions and exits with `passed=true`.
- **Generated inventory:** `capability_map.py --check` exits 1 because
  `controller_inventory_sha256` and `ozma_head` changed. `manifest_gen.py
  --check --cap media` exits 1 because live inventory
  `c27cb736b0df` differs from A3 `f1c5021806f7`. Kiro-owned artifacts were
  left unchanged.

**Earlier Rust migration qualification checkpoint (2026-12-16):** The latest M0
source capture replays byte-for-byte with
`python3 docs/media-migration/m0/capture.py --check` and contains 3,094 catalog
cases. It includes protected-route auth matrices, canonical and `/emby`
credential fallback, provider failures, receiver outcomes, HLS recovery, and
40 malformed nested PlaybackInfo profile cases across both aliases and both
MediaBrowser credential forms. Those profile cases return HTTP 200 with
`NoCompatibleStream`, no source selection, and no playback session. Current
source SHA-256 values are `catalog.json`
`c0e6b88b760fac388bf43027991c678337af931942b1a24aa426477ddbf3c002`,
`acquisition.json`
`7948b67d593e739e77c2fcde411e7ab99ccade508981bde8ae62dbe5e2de7474`,
`coverage.json`
`31668bde26c129d1227d244bda736221d49843a04dc539bafdb86102c834d5cd`,
`hls.json`
`66e11f80c61883f6dc9f89561b296535a7c5a302bee264eccc6b517fb43e906f`, and
`capture.py`
`d90e85562330145b54faf953c6e9eb7a8fc82197d9004ecac42555f1379585ad`, and
the M0 README is
`c223bbbe9bfd33c320c91ae82ca9571d1eb4fbd69d0a41886db637de6d1a5d28`.
The Seerr fixture now records method-level `find` and `status` outcomes in
addition to the existing request feed and recovery cases; its current
`seerr-feed.json` SHA-256 is
`4cacd87adfac4d20524afbf96b01f04667fe1105aff37307d09ecdb5f60f57b5`.
Jellyfin provider reads, Home Assistant TV wake/readback, and Kodi JSON-RPC
adapter vectors (including transport failure and malformed response cases) are
in `provider-rpc.json` with SHA-256
`63a9373f6ada70db764682fa83571fb6116e4f9d4451531f3fcfe01a398b4f8c`;
coverage records 39 domain scenarios. The copied K-media fixtures differ for
catalog, coverage, decisions, Jellyfin sync, acquisition, Radarr, Rust wire parity and Seerr feed;
`provider-rpc.json` is not copied yet. All other current copies match.
The catalog fixture records inventory hash
`f1c5021806f7c2fcc98ee5a10deddd07df59c7c36042c3ae66db1ac95d483b07`.
The protected-route matrix now also combines a valid controller JWT with an
invalid `X-Emby-Token` on all 74 routes, plus trusted WireGuard with each
invalid MediaBrowser header form on all 74 routes; all 222 combined requests
return HTTP 401. On canonical and `/emby` `/Users/Me`, four valid-token combinations with
controller JWT or trusted WireGuard return the MediaBrowser viewer identity.
The capture replay and focused Jellyfin compatibility suite pass (5 tests).

The standalone `ozma-media-probe` library is committed at `14991a7a0` on
`controller-migration/l-media-probe`. Its public `gpu_order` module exports
`needs_pci_order`, an environment-free NVENC predicate, alongside the stable
encoder and child-environment helpers. Its docs record the ASCII casefold
behavior of `uses_nvenc`. In the library worktree,
`cargo test --manifest-path ozma-media-probe/Cargo.toml` passes 18 tests (one
real-media test ignored).
The library API now covers the former `gpu_order` import, so the generated
media manifest should drop its whole-capability requirement on video-streams
and record `ozma-media-probe` as the library edge. The generated K-media
artifacts remain Kiro-owned and unsigned; do not treat this as complete until
they are regenerated and validated.

The `r-video-streams-media-probe` consumer candidate was rechecked on
2026-12-16: 21 unit tests pass, while all 7 behavior tests fail because its
manifest declares ABI 1.5 and the B1.2 test host serves ABI 1.4; the bundled
contract-manifest parity test also fails. Those failures require Kiro's
video-streams contract/host alignment, but do not invalidate the independent
media-probe crate or restore a media-to-video-streams contract edge.

The media Rust worker has not started. Formal B1 handoff, signed K-media,
R-media implementation and parity, G-core, shadow reads, single-owner rollback,
and cutover remain open. Provider and receiver qualification, migration and
recovery, and full client acceptance remain separate release gates; M0 replay
and library tests do not clear them.

The B1.2 host gate is recorded as passed at
`controller-migration/b1-2-host` commit `a37db92d3` in
`ozma-controller/gate/B12-RESULTS.md`: ABI 1.4 host vectors, B5 live-manifest
checks, and the listed Rust/Python interop checks pass. This is the host
qualification, not the formal B1 handoff. The handoff still needs K-media's
accepted contract, the multi-credential SDK/host revision and its vectors, and
the recorded revisions/gaps; the current A4.7 singular-credential contract
cannot pass the M0 direct-stream fallback cases.

**Continuous viewer-sync requalification (2026-12-16):** The previous monitor
stopped before its scheduled full scan; its mode-600 report ends at
`2026-12-15T23:09:28Z` with `passed: false`, no recorded failure, 447 samples,
and the prior full-scan watermark. I fixed the monitor's success condition so
it requires both the scheduled full scan and at least 86,400 seconds from the
new observation start; previously it could pass after a shorter observation.
Three focused tests pass for the gate logic. Fresh attempt 2 is running as
PID `1167325`, with report
[`attempt-2.json`](</home/matt/.config/ozma/media-qualification/evidence/jellyfin-continuous-viewer-sync-2026-12-16/attempt-2.json>), mode 0600. It began at
`2026-12-15T23:52:06Z`; the scheduled full scan is due
`2026-12-16T14:10:29Z` and the minimum observation ends
`2026-12-16T23:52:06Z`. At start, the controller was healthy and the viewer
scope had two fresh items. The gate remains open until the run completes both
conditions without a poll gap or controller restart. At `2026-12-16T00:16:12Z`
the active report had 25 complete samples, the same two fresh items, no
failure, and a maximum poll gap of 60.225 seconds.

**Current K-media artifact audit (2026-12-16):** The generated artifacts in
the main checkout are still not ready for media sign-off. `capability_map.py
--check` reports changed inventory fields; `manifest_gen.py --check --cap
media` reports that the live controller tree (`a814f95a279d`) differs from A3
(`f1c5021806f7`). `SIGNOFF.md` says A3 hash `434842ec…` and claims those checks
pass, so that checklist is stale against the current tree. The generated
manifest still requires served `video-streams`, and the contract still sends
only singular `context.credential`; the library record omits the new
`gpu_order` API. Copied M0 `catalog.json` and `coverage.json` also differ from
the current sources recorded above. K-media remains unsigned. Kiro must
regenerate A3 and K-media, represent ordered `context.credentials` for
direct-stream ticket/header fallback, include the full `gpu_order` API and
library-only edge, and refresh fixture provenance. I left
`capabilities/` and `tools/controller_migration/` untouched per the migration
ownership agreement.

**Current source and migration-artifact revalidation (2026-12-16):** Re-ran
`python3 docs/media-migration/m0/capture.py --check`; all 2,619 source capture
cases are current. The receiver decision set now includes an acknowledged
`Player.Open` with no active-player readback; the method returns unknown after
one open call. It also records one fallback after a definite resume-option
rejection, with exact-item readback. The focused lost-readback and
resume-option-fallback tests pass (2 passed). Source fixture digests are catalog
`d549e1a7e39e7f6ff019eb3a7c18fe53e05fea614ce8899e462ad3ffaff29e98`, HLS
`66e11f80c61883f6dc9f89561b296535a7c5a302bee264eccc6b517fb43e906f`, and
coverage `0e8c8b8976c9d141df55b23c9a5380517b2872f4f6558de5da875e025df27380`;
decisions are `7e7b22e760b5d480475a4946914dca01f481deacb37e1dccf633f8b4d43370dc`.
The generated media copies remain stale at catalog
`af468ae531504bf9e1a818ac7d2ca0d8982f28d56aaea8923108fcd26058b069`, coverage
`5f65c279f93a31a2a5550f149bcc2a01e9fcc126b4d02b9506e30b35cebe5f78`, and
Jellyfin sync `ba424abf00439c9be9ba4e5294edbd0d426f6b10b52bd42527ceee5c6497e48a`;
HLS matches. `capability_map.py --check` and
`manifest_gen.py --check --cap media` both still fail because A3 predates the
current controller inventory (`a814f95a279d` live versus `f1c5021806f7` in
A3). The committed `ozma-media-probe` branch passes 11 unit and 7 integration
tests; its ignored real 10-bit AV1/RFC 6381 qualification also passes when run
explicitly. The viewer-sync monitor remains live at PID 2453448; its report
has 274 complete observations through `2026-12-15T20:15:58Z`, no failure, and
`passed: false`
while it waits for the scheduled full scan at `2026-12-16T14:10:29Z`. These
checks preserve the current source baseline but do not clear stale generated
artifacts, K-media sign-off, or the Rust implementation and cutover gates.

**Python reference regression recheck (2026-12-16):** The current media,
Jellyfin, voice, and media-router subset passes 364 tests (latest rerun:
118.27 seconds) with
`python3 -m pytest -q tests/unit/controller/test_media*.py tests/unit/controller/test_jellyfin*.py controller/tests/test_voice_catalog.py controller/tests/test_voice_jellyfin.py controller/tests/test_voice_pending.py controller/tests/test_voice_seerr.py controller/tests/test_voice_sequences.py controller/tests/test_media_router.py`.
The full routing and transform unit suite passes 635 tests (latest rerun:
19.75 seconds) with
`python3 -m pytest -q tests/unit/test_routing`. These requalify the Python
reference for this checkout; they do not provide Rust worker parity or clear
K-media/B1 implementation gates.

**Current Python and M0 recheck (2026-12-16):** Re-ran the documented media,
Jellyfin, voice and media-router subset (364 passed in 99.74 seconds), the
routing and transform suite (635 passed in 19.89 seconds), and
`python3 docs/media-migration/m0/capture.py --check` (M0 fixtures up to date).
The latest M0 catalog has 2619 cases including 96 session-event body vectors,
20 malformed PlaybackInfo body-shape vectors, eight session capability boundary vectors (four HTTP 204 at 64 KiB and four
HTTP 413 at 64 KiB plus one byte, across both aliases and both MediaBrowser
headers), 24 bitrate-size boundary vectors, 72 catalog query-boundary responses (64 HTTP 422 and eight HTTP 404), and
36 redacted login-route cases (eight HTTP 401, 28 HTTP 422).
The generated `capabilities/media` copies remain behind: catalog is
`af468ae531504bf9e1a818ac7d2ca0d8982f28d56aaea8923108fcd26058b069`, coverage
is `5f65c279f93a31a2a5550f149bcc2a01e9fcc126b4d02b9506e30b35cebe5f78`, and
Jellyfin sync is `ba424abf00439c9be9ba4e5294edbd0d426f6b10b52bd42527ceee5c6497e48a`;
these differ from the current source captures and need Kiro's regeneration and
provenance refresh. No test result clears the unsigned K-media or B1 gates.

**Qualification rerun (2026-12-16):** Repeated both documented Python suites:
the media/Jellyfin/voice selection passed 364 tests in 117.76 seconds and
routing/transforms passed 635 in 19.71 seconds.
`python3 docs/media-migration/m0/capture.py --check` reports the M0 fixtures
up to date. On `controller-migration/l-media-probe` at
`14991a7a0`, `cargo test --manifest-path ozma-media-probe/Cargo.toml` passed
11 unit and 7 integration tests (one ignored); the explicit
`cargo test --manifest-path ozma-media-probe/Cargo.toml -- --ignored` run
passed the real 10-bit AV1/RFC 6381 probe. These confirm the current Python
reference and shared-library behavior, but not capability linkage. The media
manifest/generator checks still fail against the stale A3/K-media artifacts
described above, so Rust media implementation and cutover remain gated.

**Provider sync qualification update (2026-12-16):** Full administrator-scope
pagination with the adapter's exact fields returned all 19,449 catalog IDs
uniquely at page sizes 100, 200, and 500. Keep 200: its largest page was
1,508,302 bytes; 500 approached the 4 MiB cap at 3,448,556 bytes; 1,000 was
rejected at 5,044,277 bytes. A live full scan through `JellyfinCatalogAdapter`
with a watermark beyond 24 hours published all 19,449 items and marked an
absent sentinel stale in 151.22 seconds. A controlled one-request 503 then
proved failure state becomes unavailable/unknown and the next live poll
recovers with an unfiltered full scan in 153.35 seconds. Both runs used
temporary indexes that were removed; evidence retains only aggregate results.
The live catalog exposed out-of-range `ProductionYear` values, so normalization
now omits those years while raw projection preserves the provider value; the
sanitized `jellyfin-sync.json` now has lower- and upper-bound projection vectors
(`1799` and `3001`), 401/403 credential rejection, rate-limit, and
transport and HTTP failure cases. Its current source SHA-256 is
`8e83975b50503bdfa7737fb4d8dedce4d97474d52b9155e8a5a28f1a51c811ad`, and
`capture.py --check` passes. Kiro's copied fixture remains at the previous
digest `ba424abf…`, so it needs recopy and provenance refresh. The full
`test_jellyfin_catalog.py` suite passes 37 tests. This qualifies provider
pagination and recovery against the larger administrator scope, not a
continuous 24-hour viewer-scoped cycle. The configured qualification viewer
library is empty again after cleanup. The later isolated 201-item viewer scan
qualifies large viewer pagination for that scoped library; a continuous
24-hour viewer-scoped worker cycle remains unobserved.
The successful Jellyfin year normalization changes the A3 controller
inventory, so the current K-media manifest, fixtures, and provenance must be
regenerated from the updated tree before sign-off. As of this recheck, the
artifact branch is still `ab161a7c4`; the checked-out media manifest still has
the served `video-streams` requirement, omits `gpu_order` from the library API,
and `SIGNOFF.md` remains A4.7 with the singular credential blocker. The
standalone probe branch `14991a7a0`, video-streams integration candidate
`343aa5cc4`, and B1.2 branch `a37db92d3` are unchanged. Do not treat these
artifacts as the formal K-media sign-off or begin `R-media.impl`.
`docs/media-migration/m0/capture.py --check` still passes for the Python source
fixtures; that does not refresh the generated capability copies. The current
`capability_map.py --check` and `manifest_gen.py --check --cap media` both fail
until Kiro regenerates A3 and K-media from this `2d788eda…` tree.

**Checkout and live-worker recheck (2026-12-16):** `git fetch origin` completed;
the main checkout is neither ahead of nor behind `origin/main` (0/0). M0
`capture.py --check` passes. `capability_map.py --check` fails on the changed
controller inventory field, and `manifest_gen.py --check --cap media` requires
fresh A3 generation because the live controller tree begins
`a814f95a279d`, while A3 records `f1c5021806f7`. The current generated copies
of `catalog.json` and `coverage.json` do not match source digests; `hls.json`
does. I have not edited the Kiro-owned `capabilities/` artifacts.

The deployed controller container is healthy and has continued one-minute
Jellyfin polls, with the observed incremental polls returning zero items. A
read-only query of its SQLite sync state confirms a completed Jellyfin state:
`last_full_scan_at=2026-12-15T14:10:29.017939Z`,
`completed_at=2026-12-15T15:34:25.875471Z`, and snapshot revision 97. This
establishes that the scheduled full scan ran and that subsequent polling
completed. The container has been up about 13 hours, so it does not yet prove
a continuous 24-hour viewer-scoped cycle. The qualification viewer catalog is
empty, so keep that acceptance item open.

To collect the missing production-cycle evidence, started the read-only
[`qualify_jellyfin_continuous_viewer_sync.py`](../scripts/qualify_jellyfin_continuous_viewer_sync.py)
monitor. The first attempt ran from `2026-12-15T15:38:37Z` to `15:42Z`,
recorded three complete sync observations with a maximum 60.217-second gap,
and was preserved at
`/home/matt/.config/ozma/media-qualification/evidence/jellyfin-continuous-viewer-sync-2026-12-16/attempt-1.json`.
I tightened the monitor so an observation gap over 180 seconds fails the run,
then restarted it at `2026-12-15T15:42:01Z`. The active run pins the unchanged
controller start time and baseline full-scan watermark
(`2026-12-15T14:10:29Z`), samples persisted viewer sync state every minute,
and requires a completed next full scan after `2026-12-16T14:10:29Z` with no
container restart, unhealthy status, or poll gap over 180 seconds. Its mode-600 aggregate report is
`/home/matt/.config/ozma/media-qualification/evidence/jellyfin-continuous-viewer-sync-2026-12-16/report.json`.
The monitor is active but has not passed; the viewer starts with zero fresh
items. Combined with the separate one-item scoped full-scan evidence, this
will qualify scan cadence and execution continuity but not large non-empty
viewer pagination or ongoing item changes. At `2026-12-15T15:47:29Z` the
active run had seven completed sync observations, a maximum 60.224-second
observation gap, and the unchanged full-scan watermark.

**Continuous viewer-sync monitor recheck (2026-12-16):** The same monitor is
still running and has no failure. At `2026-12-15T16:30:12Z`, its protected
report recorded 49 complete observations, a maximum 60.224-second gap, and
zero fresh viewer items; the full-scan watermark remains
`2026-12-15T14:10:29Z`. The target next full scan is
`2026-12-16T14:10:29Z`. The latest observation was at
`2026-12-15T16:30:12Z`, so the 24-hour observation is not yet complete.

**Viewer-sync monitor progress (2026-12-16):** Rechecked the same process
(PID 2453448); it is still active. Its protected report now records 198
completed observations through `2026-12-15T18:59:20Z`, zero fresh viewer
items, and the unchanged full-scan watermark `2026-12-15T14:10:29Z`. The
required next full scan is due after `2026-12-16T14:10:29Z`; the monitor has
not passed and the viewer-scoped continuous-sync gate remains open.

**M0 fixture replay recheck (2026-12-16):** Ran
`python3 docs/media-migration/m0/capture.py --check`; it reports “M0 fixtures
up to date.” The capture emitted the existing missing-`mnemonic` and live
Jellyfin-search warnings, but deterministic fixture replay succeeded. This
does not refresh the Kiro-owned copied capability fixtures or provenance.

**Real-source native grant delivery recheck (2026-12-16):** Re-ran
`qualify_native_media_controller_real_source.py` against the pinned Sintel
trailer. The production offer-selection and content handlers returned a
source-matching HTTP 206 range, denied an unbound viewer with 403, and served
mpv playback through four observed 206 range responses. Xvfb captured an
854×480 decoded frame; the isolated PipeWire sink captured 1,179,648 bytes of
audio (RMS 5,183.96). Seek, pause, resume, unchanged default sink, grant
revocation, post-revocation 404, and temporary media/index cleanup all passed.
The mode-600 aggregate report and captures are in
`/home/matt/.config/ozma/media-qualification/evidence/native-real-controller-delivery-2026-12-15/`.
This repeats one local-provider sample; it does not establish Jellyfin/Seerr
provider playback, LAN throughput, or physical receiver behavior. The
qualifier now parses arguments before any work, so `--help` exits without
downloading or playing media; Python compilation and the safe help path pass.

**Real-source NVENC virtual-output recheck (2026-12-16):** Re-ran the pinned
Sintel transcode and playback while NeMo was active and Whisper was off. FFmpeg
used CUDA decode and `h264_nvenc` on GPU 0; `nvidia-smi` mapped its PID to the
GTX 1660 SUPER UUID `GPU-e88e2536-789f-8b56-b2c0-db9e1197497b`. The 22.016 s
H.264/AAC output was 6,070,593 bytes. mpv seek/pause/resume passed through the
virtual display/audio sink, with 59 A/V samples at 8.9 ms p95 / 13.5 ms max
and audio RMS 3,237.69. The system default sink was unchanged. The protected
report was refreshed in
`/home/matt/.config/ozma/media-qualification/evidence/real-source-nvenc-virtual-output-2026-12-15/`.
**Jellyfin provider-failure fixtures, initial capture (2026-12-16):** Extended the M0 adapter
capture with upstream HTTP 403 credential rejection, HTTP 429 with
`Retry-After: 120`, and a synthetic transport read timeout carrying private
error text. HTTP 403 marks credentials revoked while retaining rows as unknown;
429 makes one request without retry; both 429 and timeout mark sync unavailable
and preserve existing rows as unknown rather than publishing an empty result.
The timeout is normalized without exposing transport details. Capture
assertions, regeneration, and `capture.py --check` passed at that point; the
focused `tests/unit/controller/test_jellyfin_catalog.py` suite passed 35 tests.
The initial source `jellyfin-sync.json` SHA-256 was
`0766e0489f5e5c6994c22e1122380a1c743f34c86b3190c96095de21f058e7c7`. The
generated copy remains stale at
`ba424abf00439c9be9ba4e5294edbd0d426f6b10b52bd42527ceee5c6497e48a`.
Kiro should refresh this fixture and provenance with the other stale generated
M0 copies. The focused
`tests/unit/controller/test_jellyfin_catalog.py` suite passes 35 tests.

**Jellyfin provider failure captures (2026-12-16):** M0 now includes an
upstream HTTP 503, malformed JSON, connection-establishment failure, and
transport read timeout, each carrying synthetic private text. Every case makes
one request, returns a normalized error without the provider detail, marks sync
unavailable, and preserves the existing row as `unknown`. The regenerated
source `jellyfin-sync.json` SHA-256 is
`8e83975b50503bdfa7737fb4d8dedce4d97474d52b9155e8a5a28f1a51c811ad`; its
generated copy remains stale at
`ba424abf00439c9be9ba4e5294edbd0d426f6b10b52bd42527ceee5c6497e48a`. The
updated `capture.py` SHA-256 is
`dc6fde725de5ab7cc8b545dba6663963b842ea3a3529f1933cd7636f4f2cae27`. M0
`capture.py --check` passes; all 37 Jellyfin catalog tests pass. Other
provider-failure classes remain open.

**Probe-library and video-streams handoff recheck (2026-12-16):** Kiro's
requested library work is already committed cleanly on
`controller-migration/l-media-probe` (`14991a7a0`). The public
`ozma_media_probe::gpu_order` module and crate-root exports remain stable:
`uses_nvenc`, `ffmpeg_command_uses_nvenc`, `needs_pci_order`, and
`nvenc_child_environment`. `needs_pci_order` is the pure predicate for launch
policy and does not inspect or copy the process environment;
`uses_nvenc` documents that its ASCII case-insensitive suffix check matches
Python `str.casefold()` for FFmpeg's ASCII encoder names. Re-running
`cargo test --manifest-path ozma-media-probe/Cargo.toml` in the committed
library worktree passed 11 unit tests and 7 integration tests; the optional
real-media test remains ignored. The shared consumer implementation is the
review candidate `controller-migration/r-video-streams-media-probe`
(`343aa5cc4`), based on Kiro's `r-video-streams` port; it adds the library
dependency and uses the shared GPU-order exports. The checked-in generated
media artifacts still need Kiro's regeneration and B5 validation to declare
the complete library edge and remove media's whole-capability
`video-streams` requirement. Do not edit `capabilities/` or
`tools/controller_migration/` here. The `fix/legacy-security-2` commit
`028fe2476` contains the stream-router security changes but does not include
our `nvenc_child_environment(command=cmd)` hunk from the main checkout; retain
or reconcile that child-only PCI-order behavior when integrating the fix.
Re-running `cargo test --manifest-path ozma-video-streams/Cargo.toml` on the
consumer candidate passed all 21 unit tests and 6 of 7 behavior tests; the
remaining `manifest_is_the_contract_plus_listed_deltas` failure confirms its
bundled contract fixture is stale relative to the generated minor-5 manifest.
The current B1.2 host/contract fixture handoff must be resolved before treating
that candidate as qualified.

**Migration contract snapshot (2026-12-15):** After fetching all remotes,
there are no newer B1.2, probe-library or video-streams commits. The artifact
branch advanced to `ab161a7c4` for C6/C8 documentation; its last media snapshot
is `5080881ef`. The
shared-probe consumer candidate still passes 21 unit and 6 of 7 behavior
tests; its failing `manifest_is_the_contract_plus_listed_deltas` test confirms
its bundled manifest fixture is behind the current minor-5 video-streams
contract. This is not safe to fix by fixture-only refresh: the B1.2 host is ABI
1.4 and its `Forward` parser has `deny_unknown_fields` with no
`content_types` field, while the current contract requires ABI 1.5 edge
content-type filtering. The candidate remains gated on the host/schema handoff.
M0 `capture.py --check` passes, but copied K-media fixtures remain stale:
source and copied SHA-256 values differ for `catalog.json`
(`879f46ca…` vs `af468ae5…`) and `coverage.json` (`bf201f79…` vs
`5f65c279…`); `hls.json` matches (`66e11f80…`). These files and their
provenance are Kiro-owned, so the regeneration request remains open. Rechecked
the committed probe crate: `cargo test` passes 11 unit tests and 7 integration
tests (1 optional real-media case ignored), and strict all-target Clippy passes.

The newly fetched artifact snapshot `controller-migration/artifacts` at
`5080881ef` does not clear these items. Its media manifest remains contract
1.2 and still requires `org.ozma.controller.video-streams`; its library record
still omits `routing.gpu_order`, including `nvenc_child_environment`; and
`SIGNOFF.md` still names A4.7 even though `contract.md` describes A4.8. Its
fixture provenance still pins inventory hash `434842ec…` and the copied
`catalog.json`/`coverage.json` still have the stale hashes above. Running
`capability_map.py --check` and `manifest_gen.py --check --cap media` in that
snapshot reports changed live inventory and an unrecognized
`routing.probe.probe_av1_rfc6381_codec` declaration, so the artifact snapshot
is not validated against the current controller tree. The credential contract
still carries only first-present `context.credential`; it has not adopted the
ordered multi-credential context required by the canonical and `/emby`
direct-stream parity vectors.

**Video-streams Rust port coordination (2026-12-15):** Kiro reports the
video-streams Rust port at `controller-migration/r-video-streams`, commit
`a0790a45d`. The standalone `ozma-media-probe` dependency is available at
`controller-migration/l-media-probe`, commit `14991a7a0`; its stable
`gpu_order` exports include `uses_nvenc`, `ffmpeg_command_uses_nvenc`,
`nvenc_child_environment`, and the pure, environment-independent
`needs_pci_order(encoder, command)` predicate. Use that predicate in the
video-streams port instead of copying process-environment state. The documented
ASCII case-insensitive `_nvenc` suffix check matches Python `str.casefold()`
for FFmpeg's ASCII encoder identifiers. Kiro should add the crate as a path
dependency, consume the stable library API, and update/regenerate the
video-streams and media generated contracts. Once the generated media
manifest declares and validates every imported probe-library symbol, remove
media's whole-capability `video-streams` requirement; the served capability
edge is no longer needed. The generated artifacts and B5 library-edge
validation are still pending, so this is not yet an integration or cutover
gate. The uncommitted `controller/stream_router.py` GPU-order hunk is ours: it
sets `nvenc_child_environment(command=cmd)` for the FFmpeg subprocess. Kiro's
separate local-read, arbitrary-output-path, and password-redaction security
fixes should retain or reconcile this hunk when merging.

**Shared-probe handoff review (2026-12-15):** Rechecked Kiro's report against
the worktrees. `ozma-media-probe` is committed and clean at
`controller-migration/l-media-probe` (`14991a7a0`); the stable `gpu_order`
exports, environment-independent `needs_pci_order` predicate, and
`uses_nvenc` ASCII casefold note are present. The original
`controller-migration/r-video-streams` README still describes the crate as
untracked and its local `media_probe.rs` implementation, so do not merge that
branch as-is for the shared-library edge. A separate review candidate,
`controller-migration/r-video-streams-media-probe`, adds the committed crate
as a path dependency and consumes `uses_nvenc`/`needs_pci_order`; its README
describes the shared API. This candidate remains blocked on the A4.8 ABI 1.5
host parser gap recorded above. Kiro should review or cherry-pick the candidate
when the host supports the generated contract.

The main checkout's `controller/stream_router.py` contains our NVENC child
environment change (`nvenc_child_environment(command=cmd)`). Kiro's security
fix branch should preserve or reconcile that hunk when merging its local-read,
arbitrary-output-path and password-redaction changes. The generated media
library declaration and B5 exact-symbol edge are still Kiro-owned; after they
include the full consumed `gpu_order` API and validate the library edge, they
should remove media's served video-streams requirement and regenerate the
manifest, contract, index and blocker snapshot. I have not edited those owned
artifacts. This does not authorize Rust media implementation before signed
K-media and the formal B1 handoff.

**Generated-edge recheck after the probe handoff (2026-12-15):** The current
media library declaration still omits `routing.gpu_order`, and the media
manifest retains `org.ozma.controller.video-streams`; the artifact snapshot
therefore has not yet cleared the served edge. Current
`capability_map.py --check` and `manifest_gen.py --check --cap media` both pass,
so the checked-in generation is internally consistent, but it does not yet
declare the complete library API needed for the edge replacement. B5's exact
symbol validation and Kiro's generated contract changes remain required. The
original `controller-migration/r-video-streams` README is stale, while the
separate `controller-migration/r-video-streams-media-probe` candidate uses the
committed crate's `needs_pci_order` API. Remove the served requirement only in
the regenerated artifacts after the full library declaration and B5 validation
confirm the replacement.

An isolated generator preview—not written to `capabilities/`—added `gpu_order`
to the library's Python source modules and listed
`uses_nvenc`, `ffmpeg_command_uses_nvenc`, and `nvenc_child_environment` as
its Python API. Generation completed with 128 routes, 130 operations, and
`route_set_equal=True`; the media manifest required only core, and the
generated contract stated that video-streams was not required. The library
replacement reason named the routing and `gpu_order` imports plus the
PlaybackInfo handler's library-only edge. This confirms the manifest generator
can express the agreed edge with the missing API declaration. It does not
clear B5's independent `KNOWN_NOT_EXPRESSIBLE`/exact-symbol validation gap,
refresh the checked-in contract/index/blockers, or resolve K-media: the preview
still reported 12 open issues and `reviewed=0`. The proposed Rust consumer API
also includes the pure `needs_pci_order` predicate, which has no Python source
symbol and therefore belongs in the library's Rust API documentation rather
than the generator's Python-symbol list.

**Video-streams library integration candidate (2026-12-15):** To give Kiro a
reviewable consumer change without modifying its existing branch, I created
`controller-migration/r-video-streams-media-probe` from
`controller-migration/r-video-streams` (`a0790a45d`) and committed
`820d8ec2a` (`feat(video-streams): consume shared media probe`). The candidate
adds the `ozma-media-probe` path dependency, removes the duplicate local
`media_probe.rs`, calls the shared `uses_nvenc` and pure `needs_pci_order`
exports, updates its README, and locks the dependency. In the documented
adjacent-worktree layout, `cargo check --locked` passes and `cargo test` passes
21 unit, 7 behavior, and 2 fixture tests (196 exact fixture cases, 18
classified, 0 failing); strict all-target Clippy with `-D warnings` and
`git diff --check` pass. `cargo fmt --check` still fails on widespread
pre-existing formatting in the video-streams crate; the candidate avoids
applying a whole-crate formatting rewrite. This branch is a
consumer integration candidate for Kiro to review or merge; it does not update
the Kiro-owned contract artifacts. Media's generated manifest still requires
video-streams until Kiro records `gpu_order` in the library API, B5 validates
the exact import symbols and library edge, and generation confirms the
replacement.

**Video-streams candidate recheck against A4.8 (2026-12-15):** I ran
`cargo test --manifest-path ozma-video-streams/Cargo.toml` on
`controller-migration/r-video-streams-media-probe` (`343aa5cc4`). The shared
`ozma-media-probe` dependency builds; all 21 unit tests pass and 6 of 7
behavior tests pass. The remaining test detects real contract drift: the
candidate fixture is contract minor 3/core min minor 2, while current generated
`capabilities/video-streams/manifest.json` is contract minor 5/core min minor
4. A4.8 also adds the `media-http` port resource and changes the HLS node
forward route to constrain content types to HLS/MPEG-TS while removing the
`content-type` keep rule. Do not update only the candidate fixture: the B1.2
`Forward` model uses `deny_unknown_fields` and does not define
`content_types`, so it cannot admit this current manifest. The video-streams
candidate needs a host/SDK handoff that supports ABI 1.5, then the exact
contract fixture and route assertions can be updated and the full suite rerun.
The A4.8 SDK specifies that `forward.content_types` is edge-only and does not
change wire frames: validate one to sixteen distinct lowercase media types;
for passed node bodies require exactly one matching `Content-Type`, emit the
listed type without node parameters, and return 502 `node_content_type_rejected`
without the body for a missing, duplicate, or disallowed value. A 204/304 has
no content type. Thus the handoff needs the edge parser, validator, and
forward-response path to implement this exact filter before admitting ABI 1.5
video-streams manifests; no data-plane bytes should be moved into capability
IPC.
This is a new explicit contract/host blocker in addition to K-media's A4.9
multi-credential and missing `gpu_order` library entry.

**Video-streams candidate current test result (2026-12-16):** Re-ran
`cargo test --manifest-path ozma-video-streams/Cargo.toml` in the shared-library
consumer worktree at `343aa5cc4`. The manifest parity test now passes against
the current generated contract and all 21 unit tests pass, but only 1 of 7
behavior tests passes: the other six fail while parsing the generated
`forward.content_types` field (`unknown field`, expected `errors`, `headers`,
or `pass_typed`). This confirms the remaining failure is the B1.2 ABI 1.4
host/schema gap, not the probe-library import or stale candidate fixture. The
candidate remains unqualified until the controller host admits and enforces
the ABI 1.5 content-type filter and the full behavior suite passes.


**Fixture and contract recheck before multi-credential vectors (2026-12-15):** `python3
docs/media-migration/m0/capture.py --check` reports M0 fixtures up to date, and
`python3 tools/controller_migration/capability_map.py --check` reports the
current inventory up to date. All 13 files copied under
`capabilities/media/fixtures/m0/` match their corresponding M0 source bytes and
the per-file SHA-256/size entries in `PROVENANCE.json`. The current
`catalog.json` SHA-256 is
`af468ae531504bf9e1a818ac7d2ca0d8982f28d56aaea8923108fcd26058b069`;
`coverage.json` is
`5f65c279f93a31a2a5550f149bcc2a01e9fcc126b4d02b9506e30b35cebe5f78`, and
`hls.json` is
`66e11f80c61883f6dc9f89561b296535a7c5a302bee264eccc6b517fb43e906f`. The
catalog has invalid-ticket plus valid `X-Emby-Token` and MediaBrowser
Authorization fallback vectors returning HTTP 206 for both `/Videos/...` and
`/emby/Videos/...`; invalid tickets without either header return 401. However,
`PROVENANCE.json` still records controller inventory
`434842ecd7e31b1377083fffac277ab279d7cead4c13f18cc2cafc60fc6dd1bc`, while
the current capture and copied inventory fixtures use
`f1c5021806f7c2fcc98ee5a10deddd07df59c7c36042c3ae66db1ac95d483b07`; Kiro
must refresh that generated provenance field with the regenerated K-media
artifacts. `manifest_gen.py --check --cap media` still reports stale
`contract.md` and `index.json`, so this recheck does not clear K-media
sign-off. The capture now gives each temporary `AppState` its own token-store path under
the fixture directory; a fresh `--check` passed without attempting to read the
protected controller node-token store, and fixture bytes remained unchanged.
The two `Jellyfin search failed` warnings are from intentional provider-failure
cases; the optional BIP39 package is absent and emits its hex-fallback warning.


**M0 multi-credential ordering vectors (2026-12-15):** I extended
`docs/media-migration/m0/capture.py` to record the facade's precedence when all
three direct-stream sources are present. For canonical and `/emby` routes, a
valid scoped `api_key` still returns HTTP 206 with invalid values in both
headers. With an invalid `api_key`, invalid `X-Emby-Token`, and valid
MediaBrowser `Authorization`, the Python reference returns HTTP 401: the
first-present `X-Emby-Token` takes precedence over Authorization. These four
vectors constrain the additive `context.credentials` contract and prevent a
Rust port from silently choosing a different header when multiple sources are
present. Every `AppState` in M0 now receives a token-store path under its
temporary fixture directory, so capture cannot read the protected controller
token store. Regeneration and `capture.py --check` both pass; only the two
intentional Jellyfin provider-failure warnings and optional mnemonic fallback
warning remain. The refreshed source `catalog.json` SHA-256 is
`538623f33038fd364523c79eb9b89f456be9ed33c9cacee4030782719a87c811` (639,180
bytes); `coverage.json` is
`84a219e619a16d565c98e3f146dc7032d71cbb6d93375a5264583dc3d02c64bf` (84,990
bytes); `hls.json` is unchanged at
`66e11f80c61883f6dc9f89561b296535a7c5a302bee264eccc6b517fb43e906f`. The
updated `capture.py` SHA-256 is
`dfc33b96669606257da1704bb1fff1a7976f275fb4afb80c8f478a6a4520f67b` (210,917
bytes), and the updated README SHA-256 is
`2fe00f5f13a082732d07d4514937f86b1d74a71e6051ed075558750c3c65d242` (12,225
bytes). The current copies and their provenance entries in Kiro-owned
`capabilities/media/fixtures/` still contain the preceding capture, README,
catalog, and coverage data; Kiro should recopy the changed source artifacts and
refresh the capture/readme hashes, the catalog/coverage digest and size rows,
and the stale inventory field before regenerating and reviewing K-media.


**Older B1 branch parser recheck (2026-12-15):** I ran
`cargo test --manifest-path ozma-capability/Cargo.toml` in Kiro's
`ozma-b1` worktree at `ab753a4e5`. The nine crate unit tests passed, but all
eight `b5_bus` tests failed before exercising routing: the B1 manifest parser
rejects the current route field `principals` (`unknown field principals`,
expected `id`, `path`, `methods`, `auth`, `scope`, `kind`, `timeout_ms`, or
`max_body_bytes`). The current generated manifests use `principals` in routes
from `input`, `mesh-connect`, and `automation`. The branch's checked-in
`B5-REPORT.md` records a passing run against an earlier input snapshot; this
fresh result means the B5 gate is not currently verified against the live
manifest set. Kiro should add the current route field to the Rust contract
model and validation, then rerun B5 against the unchanged live set and refresh
its report before this older branch is used as a handoff candidate. The separate B1.2
candidate check below is the relevant current host result. No B1 source or
generated artifact was changed by this check.


**B1.2 live-set B5 recheck (2026-12-15):** In
`/applications/data/projects/ozma-wt/ozma-b12` at `a37db92d3`,
`cargo test -p ozma-capability --test b5_bus` passes all eight bus/routing
cases against the current main checkout. The separate
`cargo test -p ozma-capability --test b5_edges` fails its single
`every_a2_edge_is_accounted_for` assertion: the actual unclassified set is now
only `cameras -> core event_queue=state.events` and
`core -> identity-services users.authenticate`, while `KNOWN_NOT_EXPRESSIBLE`
still expects four old `video-streams -> media` import rows plus
`identity-services.auth.public_key` and the two remaining edges. The current
`capabilities/media/manifest.json` still requires the served video-streams
contract and declares no library record, so the B5 classifier currently counts
those imports as `rpc-contract`; the emitted 364-row report shows all five
current imports (`probe_local_file`, the grouped format/probe symbols, and
`gpu_order.nvenc_child_environment`) classified through that served edge. The
import classifier has no library API validation. Therefore this passing bus
suite does not yet qualify the agreed library-only edge. Kiro should refresh
the stale edge expectation and add the proposed exact library
consumer/provider and per-module symbol validation before removing media's
served requirement. `capability_map.py --check` is up
to date; the media manifest generator check remains stale for `contract.md`
and `index.json`.

Fresh rerun with `OZMA_B5_REPO=/applications/data/projects/ozma cargo test -p
ozma-capability --test b5_edges` in the B1.2 worktree (commit `a37db92d3`)
reproduced exit 101 and the same exact two actual findings. The result file
`ozma-b12/target/tmp/b5/edges.json` records 364 edges, both actual findings,
and all five media imports still classified as `rpc-contract` because the
served requirement remains. Its SHA-256 is
`b4be5649346bd786c37454dccec9abc729739cb7979d561329fa0d33eefcdf7c`. This
confirms the B5 source still has a stale expected-finding snapshot; the
library-edge test change is still needed before the manifest can safely drop
its served requirement.


**L-media-probe branch handoff (2026-12-15):** I committed the standalone crate
on branch `controller-migration/l-media-probe`, commit `14991a7a0`
(`feat(media): add standalone media probe library`). The public module
`ozma_media_probe::gpu_order` and crate-root exports
`uses_nvenc`, `ffmpeg_command_uses_nvenc`, and `nvenc_child_environment`
retain their existing signatures. The additive
`needs_pci_order(encoder, command) -> bool` is a pure predicate that does not
read or copy the process environment; process runners can use it when they
construct the child environment themselves. `uses_nvenc` documents that its
ASCII case-insensitive `_nvenc` suffix check matches Python `str.casefold()`
for FFmpeg's ASCII encoder identifiers. The M0 probe fixture is now stored in
the crate's own test directory, so the committed branch builds independently
of untracked files in the main checkout. On the branch, `cargo test` passes 11
unit and 7 integration tests (one ignored real-media case), the ignored real
10-bit AV1/RFC 6381 probe passes separately, and `cargo fmt --check` and
strict all-target Clippy pass.

Kiro can now add this commit as the `ozma-media-probe` path dependency in
`controller-migration/r-video-streams` and replace its temporary
`cuda_pci_order` implementation with `needs_pci_order` (or import it under
that local name). The generated media library record should include the full
consumed API, including `gpu_order`; then remove media's whole-capability
`video-streams` requirement. Because B5 currently classifies imports only as
served contract edges, update its classifier to verify the declared library's
exact consumer/provider pair and every imported symbol before relying on that
library-only edge. I did not edit the Kiro-owned manifests or generator.

Kiro also asked about the existing uncommitted
`controller/stream_router.py` diff. That change is mine from the prior GPU
mapping request: it passes `nvenc_child_environment(command=cmd)` to the
FFmpeg child process, so PCI bus ordering matches the requested GTX 1660 SUPER
without changing the parent environment. It contains no stream-router file
read, output-path, or password-redaction changes; please retain or reconcile
this GPU-order hunk when merging the separate stream-router security fix.

**Probe requalification recheck (2026-12-15):** The current crate run passes
17 tests with one real-media AV1 test ignored; running the ignored test
separately passes the 10-bit AV1/RFC 6381 probe. Strict Clippy and formatting
checks pass, as do all 12 Python GPU-order tests and M0 `capture.py --check`.
`cargo tree` confirms only generic Rust dependencies. The capability inventory
check is current, but `manifest_gen.py --check --cap media` still reports
stale generated `contract.md` and `index.json`; GEN-9 library API coverage and
K-media credential-context revision remain outstanding.
An isolated generator preview using a temporary `overrides.json` with
`gpu_order.{uses_nvenc,ffmpeg_command_uses_nvenc,nvenc_child_environment}`
produced 128 routes / 130 operations with `route_set_equal=True`, removed the
video-streams requirement, and cleared the GEN-9 uncovered-library finding;
12 other media issues remained open and `reviewed=0`. This confirms the
generated-library metadata change needed, but does not clear the separate B5
shared-library edge-classification gap or refresh checkout artifacts.

**B5 shared-library classifier candidate (2026-12-15):** I implemented the
exact A2 import-to-library edge check in the isolated
`controller-migration/b5-media-library-edge` worktree, based on B1.2 commit
`a37db92d3`. Commit `630379c28` classifies an import as `library-edge` only if
the library owner declares both consumers and the exact replaced
consumer/provider pair, the producer module is present in the API, and every
imported symbol is listed. Its focused test rejects an omitted symbol, a
different provider, and a different module. `OZMA_B5_REPO=/applications/data/projects/ozma
cargo test -p ozma-capability --test b5_edges` passes both tests against the
live manifest set: the media import edges are now accounted for as shared
library edges, with only the existing cameras event-queue and
identity-services `users.authenticate` findings remaining. This is a
candidate on its own branch; it does not modify the B1.2 or artifact branches.
Kiro should review/cherry-pick it, regenerate the B5 report from the current
library metadata, and regenerate media artifacts before dropping the served
video-streams requirement. K-media remains unsigned and the Rust media worker
remains gated on the revised credential contract and formal B1 handoff.
The separate video-streams integration candidate now also removes its stale
README instructions to replace an already-removed local probe module and
describes the committed `ozma-media-probe`/`gpu_order` dependency accurately
(commit `343aa5cc4` on `controller-migration/r-video-streams-media-probe`).
I also rechecked the copied fixture provenance: all 13 copied files match
their declared source digests, and both source and copied `inventory.json`
record the live inventory hash `f1c5021806f7c2fcc98ee5a10deddd07df59c7c36042c3ae66db1ac95d483b07`.
The top-level `PROVENANCE.json` inventory field still records the prior hash
`434842ecd7e31b1377083fffac277ab279d7cead4c13f18cc2cafc60fc6dd1bc`; Kiro
should refresh that generated provenance with the media contract and index.

**M0 fixture refresh (2026-12-15):** The latest deterministic capture adds
canonical and `/emby` variants for each shape-ambiguous fallback: non-UUID
item/user, unsupported `DisplayPreferences`, and unlisted artwork. Controller
JWT outcomes are 404; trusted WireGuard outcomes are 403/404/401; valid
MediaBrowser headers receive 401 across the four original families and both
aliases (16 requests). Eight further nested malformed-user/item path cases
cover `/Users/{user_id}/Items/{item_id}`, nested user data, and
`/UserItems/{item_id}/UserData` on canonical and `/emby` aliases; controller
JWT requests receive 404, trusted WireGuard receives 404 on the six path cases
and 403 on both `UserItems` query cases, and both valid MediaBrowser header
forms receive 401 without media data. Invalid direct-stream tickets still fall back to a valid
MediaBrowser header with 206 on both aliases; an invalid ticket without a header
returns 401 and no media representation on both aliases. `capture.py --check`
passes.
All 13 copied M0 fixtures now match their sources; their SHA-256 and byte
counts are refreshed in
`capabilities/media/fixtures/PROVENANCE.json`, and all provenance rows verify.
The latest deterministic recapture adds canonical and `/emby` variants for
each shape-ambiguous fallback: non-UUID item and user IDs, unsupported
`DisplayPreferences`, and unlisted artwork. Controller JWT requests return 404;
trusted WireGuard requests return 403/404/401, without media data. Direct-stream
requests with an invalid ticket and valid MediaBrowser header still return 206
on both aliases. The wider facade auth matrix remains open. `capture.py --check`
passes. The copied `catalog.json` digest is
`6cd53a121f7d4b96f7e9694bf27bf0ef677babfe7d724119456f33787b464aa1`;
`coverage.json` is
`55b2b77a717b24a595107d88536188d8bca5cbd51223c82dc7f88ccce6005ca5`. The
`hls.json` source and copy are unchanged at
`24916884445b87332bb6ebc90e77d0e7584c7edfa7dccedce894ae2569f908e5`. All 13
copy rows in `capabilities/media/fixtures/PROVENANCE.json` match source bytes,
SHA-256 digests, and byte counts. The generated K-media fixture table still
needs Kiro regeneration.
`coverage.json` now classifies all 87 compatibility route templates with the
actual public/protected path classifiers using valid representative IDs: 13
public, 74 MediaBrowser-token protected, and 0 valid-template fallthroughs.
The capture sends a valid controller JWT, trusted WireGuard source, and
invalid MediaBrowser token to each of the 74 protected operations; all 222
requests return HTTP 401 before exposing media data. A valid viewer token is
also denied with 404 on all 12 canonical/`/emby` user-path GET routes when
requesting another real synthetic user's ID; both header forms are covered (24
responses, no media data). The same token forms receive 404 on 22 protected
query-user routes with another synthetic user's ID (44 responses, no media
data). It also sends valid `X-Emby-Token` and `Authorization: MediaBrowser ... Token=...` credentials
independently to each of the 62 protected GET operations. For each header form,
60 reach route-specific responses (200 or 404 for synthetic data), while the
two HLS asset aliases return 401 because those handlers require a scoped
playback ticket. Both forms also reach all 12 protected POST operations
independently; the empty payloads return eight validation errors and four 204
responses, establishing auth routing. Valid PlaybackInfo and session
start/progress/stop requests also run on canonical and `/emby` paths for both
forms; active-session readback confirms the updated position before stop, and
post-stop readback confirms the session is absent. Logout returns 204 and
revokes the token on both aliases for both credential forms, verified by a
subsequent 401 on `/System/Info`. All 13 statically public routes return HTTP 200 anonymously, with a valid
controller JWT, from a trusted WireGuard source, and with an invalid
MediaBrowser token; all 39 alternate-context requests return HTTP 200. Other
protected POST effects now have valid-payload evidence for PlaybackInfo,
capability registration, session start/progress/stop, and logout across both
credential headers and canonical/`/emby` aliases; session and revocation
readbacks are included. Provider-failure intersections and dynamic shape
coverage across the full facade remain open, so the broader auth matrix stays
open. The generated contract's
first-present credential context still cannot carry the direct-stream vectors;
an SDK revision supporting ordered multi-credential context and regenerated
K-media artifacts remain required before sign-off. The generated contract's
embedded fixture table should be refreshed with K-media after fixture
provenance is reconciled; its header has the current A3 hash, while the fixture
note still records the older M0 inventory snapshot.

**B1.2 host candidate review (2026-12-15):** The adjacent host worktree is
`/applications/data/projects/ozma-wt/ozma-b12`, branch
`controller-migration/b1-2-host`, clean at `25ddd4b57`. Its `ozma-capability`
crate declares ABI 1.4. The credential route path remains singular:
`HttpContext.credential` is `Option<Credential>`, and the edge selects the
first declared source present, strips declared sources from the forwarded
request, and assigns only that value. This is also stated in `host.rs` and is
not changed by the newer B1.2 host work. Therefore B1.2 does not carry the M0
invalid-ticket plus valid-header fallback vectors. Keep K-media unsigned and
request an SDK contract revision plus matching host/edge ABI support that
forwards an ordered `context.credentials` list while preserving secret
redaction and source stripping. Kiro should state the compatible revision
and ABI in the formal B1 handoff; this local source review does not replace
that handoff or verify the exclusive-lease stop-then-start rehearsal. B1.2 B5
also found four live Python imports from video-streams in `media_hls.py` and
`jellyfin_compat.py`. Kiro has since added `org.ozma.controller.video-streams`
major 1 / minimum minor 0 to the current Python media manifest without a
`methods` list; the regenerated contract also records the requirement. This
is an import-only transitional dependency, not an RPC dependency. The
hand-authored SIGNOFF checklist remains stale: it still says the generator
dropped this requirement and asserts the library-only edge. Update that
checklist to distinguish the Python worker's temporary runtime requirement
from the final Rust library edge, and remove the requirement when Rust media
replaces those imports with `ozma-media-probe`.

I reran B1.2's `b5_edges` integration test against the live manifest set using
`OZMA_B5_REPO=/applications/data/projects/ozma`. The media import edges are
now expressible and absent from the actual `not_expressible` results. The
suite still fails because its `KNOWN_NOT_EXPRESSIBLE` snapshot expects the
four now-resolved media edges (plus two older identity-services edges), while
the live graph currently reports only `cameras -> core event_queue` and
`core -> identity-services users.authenticate`. Regenerate/review the B5
expected findings against the current live graph before treating B5 as passing;
this media manifest change clears its specific missing-requirement finding,
not the overall B5 gate.

**HLS expiry recovery update (2026-12-15):** The API startup hook now runs
bounded expired-session and abandoned-build cleanup after the media index is
available, using the configured private HLS package root and the same
containment checks as request-time cleanup. Request-time cleanup remains in
place. Focused verification passed for startup wiring and for removal of both
expired package and matching build directory while leaving an out-of-root
directory untouched (`pytest -q tests/unit/controller/test_media_hls.py::test_expired_hls_package_cleanup_removes_only_packages_under_configured_root tests/unit/controller/test_media_runtime_wiring.py::test_catalog_startup_passes_only_sync_worker_arguments`, 2 passed). M0 now opens the persisted SQLite index through the actual FastAPI startup hook and verifies removal of an expired session/package and a 31-minute abandoned build; `capture.py --check` passes, and the copied HLS fixture digest is refreshed. B1 lease fencing and stop-then-start ownership remain open.

**Earlier migration artifact recheck (2026-12-15; superseded by current status
above):** At that checkpoint, the working contract targeted A4.6 / SDK revision
6 and repeated the first-present credential limitation, while K-media artifacts
still carried older inventory hashes. The regenerated A3 map now passes its
check at the live hash. Kiro still needs to regenerate the stale `contract.md`
and `index.json`, and the credential-context SDK revision remains required
before sign-off. The broader facade auth matrix remains open. The HLS startup
recovery case is in M0, and the current copied fixture digests are recorded in
`capabilities/media/fixtures/PROVENANCE.json`.

A first executable M0 capture now lives at
[`docs/media-migration/m0/`](media-migration/m0/). Its capture command uses the
Python FastAPI scoped catalog routes and `MediaIndex`, then records sanitized
playback ambiguity, provider failure, Seerr lost-reply recovery, and receiver
lost-open outcomes through production domain methods with fake seams. Seerr
recovery now distinguishes accepted readback, absent or failed readback, and a
definite HTTP 400 rejection; ambiguous outcomes assert one POST and no retry.
The
receiver cases include matching exact-item readback, a mismatched active item
that remains unknown, and a lost `Player.Open` reply with no retry. The
Jellyfin catalog adapter now has a separate replayable fixture using synthetic
HTTP responses for paged viewer-scoped full sync, fixed-overlap delta,
metadata-only revision fingerprinting when `DateLastSaved` is absent,
credential rejection, failed partial snapshots, and a changed page total. It
verifies that staged rows remain unpublished and existing rows become unknown
rather than being deleted on provider failure, while delta sync leaves absent
items fresh and playback progress does not change the metadata revision. Its
request summary verifies every provider call is a viewer-scoped GET, matching
the read-only indexing contract.
Radarr adapter now has a separate sanitized fixture using a mocked HTTP
transport for bounded pagination, a match on page two, complete no-match,
queue changes between pages, the five-page limit, failed import, HTTP 401,
malformed response shape, and timeout outcomes. A full page without a total
continues through bounded pages and remains `incomplete` if no short final
page proves the end. These are adapter evidence, not live Radarr qualification.
The new `probe.json` fixture captures video/audio/subtitle
serialization, 8-bit and 10-bit AV1 RFC 6381 parsing, bounded subprocess
outcomes, source errors, and repeatable FFmpeg build fingerprints. It found a
concrete inventory bug: the installed `libaom-av1` encoder successfully created
the AV1 sample, but `discover_ffmpeg_build` omitted it because the Python
listing parser rejected hyphenated capability names. I corrected the Python
parser to accept hyphens; direct discovery now reports `libaom-av1` among 223
encoders, and the capture asserts that the AV1 probe and build inventory agree.
Carry the corrected hyphenated-name behavior into the shared Rust library.
This fixture was generated on local FFmpeg 6.1.1; it does not qualify the 1660
SUPER transcode path or the full transform matrix. The inventory fixture
includes all 38 A3 media-owned paths and 87 Jellyfin-
compatible handlers at the recorded hash. The per-operation coverage index
now has HTTP fixtures for all 87 Jellyfin-compatible handlers, including both
`/emby` aliases, scoped catalog and artwork, PlaybackInfo, byte ranges, and
session progress/stop. Every A3 media route operation now has at least one
sanitized HTTP fixture (43/43), alongside all 87 compatibility handlers.
Each JSON response in the route capture also retains a sanitized
`json_text_key_order` string to preserve source field order and integer values
through fixture serialization. This text is normalized from parsed JSON, not
the original numeric token bytes. It exposes response-order differences for
Rust parity review; P1 remains the evidence for generic integers beyond 64
bits and NaN wire rejection.
The M0 bundle now also carries P1-derived, raw-wire acceptance vectors in
`rust-wire-parity.json` for nested key order, the exact integer `2^70`, and
strict NaN rejection. They remain unpassed until replayed through the Rust
media worker and edge after the implementation gates clear.
The same fixture now maps 12 sanitized canonical and `/emby` direct-stream
cases into proposed A4.9/ABI 1.6 ordered `context.credentials` vectors. The
capture asserts the accepted 206 and 401 outcomes so recapturing cannot silently
change their semantics. It covers invalid-ticket fallback to each MediaBrowser
header form, valid-ticket precedence over invalid headers, X-Emby first-present
header ordering, and
ticket-only denials. Expected forwarded requests remove `api_key`,
`x-emby-token`, and `authorization` while retaining `Range` and
`PlaySessionId`; expected logs omit credential values and all test values are
redacted placeholders. A cross-check against both current generated stream
route aliases confirms the declared source order and all 12 context/forwarding
expectations match the sanitized catalog cases. The regenerated
M0 capture passes `--check`. `rust-wire-parity.json` SHA-256 is
`ea23e6a3d0ee7f5066fe5f6e913487c56ec2833e92bf94e9cccfed43a976c404` and
`coverage.json` is
`0e8c8b8976c9d141df55b23c9a5380517b2872f4f6558de5da875e025df27380`; coverage
classifies these vectors as both contract-handoff and Rust-parity work still
open. `capture.py` is
`93b888f89dfbccfbb056e240baeacaa6f143e3861f57dd38971098f492c3e374`.
These vectors define the media-side handoff input; they do not prove the SDK
edge extraction or Rust worker behavior, and Kiro still needs to copy them
with the rest of the refreshed M0 fixtures and regenerate provenance.
Cross-principal denials cover scoped catalog browse, collections, identity
candidates, item detail, artwork, metadata and identity writes, plus media
control and placement/optimization policy writes. These examples do not cover
every route's authorization and provider-failure combinations.
Catalog metadata and reviewed identity writes run against temporary state, and
workflow create/list/readback uses a synthetic provider-capture definition
without dispatch or tuner hardware. HLS fixtures cover missing-session and
missing-offer outcomes, plus a successful viewer-authorized API session:
creation, master and variant playlists, segment delivery, cross-principal
denial, close, and post-close denial. The package is removed after the close
and the fixture records only sanitized route metadata and binary digests.
`hls.json` separately captures a successful synthetic 240p CPU VOD package and
validates its manifest and private segment through the production packager;
it also reserves and publishes a grant-bound durable HLS session, reopens the
index, verifies ready session metadata and package size, and denies a different
principal's lookup. These are local API and durable-index fixtures; they do not
qualify upstream Jellyfin HLS, the GTX 1660 SUPER encoder, or receiver playback.
The compatibility HLS fixture remains a denied request to a direct-play session
with no HLS package. `python3 docs/media-migration/m0/capture.py --check`
passed after regeneration, proving the current cases reproduce. The sanitized
fixture set and `PROVENANCE.json` are copied into
`capabilities/media/fixtures/m0/`; the README now marks the M0 fixture criterion
met and keeps the wider provider/receiver matrix open. The refreshed A3 map
now passes `capability_map.py --check`; the older fixture-bundle provenance and
generated contract table still need Kiro's reconciliation. Do not treat the
scenario index alone as the fixture handoff.
The [provider contract inventory](media-provider-contract-inventory.md#rust-parity-evidence-handoff)
now maps M0 evidence by provider and records remaining large/concurrent
Jellyfin catalog, live Radarr, receiver, FFmpeg/probe, event/RPC, and
durable-resource parity cases that K-media must map or explicitly defer.

The initial route-only A4 report,
`python3 tools/controller_migration/manifest_gen.py --cap media --report`,
returns 128 routes, 130 operations, zero issues, and an exact A3 route set.
The later contract review retained the same route set but surfaced 11 issues.
The operation count matches all 43 A3 media route operations plus the 87
Jellyfin-compatible handlers. The media draft represents all of them; its
route-set comparison passes, but `reviewed=0`, so this is route review
evidence rather than generated-contract sign-off. The current reconciliation plan records K-core and
K-grid as passed against `da27756`, and A4.2 as passed at `5392b05`.
K-video-streams has a generated contract and manifest at the A3 inventory hash,
with 52/52 routes represented and 12 open issues. Kiro's B1 worktree is at
`/applications/data/projects/ozma-wt/ozma-b1`, branch head `54a346847` (including
the capability API and host/workload changes); its formal handoff waits for
K-media. It targets SDK A4.3 candidate `87ddfe8` in
`/applications/data/projects/ozma-wt/sdk-a4`, while its crate dependencies
remain candidate paths under `sdk-a5` pending provenance review. The Python
capability SDK remains candidate `714476f` on
`controller-migration/b2-python-capability`, off pinned SDK `549db9b`; do not
move the pin. Keep A4.3 and B1 as candidates until the revision and conformance
handoff are verified. The working tree confirms A3 assigns
`controller/voice_seerr.py` to media and assigns `/api/v1/media/movie-watches`
and `/api/v1/media/movie-watches/{watch_id}/cancel` to voice through
`media_watch_runtime`. A3's capability map is current at controller inventory
SHA-256 `2932c913ff9460e96d1dd2b89c0c07f12aab123d5afd4218c192e8e4d1179395`.
The 38 media-owned paths, 87 Jellyfin-compatible handlers and 47
video-streams paths match that inventory. Proposed K-media inventory handling
is to retain those 87 handlers as explicit scope-bearing entries and list
provider adapters, RPC method vectors, and durable resources with fixture
coverage or an explicit deferred/out-of-scope reason. The media manifest
declares no events. Stream bytes stay on
`ozma-transport`; the media capability owns policy and control. Start
`R-media.impl` only after B1 and all consumed contracts pass; cutover still
requires G-core, P1, qualified `ozma-media-probe`, parity, shadow-read, and
single-owner rollback evidence. The generated K-media contract now removes
the video-streams served dependency, and the media manifest/index check passes.
K-media sign-off and the remaining contract issue dispositions are still open.
Do not duplicate playback or create a parallel core.

**Kiro update (2026-12-15):** P1 now passes. The final report at
`/applications/data/projects/ozma-wt/ozma-p1/ozma-controller/gate/P1-RESULTS.md`
records identical legacy, Python-worker, and Rust-worker results through one
Rust edge and a rust → python → legacy rollback under load with one owner
throughout. This clears the P1 precondition for `R-media.cut`; it does not
clear G-core, B1/K-media, library qualification, media parity, shadow-read,
or media-specific rollback gates. Preserve JSON object key order and integers
beyond 64 bits in Rust using `serde_json` `preserve_order` and
`arbitrary_precision`; NaN remains rejected on the wire. Exclusive storage
requires a fencing epoch and stop-then-start ownership hand-off. Lease
delivery, fencing, and implicit HEAD/CORS behavior are being added in A4.4;
the generic capability selector is being built as B6. Requalify media against
those contracts before cutover. The standalone `ozma-media-probe` shared
library proposal is accepted: media owns its Rust port and video-streams may
consume it. Keep the declared dependency gate until Kiro updates and validates
the generated contract and DAG to represent the library edge.

**Seerr request-feed parity (2026-12-15):** The M0 capture now includes the
Seerr newest-request bootstrap and subsequent cursor feed. Bootstrap at
request ID 41 returns no history; the feed advances through IDs 42–45 while
returning only the eligible regular movie for the configured viewer and
excluding another user's request, 4K, and inactive requests. This is
sanitized mocked-transport adapter evidence, not live Seerr qualification.

**Live Seerr cursor qualification (2026-12-15):** The configured Seerr account
passed a read-only bootstrap and continuation run through the Python reference.
Bootstrap returned a cursor with no historical items; the next poll was
monotonic and returned no new eligible viewer items. The trace contains only
GET method/path/query metadata, with no headers or API key, and the provider
was not modified. Protected report:
`/home/matt/.config/ozma/media-qualification/evidence/live-seerr-request-feed-2026-12-15.json`.
This confirms live empty-feed behavior; the M0 fixture remains the evidence for
filtering and cursor advancement over ineligible entries. Focused regressions
passed with `python3 -m pytest -q controller/tests/test_voice_seerr.py
controller/tests/test_voice_sequences.py -k 'seerr or acquisition'` (28
passed, 2 deselected).

**Live Seerr/Jellyfin discovery check (2026-12-15):** The read-only
`qualify_live_seerr_scoped_discovery.py` run found one exact Big Buck Bunny
(TMDB 10378) result in Seerr, confirmed the Seerr user's link to the configured
Jellyfin viewer, and got HTTP 200 with zero matches from that viewer-scoped
Jellyfin search. Seerr reported no existing request or availability. No
request was submitted and neither service was modified. Protected report:
`/home/matt/.config/ozma/media-qualification/evidence/live-seerr-scoped-discovery-2026-12-15.json`.
This validates live provider identity and unavailable state only; the
controller discovery route and cross-provider offer join remain unqualified by
this probe alone.

**Live controller Seerr discovery API (2026-12-15):** The actual authenticated
`GET /api/v1/media/discovery/seerr` route passed against live Seerr after a
complete full sync of the linked Jellyfin viewer into a temporary private
`MediaIndex`. It returned the exact `movie:tmdb:10378` result with
`catalog_projection=joined`, `availability=not_checked`, and zero catalog
matches, consistent with the viewer's live unavailable search. The run used an
ephemeral JWT, temporary SQLite index, and temporary app state; the index was
removed after the run. Neither provider was modified. This qualifies live
provider search through the controller route and the empty scoped catalog
join. Positive catalog/offer matching remains qualified by synthetic fixtures
only. Protected report:
`/home/matt/.config/ozma/media-qualification/evidence/live-seerr-discovery-api-2026-12-15.json`.

**Live positive Seerr/catalog/offer join through the deployed controller
(2026-12-15):** The production container initially returned 503 because its
Compose environment did not load the private Seerr key or movie-watch config;
after adding the test-only key mapping, private persisted VoiceConfig path,
and `/opt/ozma` package root, startup could load the configured runtime. The
first principal binding returned 403 and was corrected to the authenticated
qualification account's existing router principal. No credentials were
written into tracked files: the Seerr key remains in mode-600 `.env`, and the
validated mode-600 VoiceConfig is in the existing named data volume. The
repeatable
[`qualify_persistent_kodi_granted_offer.py`](../scripts/qualify_persistent_kodi_granted_offer.py)
then imported the pinned Sintel sample into the dedicated Jellyfin library,
read back TMDB 45745, obtained a ready viewer-authorized offer, and called the
actual authenticated `GET /api/v1/media/discovery/seerr` endpoint before
playback. Seerr returned one exact `movie:tmdb:45745`; the joined projection
contained the exact fresh Jellyfin provider item and matching source revision,
plus the selected ready offer with `playback_authorized=true`. Availability
remained `not_checked`, and discovery made no provider mutation. The same run
completed Kodi playback and control readback plus mpv frame/audio capture over
the HTTPS content ticket. Cleanup deleted the provider item and file, revoked
one grant, returned HTTP 404 after revocation, and left Kodi idle. A subsequent
viewer-scoped full Jellyfin sync completed with zero items; a read-only repeat
of Seerr discovery returned the exact Seerr work with zero catalog matches,
confirming the temporary item was no longer projected. Protected evidence is
the mode-600
`/home/matt/.config/ozma/media-qualification/evidence/persistent-kodi-granted-offer-2026-12-15/report.json`.
This closes positive live provider/catalog/offer joining for one movie and
deployed controller run; it does not qualify general Seerr availability or
broader catalog scale. After the cleanup full scan, the authenticated
`GET /api/v1/media/movie-watches` returned HTTP 200 with an empty list, and
Seerr discovery remained HTTP 200 with zero Sintel catalog matches. The
controller stayed healthy and no movie-watch runtime startup warning appeared.

**Migration gate recheck (2026-12-15):** I regenerated the working-tree
OpenAPI, callback graph, ownership map, and capability map in the documented
order after the Seerr reference changes. `capability_map.py --check` passed at
controller inventory SHA-256
`94478e9637f703558c30c0e8d28a1e07ecdf28654f5648540e5707a947954c12`. The
subsequent bounded Radarr pagination change updated the map to
`2932c913ff9460e96d1dd2b89c0c07f12aab123d5afd4218c192e8e4d1179395`; all
derived artifacts and M0 captures have now been regenerated at that hash.
Ownership remains 38 media paths and 87 Jellyfin-compatible handlers. At that
recheck, the read-only A4 route report returned 128 routes, 130 operations,
zero issues, and an exact A3 route set, including all 87 Jellyfin-compatible
handlers. Later K-media contract review added 11 issues; the inventory file
retains stale
controller hash `5b504329d0912e4873310925a8513af1de88dab55656b89b7a00d068fad3839e`
instead of the current map hash
`2932c913ff9460e96d1dd2b89c0c07f12aab123d5afd4218c192e8e4d1179395`.
The draft declares core `users.authenticate` and `users.get`, and a
methodless video-streams dependency; events and resources are empty. K-media
must refresh the hash, attach the approved method and provider inventories,
and record review/sign-off. Thus the formal B1 handoff and K-media have not
passed. The B1 worktree has advanced to `ab753a4e5`; its author API still
exposes no resolved lease handle. Keep this as an implementation handoff gap,
not a media-local workaround. The P1 grid pilot has now completed
in the working tree based on `controller-migration/p1-grid` at `c4b9b546`.
Its report at
`/applications/data/projects/ozma-wt/ozma-p1/ozma-controller/gate/P1-RESULTS.md`
records 42/42 fixture steps matching across legacy, Python and Rust; all
denials and unavailable-state recovery passing; Python and Rust B3 edge
comparisons passing; and a Rust → Python → legacy rollback with one live owner
maximum and no uncertain writes. The run explicitly still has known CORS and
Rust probe differences. It satisfies the grid P1 prerequisite only: B3
reports that media has no GET route served by that controller revision, so
P1 does not qualify media serving or cutover. These findings keep Rust
implementation gated on K-media and formal B1, and keep cutover gated on
G-core, served dependencies as currently declared, media parity, shadow reads,
and media-specific rollback.

**K-video-streams media-consumption review (2026-12-15):** I reviewed the
generated [`video-streams contract`](../capabilities/video-streams/contract.md)
against the imports and API handler in the A3 working tree. Media consumes
`routing.formats` (`SubtitleFormat`, `VideoFormat`),
`routing.ffmpeg_provider` (`FfmpegBuildInventory`, `discover_ffmpeg_build`),
and `routing.probe` (`ProbeError`, `probe_local_file`,
`probe_av1_rfc6381_codec`, `run_bounded_output`) from HLS packaging, Jellyfin
PlaybackInfo, and offer track enumeration. These are bounded, in-process
library operations on media-authorized local files. Media does not call
video-streams routes or RPCs, subscribe to its events, or share state with its
runtime; the capability publishes `stream.codec_changed` and subscribes only
to core topics. The contract's proposal to keep media bytes and file access
out of capability IPC is consistent with the code and the
`ozma-transport` data-plane requirement.

The contract proposes extracting those Python modules and presentation types
into a shared Rust library next to `ozma-encode`; no such shared Rust library
is present in this checkout. The B1 crate preview now exists in its separate
worktree, with formal handoff still pending. **Media review decision:** accept
that video-streams exposes no RPC to media, and accept a shared-library
boundary for these in-process probe, format, and FFmpeg-inventory operations.
Media will own the Rust port because it is the primary consumer; video-streams
can consume the same library and review the API. Keep it independent of
`ozma-encode` if needed to avoid a crate cycle (`ozma-encode` currently depends
on `ozma-media`). Preserve the existing schemas and presentation semantics,
bounded subprocess behavior, errors, and FFmpeg build fingerprints. Do not
turn file probing into an RPC or move paths or media bytes through capability
IPC.

For the crate boundary, use a standalone shared package (working name
`ozma-media-probe`) with no dependency on `ozma-media` or `ozma-encode`; media
and video-streams can both depend on it without reversing the existing
`ozma-encode` → `ozma-media` edge. Keep the API over caller-authorized local
paths and make binary selection, timeouts, output limits, and fingerprint
fields explicit. Kiro has since confirmed standalone `ozma-media-probe`,
media ownership, and no dependency on `ozma-media` or `ozma-encode`. The
generated video-streams contract now accepts it as a library consumer, and the
generated media contract no longer requires video-streams as a served
capability. Lane D replaces the earlier served gate with
`ozma-media-probe qualified`. A4.5 signed-copy verification passes, but global
manifest freshness still fails on the `capabilities/index.json` entry and
K-media sign-off is pending. Do not edit generated `capabilities/` artifacts
here. `VS-MEDIA-ROUTES` still requires keeping stream bytes off capability IPC
and routing them through the agreed data plane before video-streams cutover.

**B1.2 B5 live-manifest follow-up (2026-12-15):** Kiro added the temporary
`org.ozma.controller.video-streams` major-1, minor-0 requirement to the Python
media manifest with no RPC method list. `capability_map.py --check` and
`manifest_gen.py --check --cap media` both reported up to date at live A3 hash
`f1c5021806f7c2fcc98ee5a10deddd07df59c7c36042c3ae66db1ac95d483b07` at that
checkpoint; the later GEN-9 library/M0 update makes the contract and index
stale until regeneration. The
SIGNOFF checklist has not caught up: it still says this requirement was
removed. At B1.2 worktree head `a37db92d3`, the rerun of `b5_set` passes both tests
(full-set admission and Rust/Python agreement), and `b5_bus` passes all eight
tests, including required-call routing, denials, events, on-behalf-of, fencing
and load. The `b5_edges` rerun confirms media's imports are expressible, but
the test fails against its stale `KNOWN_NOT_EXPRESSIBLE` list; the live graph
now reports only `cameras -> core event_queue=state.events` and
`core -> identity-services users.authenticate`. Kiro can refresh
`KNOWN_NOT_EXPRESSIBLE` to those two current findings; the latter remains an
identity-services allow-list/port issue, separate from media. B5 is therefore
not fully passing yet. Keep K-media
unsigned until the SIGNOFF checklist, multi-credential contract, and remaining
review issues are reconciled. Remove the Python worker's transitional
video-streams requirement after Rust media consumes the qualified
`ozma-media-probe` library instead.

**GEN-9 GPU-order library addition (2026-12-15):** Kiro's artifact snapshot
`controller-migration/artifacts` at `5faacf73c` identifies
`controller/gpu_order.py:nvenc_child_environment` as the fifth media-to-video-
streams A3 import outside the earlier `ozma-media-probe` API. The operation is
shared execution policy, so it belongs in `ozma-media-probe`; it should not
remain a video-streams service dependency. The committed
`controller-migration/l-media-probe` crate exposes the stable public module
`ozma_media_probe::gpu_order` with `uses_nvenc`,
`ffmpeg_command_uses_nvenc`, `needs_pci_order`, and
`nvenc_child_environment`; the first, second and fourth are also crate-root
re-exports. `needs_pci_order(encoder, command)` is pure and does not inspect or
copy process environment. The environment-building helper accepts an optional
`&BTreeMap<OsString, OsString>` for deterministic tests; when absent it copies
the current process environment and sets `CUDA_DEVICE_ORDER=PCI_BUS_ID` only
for NVENC, without changing the parent. `uses_nvenc` documents that its ASCII
case-insensitive suffix check matches Python `str.casefold()` for FFmpeg's
ASCII encoder identifiers. Tests cover name and argv detection, the pure
predicate, CPU-codec no-op behavior, child environment preservation, and
non-UTF-8 argv safety. `cargo test --manifest-path
ozma-media-probe/Cargo.toml` passes 17 tests with the real-media AV1
case ignored; `cargo clippy --manifest-path ozma-media-probe/Cargo.toml
--all-targets -- -D warnings` and `cargo fmt --manifest-path
ozma-media-probe/Cargo.toml -- --check` pass. The unchanged
Python reference suite `pytest -q tests/unit/controller/test_gpu_order.py`
passes 12 tests, and the latest `python3 docs/media-migration/m0/capture.py
--check` passes with fixtures up to date. The ignored real-media probe was rerun after the GPU-order
addition with `cargo test --manifest-path ozma-media-probe/Cargo.toml
-- --ignored`; the real 10-bit AV1/RFC 6381 case passes. M0 `probe.json` now
has three deterministic GPU-order vectors
for direct encoder selection, command-line selection, and software-codec
no-op; the Rust integration test replays each and matches the child
environment and unchanged parent map. `capture.py --check` passes, all 13
copied fixtures and provenance rows verify, and the refreshed `probe.json`
SHA-256 is
`51eb906773138732a1c5f8db390ea616259ee4b4589e155dc6672d5d899143bb`.
Kiro should add the Rust module's full public API to the generated
`ozma-media-probe` library record (media imports
`gpu_order.nvenc_child_environment`; video-streams uses `uses_nvenc` and
`needs_pci_order`) and regenerate the artifacts/BLOCKERS snapshot. After
fetching origin, `origin/main` remains `d6e7d6537` and the artifact snapshot
remains `5faacf73c`; it does not yet include this library API or M0 digest.
`capability_map.py --check` passes, while
`manifest_gen.py --check --cap media` reports stale `contract.md` and
`index.json`. An isolated preview generation using a temporary copy of
`overrides.json` with the three GPU-order symbols added produced 128 routes /
130 operations, removed the `video-streams` requirement, and removed the GEN-9
library-coverage blocker; it still had the expected 12 open media issues and
`reviewed=0`. No generated artifact was written in the checkout. This confirms
the library API entry that Kiro needs to add.

The B1.2 B5 review confirms a separate edge-classification gap. In
`ozma-b12/ozma-capability/tests/b5_edges.rs`, `Model::classify` currently
accepts a cross-capability import only when the consumer `requires` the
provider; the five `video-streams -> media` imports remain in
`KNOWN_NOT_EXPRESSIBLE`. For an A2 `import` edge, B5 should classify it as a
library edge only if a library declared by the consumer replaces that exact
consumer/provider pair and `library.api[producer_module]` contains every
symbol in the edge's comma-separated `symbol` field (trim surrounding spaces).
The current graph rows are `routing.probe:probe_local_file`,
`routing.formats:SubtitleFormat,VideoFormat`,
`routing.ffmpeg_provider:FfmpegBuildInventory,discover_ffmpeg_build`,
`routing.probe:ProbeError,probe_local_file,run_bounded_output`, and
`gpu_order:nvenc_child_environment`. With those declarations satisfied, B5
should report these five as build-library edges and remove their four grouped
rows and the new GPU-order row from `KNOWN_NOT_EXPRESSIBLE`; unrelated imports
must remain checked. Do not model this build dependency as a served capability
requirement. Keep B5 unclaimed until this classifier and its live-set result
are updated. Generated `capabilities/` and
`tools/controller_migration/` remain Kiro-owned. This qualifies the library
helper, not its later Rust media worker integration.

**GEN-9 artifact follow-up (controller-migration/artifacts `5faacf73c`):**
Keep `gpu_order` in the standalone `ozma-media-probe` library; it is shared
FFmpeg execution policy used by media, not a video-streams service. The Rust
crate already exposes `gpu_order::{uses_nvenc,
ffmpeg_command_uses_nvenc,nvenc_child_environment}` and re-exports those three
functions at the crate root. Kiro's generated media contract still lists
`gpu_order.nvenc_child_environment` as an uncovered video-streams import and
the generated manifest still has the video-streams requirement. Please add
all three symbols to the generated library API, regenerate the media contract,
manifest and blockers, and update B5's edge classifier to recognize only
imports covered by that declared library API. This is the same four-symbol
library-edge issue reported earlier, with `gpu_order` as the missing fifth
Python module; it does not change the answer on the library boundary.

**Video-streams shared-library follow-up (2026-12-15):** The requested
`ozma-media-probe` branch is already committed and clean at
`controller-migration/l-media-probe` (`14991a7a0`); its stable `gpu_order`
module and crate-root exports are available there. The API includes
`uses_nvenc`, `ffmpeg_command_uses_nvenc`, and
`nvenc_child_environment`; `uses_nvenc` documents the ASCII case-insensitive
suffix behavior, equivalent to Python `str.casefold()` for FFmpeg encoder
identifiers. The environment-independent predicate
`needs_pci_order(encoder, command)` lets consumers decide NVENC ordering
without copying or reading the process environment. The original
`controller-migration/r-video-streams` (`a0790a45d`) does not yet consume the
library; use the separate integration candidate
`controller-migration/r-video-streams-media-probe` (`343aa5cc4`) as the shared
dependency reference. Kiro should update the generated media library record
and validate the exact library edges, then remove the whole-capability
video-streams requirement from regenerated artifacts. This remains blocked on
Kiro-owned generated artifacts and B5 validation; do not edit `capabilities/`
or the migration generator in this checkout.

The `controller/stream_router.py` GPU-order change in the main checkout is
ours: NVENC FFmpeg launches receive the child-only PCI-order environment. The
`fix/legacy-security-2` stream-router security patch does not include that
hunk yet, so it must be retained or reconciled when the security changes are
merged. The security branch's other stream-router edits are separate from our
GPU-order change.

**B1 author API review (2026-12-15; rechecked 2026-12-15):** I inspected the
current `ozma-capability` worktree at branch head `54a346847` and its A4.3 SDK
target `87ddfe8`. The author API already
has HTTP/JSON and WebSocket handlers, streamed request/response bodies,
`CoreClient::call`/`publish`, request receipts, `Cx::no_effect_yet()` /
`effect_starting()`, request deadlines, and `Drain`/`Unregister` lifecycle
phases. Media needs no additional capability-IPC streaming, provider-callback,
or generic job API for the initial port:

- Media video/content, HLS segments/playlists, and other media bytes must use
  `ozma-transport`; `HttpResponse::Stream` and automatic large response bodies
  travel over capability IPC and are unsuitable for that data plane. Media
  control routes can return a small authorized reference/redirect and ticket.
- Workflow, acquisition, optimization, and placement jobs remain media-owned
  durable records with media-controlled workers. B1 receipts and effect
  signals cover the HTTP/RPC admission boundary; they do not replace durable
  provider idempotency or lost-reply reconciliation. Media will stop claiming
  jobs on drain, checkpoint, and recover them from its persisted state.
- Provider callbacks are media HTTP routes with provider-side authentication
  and idempotency. `Capability::event` and `CoreClient::publish` are sufficient
  for declared controller events. `on_behalf_of` is scoped to a live request or
  WebSocket; do not retain viewer delegation for asynchronous jobs or treat a
  provider credential as viewer authority.

The concrete handoff API gap remains resource resolution at `54a346847`. The
manifest can declare storage, device, port, and network leases, but the current
author API exposes no resolved lease handle and `connect_from_environment()`
documents only the capability socket and launch handle. The B1 recheck included
the latest workload commits and their revert; none added lease resolution or
media resource provisioning. Media needs a stable capability-scoped
way to discover its granted durable metadata storage and other configured
resources (source roots, work/staging space, and eligible FFmpeg/GPU resources).
Please document the B1/B4 provisioning contract: whether resources are mounted
and exposed through named environment variables, a typed startup context, or a
core API; how resource identity and access mode are checked; and what survives
generation restart. Do not accept caller-supplied paths as lease identities or
send media bytes through `CoreClient`.

**Media's proposed provisioning contract:** Prefer a typed, generation-bound
resource grant set delivered by the host during worker launch and exposed from
the connected runtime, rather than parsing arbitrary resource paths from the
process environment. For each grant, expose the manifest lease ID and kind,
granted access mode, opaque backing-resource identity, and the host-provisioned
mount/reference where that lease kind requires one. The host must resolve the
grant from the verified manifest and current service-dispatch instance before
launch; the worker checks that requested ID, kind, and access match the
manifest, and cannot turn a caller-provided path into a lease. A narrow typed
lookup such as `connection.resources().storage("media-index", ReadWrite)`
should return a storage handle rooted at the host-mounted metadata directory;
source roots, staging space, and eligible GPU/FFmpeg devices must be separate
declared grants with explicit identity and access. Keep secret values out of
this descriptor and use the SDK's secret grant path. On generation restart,
durable contents persist only when the same logical storage lease is granted
again; generation-scoped workers, cursors, effect signals, and transient
resource ownership are recreated and must reconcile before claiming jobs.
This is the media consumer's proposed B1/B4 contract; Kiro still needs to
confirm the actual API and lifecycle semantics before implementation.

**K-media contract-method decision and draft route review (2026-12-15):**
Reviewed Kiro's `capabilities/media/manifest.draft.json` with
`python3 tools/controller_migration/manifest_gen.py --cap media --report`.
The initial route-only report gave 128 routes, 130 operations, zero issues,
exact A3 route-set equality, zero route-scope changes, and zero redundant
overrides. The later report retained 128 routes/130 operations and exact
route-set equality but added contract issues. The latest report has 12 open
issues after MEDIA-SEERR-CONFIG was added. Accept the route set: it covers
the 38 media-owned paths (43
operations) and all 87 Jellyfin-compatible handlers. Kiro may complete the
formal manifest after refreshing the inventory hash to
`2932c913ff9460e96d1dd2b89c0c07f12aab123d5afd4218c192e8e4d1179395` and
recording review. The current generated draft still says `reviewed=0`; this
review note does not itself alter or sign off generated artifacts. Retain the
38 media-owned paths and all 87 Jellyfin-compatible handlers as explicit
scoped routes. Keep stream and media payloads
on `ozma-transport`; cap ordinary control results and use pagination. RPC/HTTP
bodies above 32 KiB must use streaming under the current contract rule; defer
streamed RPC specifics until A4.4. No media bytes, raw node tokens, or
caller-supplied file paths cross capability IPC. Node access uses the core
`nodes.credential.open` / `nodes.credential.revoke` lease handles.

The agreed cross-capability method inventory is:

| Media method | Consumer and decision | Contract notes |
|---|---|---|
| `media.acquisitions.list` | Voice movie-watches handler and voice terminal | Require caller-derived principal scope; support optional work ID and bounded limit. Never accept a scope that lets the caller enumerate another principal. |
| `media.acquisitions.begin` | Voice terminal | Idempotent admission keyed by acquisition identity and principal scope; return the persisted record and whether it was newly created. |
| `media.acquisitions.transition` | Voice terminal | Enforce the existing legal state transitions and monotonic observation time; require provider request identity/evidence where applicable. Mark as effectful and reconcile ambiguous replies by reading the record. |
| `media.jellyfin.search` | Voice/media-router | Typed search (`query`, kind, bounded limit, optional descriptions); return normalized items and provider availability, not arbitrary Jellyfin response bodies. |
| `media.jellyfin.playback_info` | Voice's former raw `_jellyfin` GET for `/Items/{id}/PlaybackInfo` | Specific operation; authorize against the caller's Jellyfin user/library scope. Do not expose a generic URL/path fetch. Keep response metadata bounded and media bytes on the transport data plane. |
| `media.jellyfin.list_episodes` | Voice's former raw `_jellyfin` GET for `/Shows/{id}/Episodes` | Specific operation with bounded pagination and the same caller scope checks. |
| `media.seerr.find` | Voice terminal | Typed exact title/year matching; bounded result set. |
| `media.seerr.status` | Voice terminal and request reconciliation | Read current request/availability state for one normalized movie identity. |
| `media.seerr.request` | Voice terminal | Effectful provider mutation; preserve definite rejection vs ambiguous/lost-reply outcomes and never blindly retry an ambiguous POST. Carry caller and idempotency identity. |
| `media.seerr.requested_movies` | Voice terminal continuation poller and bootstrap | One bounded cursor feed returns the newest observed request cursor and only the authorized user's eligible movie requests. With no cursor, initialize from the current newest request ID and return no historical items; with a cursor, return only eligible items newer than it. This replaces the separate `newest_request_id` call without replaying old requests. |
| `media.jellyfin.grant_access` / `media.jellyfin.revoke_access` | Dormant media-router plugin proposal | Include as deferred methods only if K-media inventories the dormant plugin as supported scope. Keep the Jellyfin admin credential inside media; use durable idempotent grant lifecycle, least privilege, and reconciled delete outcomes. The plugin is not currently constructed in production, so these methods do not block the active voice route contract. |

Treat `jellyfin_authorization_header` and provider/value types as shared
library or SDK types, not RPC methods. `media_router.jellyfin_get` must not
survive as a generic arbitrary-path operation: replace its two observed uses
with the specific methods above. The listed calls are the media-owned
capability surface; provider credentials and provider-specific HTTP remain
inside media. Voice and plugins receive normalized, bounded results only.
The Python reference now implements the same single-method bootstrap: the
voice poller calls `requested_movies(None)` to seed its cursor without replay,
then calls `requested_movies(cursor)` for eligible updates. The separate
`newest_request_id` helper has been removed, and `seerr-feed.json` captures
both calls through the real adapter with sanitized request metadata.
The shared routing probe/format/FFmpeg library decision above is confirmed:
media owns the standalone `ozma-media-probe` Rust port, video-streams may
consume and review it, and the generated media contract now removes the served
video-streams requirement. Keep the library qualification and K-media sign-off
gates. The route set, method list, and provider inventory above are the media
review response for Kiro. The provider categories are Jellyfin
(viewer-scoped catalog, artwork, search, PlaybackInfo, direct/HLS delivery,
watch progress, library access, and share grant lifecycle); Seerr (movie
search, status, request, and request-feed reconciliation); Radarr (queue/import
observations and acquisition workflow); Kodi and other configured receivers
(launch, control, and session observation); FFmpeg/ffprobe (probe, build
inventory, and bounded transform execution); and the declared but
unintegrated synthetic tuner/workflow adapter. Tuner and recording-provider
support are explicitly deferred and are not K-media acceptance requirements:
live TV is streamed from the existing service, so no tuner method is needed.
Plex is placeholder-only, Emby is unintegrated, and generic streaming, music,
and audiobook sources are unsupported/deferred. Track provider authority,
credential scope, operation state, fixture evidence, and live gaps in the
[provider contract inventory](media-provider-contract-inventory.md); a route
or fixture does not qualify a live provider. The A3 route inventory is the 38
media-owned paths (acquisitions; catalog search/browse, collections, item,
identity, metadata, library-access and artwork; media search/discovery/control/
playback/watchlist/progress; offer selection, tracks, content/tickets/HLS;
optimization and placement policies/jobs; workflow jobs; health) plus all 87
Jellyfin-compatible handlers, including both `/emby` aliases. Kiro should
carry the method/provider inventory and refreshed controller hash into the
generated contract artifacts. The media review accepts the route set but is
not generated-artifact sign-off: the inventory hash is stale and the draft
still reports `reviewed=0`.
The stale `inventory.json` contains the path-level list but must not be treated
as the current hash-signed inventory until regenerated.

**K-media handoff recheck (2026-12-15):** I reran
`python3 tools/controller_migration/capability_map.py --check` and
`python3 tools/controller_migration/manifest_gen.py --cap media --report`.
The map check passes at the recorded current hash, and the draft still reports
128 routes, 130 operations, zero issues, exact route-set equality, and
`reviewed=0`. The route set remains unchanged after the Radarr adapter-only
source update, but `capabilities/media/inventory.json` still carries the old
`5b504329d0912e4873310925a8513af1de88dab55656b89b7a00d068fad3839e` hash;
the README also still describes the inventory, provider coverage and K-media
review as incomplete. The generated video-streams consumed-media section still
proposes putting the shared library beside `ozma-encode`, versioning it with
the SDK, and retaining the capability edge. Those statements conflict with
the accepted media-owned, standalone `ozma-media-probe` decision above.

Kiro handoff requested: regenerate the media inventory from current A3 hash
`2932c913ff9460e96d1dd2b89c0c07f12aab123d5afd4218c192e8e4d1179395`; import the
reviewed method and provider tables above; include the
working-tree-only routes and all 87 Jellyfin-compatible handlers with scopes;
map events and durable resources to fixtures or explicit deferrals; set the
media manifest review state and record media sign-off; and update the
video-streams contract plus Lane D graph to make `ozma-media-probe` a
standalone library owned by media and consumed by video-streams. Then validate
the generated contracts and dependency graph. Until those artifacts are
updated, K-media and formal B1 remain open, Rust implementation remains gated,
and the current served-dependency cutover gate stays in force. The detailed
method/provider review above is the media sign-off input; it does not imply
that the generated inventory has been signed off.

**Migration handoff refresh (2026-12-15):** I fetched `origin`; Ozma `HEAD` and
`origin/main` remain `d6e7d653728b6174a34d6c07e556f8682bbe3425`. Kiro's latest
artifact snapshot is `/applications/data/projects/ozma-wt/ozma-artifacts` at
`29636873bbf8fe59f03994096903d31ac092c2ff`. It still contains only
`manifest.draft.json` for media, with the old inventory hash and `reviewed=0`;
there is no formal media contract or manifest to sign. Running its generator
against that snapshot reports 130 handler-resolution issues and seven route
scope deltas because the source locations in the snapshot do not resolve to
the current controller tree. Do not use that report as current route evidence;
the active checkout's A3 map and manifest report remain authoritative (current
hash `2932c913ff9460e96d1dd2b89c0c07f12aab123d5afd4218c192e8e4d1179395`,
128 routes, 130 operations, zero issues, exact route-set equality).

The controller migration snapshot now records B6 as passed. The newer Rust
host worktree `/applications/data/projects/ozma-wt/ozma-b11` at
`0c6256e7aab64545471659e20ffa92fcad9aa81b` also includes ABI 1.1 register
lease grants; `CoreClient::leases()` exposes the granted resource fields, and
exclusive grants carry an epoch. This advances the earlier B1 lease-delivery
gap, but it is not the formal B1 handoff: Kiro still needs to confirm the
crate/SDK revisions, handoff semantics, and contract compatibility. Keep Rust
implementation gated on signed K-media and formal B1, and keep cutover gated
on G-core, media parity, shadow reads, and rehearsed single-owner rollback.

**K-media event and resource inventory input (2026-12-15):** The current A3
callback graph and ownership map use controller inventory SHA-256
`2932c913ff9460e96d1dd2b89c0c07f12aab123d5afd4218c192e8e4d1179395`. The
graph records media's core `users.authenticate` and `users.get_user` calls
(contract names `users.authenticate` and `users.get`), and its in-process
imports from the routing probe, format, and FFmpeg inventory modules owned by
video-streams. The graph has no media event publisher, event subscriber, or
media-owned topic. `stream.codec_changed` belongs to the video-streams codec
route; it is not a media event dependency. Voice and plugins' calls into media
remain the typed methods listed in the K-media method table above.

The current code has durable/stateful resources that must not be left implicit
as an empty manifest `resources` array. Kiro should confirm IDs, access modes,
and lease scopes in the generated contract, using this source inventory:

| Resource candidate | Source and purpose | Existing fixture / contract action |
|---|---|---|
| Media index | `OZMA_MEDIA_INDEX_PATH`; SQLite catalog, offers/grants, playback progress, acquisition records, HLS session snapshots, placement/optimization/workflow jobs and reservations. | `durability.json`, `acquisition.json`, and `hls.json` cover selected rows across reopen. Declare one fenced exclusive read-write storage lease for its single owner; extend or defer remaining table families explicitly. |
| Jellyfin compatibility state | `OZMA_JELLYFIN_COMPAT_DB`; separate SQLite user/session and playback compatibility state when the facade is enabled. | `catalog.json` proves active token/server identity persistence and revocation across runtime reconstruction with mode 0600. Refresh K-media's copied catalog fixture digest. Owner hand-off still requires B1's fenced exclusive read-write lease and stop-then-start proof. |
| HLS package root | `OZMA_MEDIA_HLS_ROOT`; private manifests, variants, and segments referenced by durable HLS sessions. | `hls.json` covers ready-session reopen, abandoned-build cleanup after 30 minutes, and expired-session/package cleanup. Startup now runs the same bounded cleanup when the index and private package root are configured; request-time cleanup remains for ongoing operation. A ready session survives process restart only when the index and package root return at the same paths and the grant and expiry remain valid. A path rebind makes the old session unusable and requires reconciliation/repackaging. Fenced lease recovery remains open. |
| Imported artwork root | `OZMA_MEDIA_ARTWORK_ROOT`; content-addressed artwork imported for the catalog facade. | Catalog fixtures exercise authorized artwork reads; migration/restore evidence covers selected backup and path rebind behavior. Declare the required storage access and map the migration/recovery fixture. |
| Source library roots | `OZMA_MEDIA_SOURCE_ROOTS` and provider path mappings; caller-authorized media files for native indexing, probe, and delivery. | Range, track, HLS, and browser fixtures cover selected files. Represent as configured read-only storage grants; paths and media bytes remain outside capability IPC. |
| Placement roots | `OZMA_MEDIA_PLACEMENT_SOURCE_ROOTS`, `..._STAGING_ROOT`, and `..._DESTINATION_ROOT`; source read, staged copy/transform, and published destination. | Placement fixtures cover reservation and local state transitions; live mount identity, lease revocation, and crash recovery still need mapping. Use separately scoped leases and keep the capacity ledger with the media index. |
| Provider credentials | Jellyfin, Seerr, and Radarr credentials configured for active adapters. | Fake-transport fixtures cover provider failures; live grants are qualified separately. Resolve credentials through core secret lease handles, not raw node tokens or caller-provided paths. |

These are contract-input candidates, not generated-manifest sign-off. Tuner and
recording resources remain deferred because live TV is streamed. B1's current
lease-grant API includes resolved resource paths and exclusive epochs, but the
media worker still needs contract-mapped lease delivery, fencing enforcement,
and stop-then-start recovery before implementation or cutover.

**Upstream baseline (2026-12-15):** The latest fetch leaves Ozma `HEAD` and
`origin/main` at `d6e7d653728b6174a34d6c07e556f8682bbe3425` (no local commits
ahead or behind). The SDK submodule remains pinned at `549db9beb5949d2d99e502ddca838de88d7c43fd`;
fetched `sdk` `origin/main` is `cb78be13565a06178239a2aeb1fd95b9e2354758`,
79 commits ahead of the pin, while the pin contains four commits absent from
that branch. The latest upstream includes the draft OzmaDS/Ozgma Data Services
profile and roadmap as well as Media IR. OzmaDS proposes a general data-service
role succeeding OzmaFS while retaining OzmaFS as its file interface; its
scoped resource identities, relationships, explicit capabilities, leases,
authority, budgets, recovery, and evidence may inform provider and media
workflow contracts. Carry these concepts into review, but keep the release
contract pinned until the newer schema and conformance changes have been
reviewed against Ozma's typed format/transform profile and qualified. Do not
move the SDK pin as part of this media implementation slice.

The fetched draft review found that upstream Media IR describes native
revisions, tracks, timelines, live-capture incarnations, provenance, and
presentation roles as a storage-graph model, but does not define a media
playback wire contract or qualify a provider. OzmaDS is broader still: it
explicitly delegates general authority to Fabric and does not require a central
catalog. These drafts support retaining media identity, provenance, and
authority as separate concerns; they do not replace Seerr request semantics,
Jellyfin viewer grants, or receiver playback receipts. Upstream also removes
the pinned `media-continuity` profile while adding Media IR, so this is not a
compatible profile rename. Keep the downstream continuity mappings and live-TV
stream behavior explicit until the SDK publishes and qualifies an equivalent
contract. Root typed format/transform projections remain local drafts behind
the pinned SDK revision.

The baseline was refreshed against `origin/main` on 2026-12-15; it remains
`d6e7d653728b6174a34d6c07e556f8682bbe3425`, matching `HEAD`. There is no root
upstream change to merge. The media implementation and this plan are local
working-tree changes on top of that baseline. Preserve them when refreshing
upstream; do not reset or clean the worktree.

## First runtime acceptance work

Follow the [P4 and S3 checklist](alpha-integration-review.md#p4-and-s3-make-media-decisions-measurable).
It separates independently testable S3 catalog identity and freshness from
P4 representation offers and receiver measurements, joining them only for
catalog playback. Local S3 acceptance now includes bounded scoped search,
atomic full-scan publication, failed-scan recovery, index backup/restore,
authorization, and 1k/10k/100k scale measurements. FFmpeg inventory parsing
and compatibility fixtures are in place. Native direct MP4 and HLS delivery
have also passed the integrated controller/browser qualification: scoped
playback, byte ranges, progress, restart recovery, track selection, and grant
revocation were exercised, alongside A/V playback through mpv and virtual
outputs. These local results qualify software paths; they do not substitute
for deployed provider or receiver evidence.

On 2026-12-15 the native direct-content path also passed with the real Sintel
trailer: a production local-library registration created a viewer-bound grant,
the production API selected and served its offer, and mpv decoded video/audio
through temporary virtual outputs while seeking, pausing, and resuming. The
grant was revoked and temporary media/index state was removed. This strengthens
the native delivery evidence with real content; deployed Jellyfin/Seerr and
receiver qualification remain separate gates.

The standalone media-router plugin now registers through `PluginContext` and
can build its configuration from the documented environment variables. Its
enabled, disabled, and unconfigured registration paths have focused unit
coverage. An isolated `PluginManager` startup test also exposed and fixed
manifest parsing that omitted required dataclass fields, so the registered
plugin now loads through the manager. The controller's active runtime still
wires the media router directly; the plugin manager is not part of production
startup, and this does not establish deployed provider acceptance.

The 2026-12-14 live preflight initially found no scoped credentials. A
dedicated Jellyfin viewer and linked Seerr account were then created and used
for live qualification: viewer-scoped catalog sync, an accepted Seerr request,
Radarr download/import into the isolated Jellyfin library, authorized source
offer discovery, authenticated stream delivery, and trailer playback through
a virtual output all passed for those runs. The full-feature offer was removed
and its catalog entry reconciled stale after qualification. Request-watch restart
recovery, lost-reply reconciliation, and expiry of the viewing intent while
the accepted acquisition remained outstanding have now also passed against
live Seerr after restarting the watcher process. A fresh Seerr request,
Radarr import, and viewer-authorized mpv playback have since passed for the
official Big Buck Bunny sample, with temporary provider state removed
afterward. The Seerr watch was replayed through
`voice_terminal.resume_movie_watches` with the explicit external-request
autoplay policy enabled in the private qualification config. The imported
acquisition was preserved across replay, the configured 30-minute authority
window admitted continuation, and the watch reached `playable` after the
virtual receiver reported advancing video. This qualifies one authorized
continuation run. A later live Seerr watch also consumed a launch-only result
from the configured Kodi 21.3 receiver and preserved the acquisition at
`imported`; its qualification-only receiver callback is documented below.
The generic catalogue receiver contract separately passed its launch-only
unit case: a matching `status=launched` receipt returns `Status.LAUNCHED` with
an explicit statement that playback is unverified, and a mismatched receipt
remains unknown. `controller/tests/test_voice_catalog.py` and the related
Jellyfin, Seerr, and pending-watch suites passed 46 tests on 2026-12-15. The
Seerr continuation test also confirms that a `Status.LAUNCHED` receiver result
leaves the acquisition `imported`; only `Status.FULFILLED` advances it to
`playable`. This first qualified the state transition with a mocked receiver.
The named receiver's live launch-only contract was qualified separately on
2026-12-15: a temporary loopback catalogue delegated `Player.Open` to the
configured lounge Kodi 21.3 for the pinned Sintel trailer, then returned only
the matching `status=launched` receipt. `play_catalog_movie` returned
`Status.LAUNCHED` and stated that playback was unverified; it did not consume
player readback. Cleanup observed the asynchronously started player, stopped
it, and confirmed zero active players. This demonstrates a real launch
acknowledgement without promoting it to fulfilment. The integrated Seerr watch
run is recorded below. Protected evidence is at
`/home/matt/.config/ozma/media-qualification/evidence/live-kodi-launch-only-receipt-2026-12-15.json`
(mode 600); the repeatable qualifier is
[`qualify_live_kodi_launch_only_receipt.py`](../scripts/qualify_live_kodi_launch_only_receipt.py).
A current-worktree regression rerun on 2026-12-15 passed 43 tests across
`controller/tests/test_voice_catalog.py`, `test_voice_seerr.py`, and
`test_voice_pending.py`, plus 27 tests in `controller/tests/test_media_router.py`.
This reconfirms launch-only receipt matching, non-advancement of acquisition
state, and Kodi's fail-closed handling when playback readback is unavailable.
The configured `MediaRouter` Kodi path still reports exact active-item
playback or an unknown outcome; the separate catalogue qualification exercises
the launch-only contract through the same live receiver.
The 2026-12-15 live continuation then exercised the Seerr request feed,
durable watch, imported acquisition, and launch-only state transition together.
The qualification created a fresh Big Buck Bunny request as the linked test
viewer, with Radarr automatic search temporarily disabled, and observed the
request in `resume_movie_watches`. It imported Blender's official 320×180
sample into the isolated Jellyfin library with TMDB identity 10378. At the
receiver seam only, a qualification callback sent Kodi `Player.Open` for that
exact file and returned `Status.LAUNCHED` on Kodi's `OK` acknowledgement; the
watcher did not use subsequent player readback to decide fulfillment. The
request's acquisition moved from `accepted` to `imported` and remained
`imported`, while Kodi independently read the sample, fetched 3,227,778 bytes
over six HTTP requests, and was stopped. A repeat on the same date created
Seerr request 2691, again observed it in the live feed, and verified the same
launch-only transition and cleanup. Cleanup removed the exact Jellyfin item,
Seerr request/media row, and
file-free Radarr movie record; the Radarr queue had no matching job, its
original search setting was restored, and Jellyfin/Kodi read back empty/idle.
This qualifies the real Seerr watch and acquisition state machine with a live
launch-only receiver result. It does not qualify a production-wired
launch-only callback: the callback was replaced at the receiver seam for this
run, while the configured `MediaRouter` Kodi adapter still requires playback
readback before it reports fulfillment. Protected evidence (mode 600) is at
`/home/matt/.config/ozma/media-qualification/evidence/live-seerr-launch-only-continuation-2026-12-15.json`;
the repeatable qualifier is
[`qualify_live_seerr_continuation.py`](../scripts/qualify_live_seerr_continuation.py).
A production configuration path now lets `resume_movie_watches` use an
explicitly configured Jellyfin catalogue and virtual-display receiver. It
requires an offer bound to the requested TMDB ID before dispatch; a matching
launch receipt is reported as unverified and leaves the acquisition imported,
while only a matching playing receipt advances it to playable. If no Jellyfin
catalogue is configured, the existing directly verified Jellyfin stream path
remains in use. Focused Seerr and catalogue regressions pass (35 tests),
including exact-work rejection and launch-only handling. The live Seerr
continuation then passed through this production-wired catalogue path on the
configured Kodi receiver. The repeatable qualifier now gives
`resume_movie_watches` a real loopback Jellyfin catalogue endpoint rather than
replacing the playback function. Its search returned the exact `tmdb:10378`
offer; its play handler sent `Player.Open` for the matching imported file and
returned only a matching `status=launched` receipt. Kodi fetched 5,193,858
bytes across six HTTP requests and was stopped after item readback. The watch
reported playback as unverified and the acquisition remained `imported`, tied
to the Seerr request ID. Cleanup deleted the Jellyfin item (HTTP 204), media
file, Seerr request and media row (HTTP 204), and file-free Radarr record;
Radarr search was restored, its queue had no matching job, the qualification
root was empty, and Kodi was idle. The protected mode-600 report is at
`/home/matt/.config/ozma/media-qualification/evidence/live-seerr-launch-only-continuation-2026-12-15.json`.
The updated repeatable qualifier is
[`qualify_live_seerr_continuation.py`](../scripts/qualify_live_seerr_continuation.py).
This closes production-wired launch-only continuation for one imported
sample and receiver. Broader receivers and sources, and the other
provider/native release gates remain open.
A verified-playing rerun of the same qualifier used
`OZMA_MEDIA_QUALIFICATION_RECEIPT_MODE=playing` and a fresh Seerr request
(2692). The watcher observed the live request, then the linked test viewer's
Big Buck Bunny item was staged and indexed in Jellyfin. The loopback catalogue
returned `playing` only after configured Kodi read back the exact item label
and an advancing video position of 3.0 seconds. The watch reported playback,
and the acquisition advanced from accepted through imported to playable while
retaining the Seerr request ID. Kodi fetched 4,931,714 bytes over eight HTTP
requests, then returned to idle. Cleanup removed the Jellyfin item/file,
Seerr request/media row, and file-free Radarr record; restored Radarr's search
setting; and confirmed an empty qualification root, empty matching queue, and
no active Kodi players. This qualifies one fresh Seerr-to-import-to-verified-
Kodi-playback continuation under the explicit 30-minute external-request
authority. The sample was downloaded from Blender's public archive and staged
manually; this run does not prove Radarr performed the file download. Protected
mode-600 evidence is at
`/home/matt/.config/ozma/media-qualification/evidence/live-seerr-playing-continuation-2026-12-15.json`.
The repeatable qualifier supports both `launched` and `playing` receipts.

A read-only Radarr preflight after this run reported Radarr 5.21.1, an enabled
SABnzbd client, zero enabled indexers out of one configured indexer, and 46
queue rows (32 completed, 14 paused); the dedicated qualification root remains
accessible. No downloader or indexer setting was changed. The Kodi
continuation used a SHA-pinned sample downloaded directly from Blender and
staged into the isolated library. Treat actual Radarr search/download as a
separate qualification: current indexer state cannot discover the test title,
and globally resuming the shared downloader could release unrelated paused
jobs.
A current repeat of the five voice catalogue, Jellyfin, pending-watch, Seerr,
and sequence suites passed 48 tests on 2026-12-15. The expanded selection adds
the complete current Jellyfin and voice-sequence cases; it remains local
regression evidence.
First-frame timing and independent A/V drift were later measured with JMP's
native MPV backend on a separate scoped Jellyfin sample. A separate W3C Sintel
trailer also passed in JMP's native MPV player after loading its installed
extension through a loopback workaround. An initial full-feature JMP attempt
failed with “Unable to find a valid media source to play.” A later retry
passed in the native MPV player after initializing the installed extension
through a loopback host and CDP preload. The normal packaged `file://`
extension startup remains unqualified and needs a client-side fix.
The Pi 5 running Kodi 21.3 was idle on the latest readback. A fresh LAN test
used the existing non-admin Jellyfin qualification viewer's `PlaybackInfo`
source and HTTP authorization header to open the Sintel trailer through
Kodi's raw JSON-RPC channel over the SFFPC SSH hop. Kodi reported a video
player advancing to 4.35 seconds; after stop, it returned to zero active
players. The exact Jellyfin item and file were removed (item readback HTTP
404), and the viewer token was logged out. The protected report is at
`/home/matt/.config/ozma/media-qualification/evidence/kodi-live-playback-2026-12-14/report.json`.
This proves one viewer-authorized Jellyfin stream reached Kodi on the LAN; it
did not use an Ozma playback grant or the configured Kodi HTTP adapter, capture
a decoded frame, or read back the TV's HDR mode. Those receiver and HDR gates
remain open.

The real optimized AV1/AAC candidate was also served from a host-restricted
one-file LAN endpoint to the same physical Kodi receiver. Kodi acknowledged
open, fetched 7,156,120 bytes, and advanced through 5.00 seconds at normal
speed; the pinned input is independently verified as 1080p AV1 Main. Kodi's
file item exposed empty stream details, so this qualifies receiver fetch and
advancing playback without proving decoder selection, decoded-frame quality,
audio, or HDR signaling. The qualifier records the player ID after matching
the exact source and stops that player by ID if Kodi later omits its file URL;
cleanup returned Kodi to zero active players. Protected evidence and the
scope limits are recorded in the [format/transform matrix](media-format-transform-matrix.md).

A later full-feature playback check re-downloaded the same Creative Commons
Sintel 720p source from Blender's public distributor, verified its published
MD5, and imported it through Radarr's manual-import command into the dedicated
qualification root with Radarr search disabled. After Jellyfin indexed the
movie, the linked test viewer's MediaBrowser token obtained one direct-play
PlaybackInfo source and a 1,024-byte HTTP 206 stream range. A named mpv 0.37.0
client then streamed the 681,285,280-byte H.264/MKV feature from Jellyfin to
Xvfb and the `media_virtual` PipeWire sink. The authenticated start event was
accepted (HTTP 204), and Jellyfin reported the session under the mapped viewer.
mpv decoded a 1280×544 frame, sought to 8.38 seconds, held pause, resumed to
9.33 seconds, and stopped; the viewer had zero remaining sessions. The sink
capture measured RMS 1,286.1; 56 mpv A/V-sync samples reported zero offset.
This qualifies viewer-authorized full-feature playback after a Radarr import
in mpv. This repeat used the official direct source rather than a new Seerr
request; a later fresh-request continuation through Kodi is recorded above.
A later native-client qualification is recorded below and in the format
matrix: Jellyfin Media Player's MPV backend played a scoped live Jellyfin
direct-play sample, with first-frame timing and independent audio/video event
timing captured. Cleanup removed the Radarr movie record and
feature file. Jellyfin's completed library scan retained a stale metadata row,
so the exact test item was then deleted with `DeleteFileLocation=false`; the
viewer API returned HTTP 404 for that item and zero Sintel results. The
qualification media root is empty, the temporary archive and playback copies
were removed, and no active Seerr Sintel request remains. SABnzbd was not
resumed or modified.

A follow-up named-client attempt on 2026-12-14 used the already running
Jellyfin Media Player and its currently open qualification-item details page.
The player did not start and Jellyfin Web displayed “Playback failed due to a
server error”; the item had already been removed during the earlier cleanup.
The qualifier's stop/readback path also could not verify session cleanup after
that server error. The local split proxy sends Jellyfin API calls to the Ozma
controller at `127.0.0.1:18765`, where no process is listening; direct Jellyfin
on `127.0.0.1:8096` responds, but the client-facing proxy returns HTTP 502 for
API and `/Sessions` reads. A root-owned loopback controller start reached its
API, but did not enable the Jellyfin compatibility facade, so Jellyfin routes
returned 404; the current fixture lacks the required Ozma authentication and
private compatibility database configuration. The controller was stopped
after this check. Starting it as the qualification user is also blocked by
existing root-owned `users.json` and `cloud_backup` state. This is a failed
stale-item probe, not playback evidence.
This specific stale-item attempt contributes no playback or cleanup evidence.
Separate later Jellyfin Media Player checks succeeded with freshly indexed
samples, as recorded below. At that point, playback of the Radarr-imported full
feature, continuation authority, named-client first-frame timing, and A/V drift
were still open then. The later standalone-mpv run closed viewer-authorized
full-feature playback after Radarr import; the native JMP sample recorded
near the top now supplies first-frame and independent drift evidence. A
separate JMP attempt for the imported feature failed and is recorded below.

A later isolated client qualification on 2026-12-14 added a dedicated
least-privilege Ozma member and bound the qualification catalog, router, and
watch mappings to that user. Its MediaBrowser facade database and credentials
remain under the private qualification directory. The compatibility login
resolved the member's two library views, and registering the public W3C Sintel
trailer in the isolated native-media root produced one playable item. The
trailer was stream-copy remuxed with explicit BT.709 color metadata because
its original color range was unknown and the pinned client's profile excludes
Dolby Vision; the format matcher correctly withheld direct play while that
fact remained unknown. `qualify_jellyfin_compat_api_client.py` then passed
against Jellyfin Media Player 1.12.0: one direct-play source, MP4, and a
1,024-byte range response with HTTP 206. Visible Play used the client's HTML
video player, advanced, sought to 8 seconds, paused, resumed, and stopped with
zero active sessions. A frame callback reported the first 854×480 frame at
about 648 ms (expected display time about 647 ms); 75 frames were presented
over the following three seconds with zero reported drops. Audio captured
from the dedicated `media_virtual.monitor` during playback measured −20.6 dB
mean and −0.9 dB peak. The temporary file and directory were removed, a local
rescan published zero items, the offer had no active grant, the compatibility
API returned zero items and sessions, and the test tokens were logged out or
revoked. This qualifies a registered native sample in the named client. The
native MPV player, measured A/V drift, and full-feature playback were still
open at that point. Later runs qualified JMP's native MPV player and
independent A/V event timing on a separate synthetic Jellyfin sample, as
recorded below and in the format matrix. A later standalone-mpv run qualified
viewer-authorized full-feature playback after Radarr import; a later JMP
attempt on that feature failed to find a valid media source, as recorded below.
The controller was stopped after this earlier sample qualification, and
SABnzbd was left untouched.

**Credential preflight update:** A later check found that the private
qualification fixture still contains Jellyfin viewer credentials and a Seerr
API key, but the earlier probe sent `X-Emby-Token` directly and did not use
Jellyfin's `Authorization: MediaBrowser ... Token=...` scheme. It therefore
misclassified valid Jellyfin credentials as HTTP 401. The password-auth test
also lacked the complete MediaBrowser authorization header. These results do
not establish revoked credentials or missing admin access. The running
Jellyfin Media Player page points at the local proxy but has no authenticated
user ID, so it cannot supply a reusable session. Separately, the loopback
qualification facade authenticated its private Ozma member and returned
`/Users/Me` successfully; the temporary token was revoked and the facade was
stopped afterward. The earlier Seerr/Radarr
download/import and cleanup evidence remains historical and valid for that
run: its exact request, Radarr record, imported file, Jellyfin item, playback
grant, and catalog entry were removed and read back as absent. SABnzbd remains
globally paused. NeMo remains active on the GTX 1660 SUPER and Whisper remains
off.

**Jellyfin/Seerr credential and temporary-media qualification (2026-12-15):**
The existing mode-600 fixture authenticated the named Jellyfin viewer with
HTTP 200, and `/Users/Me` matched the configured viewer ID. Seerr returned
HTTP 200 for status and the linked test account; its Jellyfin user ID matched
the fixture viewer. A SHA-256-verified 4,372,373-byte Sintel trailer was
downloaded to the isolated qualification root, indexed, and found exactly once
through the viewer's scoped catalog. Cleanup deleted the exact Jellyfin item
(HTTP 204), refreshed the library, and confirmed zero admin search matches,
the file absent, and the qualification root empty. This revalidates the
credentials and temporary sample lifecycle, but does not create a new Seerr
request or prove a Seerr-to-Radarr download in this run. Protected evidence:
`/home/matt/.config/ozma/media-qualification/evidence/jellyfin-seerr-test-media-2026-12-15/credential-and-sample-cleanup.json`
(mode 600).

**Latest integrated local playback qualification (2026-12-14):** A fresh
`qualify_native_media_controller_browser.py` run completed without HLS encoder
or GPU-index overrides. `configured_hls_video_encoder()` therefore selected
`h264_nvenc` on GPU 0, and the package worker set `CUDA_DEVICE_ORDER=PCI_BUS_ID`
for the FFmpeg child. Chromium 159.0.8154.6 completed controller-backed HLS
playback, recovering from HTTP 503, connection reset, timeout, and a 12-second
segment stall, then downshifted to 240p under the emulated 32 KiB/s link. Track
switching preserved position; restart resumed at 17.40 seconds. The run also
passed direct MP4 range seek and mpv virtual-output playback (446.03 Hz, A/V
p95 8.9 ms, max 13.5 ms), native `mov_text` rendering (3,516 changed caption
pixels; 3,028 ms progress), fatal manifest/demux cleanup, and grant revocation.
It recorded 114 successful media API responses out of 127, with expected
authorization denials. Combined with the contemporaneous process-to-UUID
NVENC check above, this qualifies the synthetic controller/browser HLS flow
on the 1660 SUPER; it does not qualify live Jellyfin, a physical receiver,
LAN operation, broad source coverage, or sustained capacity.

A fresh rerun against the current worktree also completed with
`OZMA_MEDIA_HLS_VIDEO_ENCODER`, `OZMA_MEDIA_HLS_GPU_INDEX`, and
`CUDA_DEVICE_ORDER` unset in the parent environment. The configured default
path exercised the PCI-ordered `h264_nvenc` worker. Chromium browsed a
51-item viewer-scoped catalog (53.0 ms API, 57.6 ms visible), restored a
hash-verified relocated index and artwork, completed authenticated direct
range seek, and recovered HLS playback from HTTP 503, connection reset,
timeout, and a 12.1-second segment stall. It downshifted to 240p at 32 KiB/s,
switched tracks, resumed after controller restart at 17.40 seconds, rendered
the native subtitle (3,516 changed caption pixels), and denied later segment
reads after grant revocation. mpv virtual-output playback measured 446.03 Hz
audio with A/V p95 8.9 ms and maximum 13.5 ms. The run recorded 115 successful
media API responses out of 128, including expected authorization denials. The
qualification process exited, left no qualification movie under the source
root, and restored the prior GPU memory state (3,021 MiB free on the 1660 SUPER
with NeMo active). This is local synthetic integration evidence; provider,
LAN, physical receiver, and sustained-capacity gates remain open.

**Latest local hardware qualification (2026-12-14):** FFmpeg's default CUDA
device enumeration does not match `nvidia-smi` on this host: FFmpeg GPU 0
resolves to the RTX 3090 and FFmpeg GPU 1 to the GTX 1660 SUPER. Setting
`CUDA_DEVICE_ORDER=PCI_BUS_ID` for FFmpeg children aligns the indices, making
FFmpeg GPU 0 the 1660 SUPER as shown by `nvidia-smi` GPU 0. The HLS packager
and explicit NVENC transform verification/execution set this environment in
code. A follow-up launch-path audit added the same PCI-order child environment
to CodecManager's synchronous and asynchronous probes, StreamRouter FFmpeg
launches, and display-capture NVENC probes and workers. The shared helper
preserves other child environment values and leaves the parent unchanged.
Focused verification passed 48 tests across GPU ordering, FFmpeg transform
execution, and HLS packaging; affected modules also compile. NVENC also
receives a bounded GOP and forced IDR keyframes; the
previous forced-keyframe schedule alone produced one eight-second segment.
A real 640×360, eight-second H.264/AAC source encoded through the HLS packager
on the 1660 SUPER into verified 360p and 240p H.264/AAC variants, each with
two four-second segments. The package inventory revalidated, and mpv played
the HLS master to an Xvfb display and PulseAudio null sink to completion.
This qualifies one synthetic HLS profile and local virtual output, not a broad
source matrix, sustained encoder capacity, live provider delivery, LAN, or a
physical receiver. After restoring NeMo, the short HLS encode, package
revalidation, and virtual-output playback passed again with NeMo active and
3,021 MiB free on the 1660 SUPER. The media/Jellyfin/routing regression passed
886 tests. A current-state recheck encoded a 12-second 640×360 H.264 sample
with NeMo active. `nvidia-smi` mapped the running FFmpeg process to the GTX
1660 SUPER UUID (GPU 0); `ffprobe` verified the output, and the temporary
file was removed. This confirms PCI-ordered GPU selection still works under
the current NeMo load without expanding the qualified source or capacity
matrix. In the same memory state, `qualify_nvdec_virtual_output.sh` passed its
H.264 profile on the 1660 SUPER: the MPV log identified the NVIDIA renderer
and NVDEC `cuda[nv12]` surfaces, the test region measured 255.0/255, and the
virtual sink captured 439.96 Hz at RMS 8,372.6. Seek/pause/resume reached
8.00/8.00/8.50 seconds; 49 A/V samples measured 6.4 ms p95 and 10.8 ms
maximum. The HEVC Main 10 NVDEC profile also passed with NeMo active: `ffprobe`
confirmed `yuv420p10le`, the MPV log showed the GTX 1660 SUPER renderer and
`cuda[p010]` decode surfaces, the test region measured 255.0/255, and virtual
audio measured 439.67 Hz at RMS 8,479.1. Seek/pause/resume reached
8.00/8.00/8.50 seconds with 51 A/V samples at 6.4 ms p95 and 10.8 ms maximum.
The default audio sink remained unchanged.
NeMo Speech was restarted and is active; the `wyoming-faster-whisper` container
remains exited (137) and Whisper stays off. During encoding with NeMo stopped,
the 1660 SUPER reported 5,183 MiB free of 6,144 MiB; after restarting NeMo,
the latest check reported 3,021 MiB free.

**NVENC launch-path audit (2026-12-15):** Added shared
`controller/gpu_order.py` child-environment logic and applied PCI bus ordering
to `CodecManager` sync/async NVENC probes, `StreamRouter` FFmpeg launches,
display-capture probes/workers, HLS packaging, and verified routing transforms.
Software encodes retain the inherited environment; NVENC children copy it and
override only `CUDA_DEVICE_ORDER`, leaving the controller process unchanged.
Focused verification passed 52 tests, including launch-call assertions for the
codec probes, stream router, display-capture probe, CodecManager GPU selection,
and the existing HLS and routing executor suites; all changed Python modules
compile. A separate 120-frame synthetic H.264 encode through CodecManager
generated `-gpu 0` under PCI ordering, completed successfully, and was
attributed by `nvidia-smi` to the GTX 1660 SUPER UUID. FFprobe verified H.264
640×360/120-frame output; the temporary file was removed. NeMo stayed active
and Whisper stayed off. The detailed result is in the
[format and transform matrix](media-format-transform-matrix.md).

This added a shared controller module and changed the A3 inventory. The live
controller inventory is now
`f1c5021806f7c2fcc98ee5a10deddd07df59c7c36042c3ae66db1ac95d483b07`; the
checked-in capability map still records `434842ec…`, so
`capability_map.py --check` and `manifest_gen.py --check --cap media` now
correctly fail stale-inventory validation. The M0 capture remains replayable.
Kiro needs to classify the shared `gpu_order` module in A3 and regenerate the
map and K-media artifacts after the route inventory is reconciled. K-media
remains unsigned; do not treat the earlier green manifest check as current.

A real-source hardware transcode was then qualified with NeMo active. The
SHA-256-verified 4,372,373-byte Sintel trailer was decoded with CUDA and
transcoded through `h264_nvenc` on FFmpeg GPU 0. `nvidia-smi` attributed the
FFmpeg PID to the GTX 1660 SUPER UUID, confirming the PCI bus ordering in this
run. `ffprobe` verified 854×480 H.264/yuv420p video and AAC audio in the
22.016-second output. mpv played that output to Xvfb and a temporary
PulseAudio null sink, captured a decoded frame and 1,703,936 bytes of audio
(RMS 3,235.04), and passed seek/pause/resume; 58 mpv A/V samples reported
8.9 ms p95 and 13.5 ms maximum. The system default sink remained unchanged;
the temporary source/output and sink were removed. NeMo remains active and
Whisper remains off. Protected evidence is at
`/home/matt/.config/ozma/media-qualification/evidence/real-source-nvenc-virtual-output-2026-12-15/report.json`.
This qualifies one real-source transcode and virtual-output profile; sustained
capacity, other source formats, LAN delivery, and physical receiver output
remain open.

The deployed controller previously had no NVIDIA runtime, so its bundled
FFmpeg exposed `h264_nvenc` but failed to load CUDA. Compose now enables the
NVIDIA runtime, PCI bus ordering, and HLS GPU index 0 while pinning CUDA
visibility to the GTX 1660 SUPER UUID. This host's NVIDIA runtime exposes the
NVENC capability nodes only when `NVIDIA_VISIBLE_DEVICES=all`; the CUDA UUID
pin keeps controller CUDA work on the requested card. After recreating the
controller, [`qualify_controller_container_nvenc.py`](../scripts/qualify_controller_container_nvenc.py)
encoded one 640×360 H.264 frame to FFmpeg's null muxer. The container log
identified CUDA device 0 as the GTX 1660 SUPER and reported NVENC support.
Then [`qualify_controller_container_hls_nvenc.py`](../scripts/qualify_controller_container_hls_nvenc.py)
ran the production HLS packager inside that deployed image on a generated
12-second H.264/AAC fixture. It atomically published and verified 360p and
240p variants with six two-second segments each (2,288,754 package bytes).
mpv played the package to an Xvfb display and temporary virtual audio sink;
the capture contained a 640×360 decoded frame, seven active 440 Hz audio
windows, and 57 A/V samples at 8.9 ms p95 / 13.5 ms maximum. Seek, pause,
and resume passed (start 4.65 s, seek 4.00 s, paused 4.02 s, resumed 4.52 s).
A fresh rerun on 2026-12-16 at 04:44 local revalidated the package and
playback. mpv captured a 640×360 decoded frame with luma standard deviation
81.1, six active 440 Hz windows, and 58 A/V samples at 8.9 ms p95 / 13.5 ms
maximum. The system default sink was unchanged. The package, generated source,
and virtual sink were removed;
controller health returned HTTP 200. Protected mode-600 reports are
`/home/matt/.config/ozma/media-qualification/evidence/controller-container-nvenc-2026-12-15/report.json`
and
`/home/matt/.config/ozma/media-qualification/evidence/controller-container-nvenc-2026-12-15/hls-vod-report.json`.
The companion `qualify_controller_container_nvenc.py` rerun at 04:45 local
confirmed the current inventory order: GPU 0 is the GTX 1660 SUPER at PCI
`00000000:29:00.0`, and GPU 1 is the RTX 3090 at PCI `00000000:2F:00.0`.
Container FFmpeg selected `h264_nvenc` on GPU 0 and encoded one frame to the
null muxer; the controller health endpoint returned HTTP 200. The exact
GPU/FFmpeg log is retained in the first report above.
This qualifies deployed-container HLS publication and virtual-output playback
on the requested GPU for one synthetic profile. Real-content playback,
physical receiver behavior, and sustained capacity in the deployed container
remain open.

A read-only runtime recheck on 2026-12-15 found NeMo's local health endpoint
returning HTTP 200, with its process assigned to the GTX 1660 SUPER UUID
`GPU-e88e2536-789f-8b56-b2c0-db9e1197497b`; no exact-name Whisper process or
running Whisper container was present. The current `nvidia-smi` listing places
that card at index 0 and the RTX 3090 at index 1. Protected mode-600 evidence:
`/home/matt/.config/ozma/media-qualification/evidence/nemo-gtx1660-whisper-off-2026-12-15.json`.
This is a point-in-time service/device check and does not measure concurrent
transcode capacity.

**Live Jellyfin Media Player native-MPV and timing qualification
(2026-12-14):** A synthetic 20-second H.264/AAC Matroska probe was indexed in
the isolated Jellyfin qualification library and played as a scoped viewer in
Jellyfin Media Player 1.12.0. The visible player was `MPV Video Player`, the
provider session reported `DirectPlay`, and the playback qualifier passed
seek, pause, resume, stop, and zero-session cleanup. The packaged app's
extension path initially failed (`net::ERR_UNKNOWN_URL_SCHEME` when the
remote web client tried to load its `file://` plugin). For this qualification,
a loopback-only HTTP host served the installed plugin scripts and a CDP
preload selected that URL before the web client initialized.

The Xvfb display was captured at 1280×1024/30 fps and audio was captured
separately from `media_virtual.monitor`; the recorded capture start offset
aligned the two files. The first full video frame appeared within 300 ms of
the visible Play click (approximately 200 ms, with about ±50 ms capture-start
and frame-quantization uncertainty). Seven distinct visual marker/tone pairs
were detected. Audio followed the corresponding video marker by 33.3 ms p95
and 33.3 ms maximum; virtual audio RMS was 0.07037. JMP's stream alone was
routed to PipeWire sink `media_virtual` (11853); the HDMI system default did
not change. The session ended with zero active item sessions. Cleanup removed
the fixture file and directory, rescanned Jellyfin, deleted the exact stale
item row, and verified zero viewer search results, zero sessions, and an empty
qualification media root. Private captures and the measurement report are in
`/home/matt/.config/ozma/media-qualification/evidence/jmp-native-mpv-avsync-2026-12-14/`.
This qualifies one live-provider synthetic native-MPV profile; the extension
bootstrap workaround is not a fix to the packaged JMP startup. At that point
the imported full feature, LAN, Kodi, and physical receiver remained open; a
later full-feature JMP retry passed under the same loopback workaround.

The public W3C Sintel trailer was then staged in the same isolated library.
The first Play attempt was invalid: after changing only the URL hash, the page
showed Sintel while its in-memory Play action still requested the deleted
synthetic item's ID and received HTTP 404. A full app reload corrected the
stale route. Jellyfin returned HTTP 200 for the real item's PlaybackInfo and
accepted playback start with HTTP 204. JMP's HTML player advanced, sought to
8.44 seconds, paused at 8.61, resumed at 9.58, and stopped with zero active
sessions; its 44.1 kHz stereo `media_virtual.monitor` capture measured RMS
1,017.67 and peak 12,103.

After that full reload, the native MPV plugin was not registered because the
packaged `file://` extension URL failed. Loading JMP's installed extension
scripts from the loopback HTTP host through its initialized script loader
registered MPV Video Player. A fresh Play selected `MPV Video Player`, advanced
the real H.264/AAC trailer, sought to about 8.7 seconds, remained paused, resumed
to about 9.7 seconds, and stopped with zero active sessions. Xvfb capture shows
the visible Sintel frame at the seek position. The 44.1 kHz stereo virtual
capture measured RMS 1,052.89 and peak 12,098; the HDMI default sink remained
unchanged. This qualifies real-source playback in the named client's native
MPV player for one short provider-backed sample. The bootstrap remains a
workaround for packaged-client startup. Cleanup removed the trailer and exact
Jellyfin item; readback found zero viewer search results, zero sessions, and
an empty qualification media root. No Seerr/Radarr request was created. The
imported Radarr full feature had not yet been attempted in JMP at that point.
Private reports, display
capture, and audio captures are in
`/home/matt/.config/ozma/media-qualification/evidence/jmp-native-mpv-avsync-2026-12-14/`.

Older entries below that report failed attempts before the PCI ordering and
GOP fixes; they are historical and superseded for this profile.

## Current implementation approach

Keep the fetched root baseline at `d6e7d653728b6174a34d6c07e556f8682bbe3425`;
it is already the current `origin/main`, so there is no upstream delta to
merge. The SDK submodule is pinned at
`549db9beb5949d2d99e502ddca838de88d7c43fd`, while fetched `sdk` `origin/main`
is `cb78be13565a06178239a2aeb1fd95b9e2354758`. The fetched Media IR and
OzmaDS draft review is recorded above. Preserve their useful distinctions
between native revisions, tracks and timelines, live stream incarnations,
provenance, previews, and access-bound presentation when shaping the Ozma media
graph and fulfilment APIs. Keep local SDK work behind the existing pin until
the format, transform, continuity, and conformance contracts are ready for an
intentional release.

Phase 8 now has an operator-invoked native library scan, native-only catalog
startup, root-bound direct and HLS delivery, Chromium resume after controller
restart, and native HLS subtitle rendering after removing the provider
adapter. It also denies a subsequent native HLS segment read after grant
revocation. Native identity review now lists fresh, exact-ID candidates in the
bound viewer's catalog and lets the operator open a matching item to inspect
or correct its identity. The integrated Chromium qualifier deliberately
created a cross-work ID collision, surfaced the matching provider item, then
corrected the native item's ID and verified the work and offer separation.
The integrated Chromium qualifier now reviews a second native asset with a
separate reviewed external ID and verifies that its ready offer is rekeyed to
the reviewed work while local provider facts stay unchanged. This closes
multi-item local review and correction for two native assets, including the
collision case. A separate 2026-12-14 Chromium run browsed and searched the
actual controller UI against 100,000 synthetic catalog rows, including cursor
pagination and the final item; the HTTP search took 44.0 ms and the result
appeared in 48.8 ms. The full integrated qualifier now also passes at that
catalog size, including both reviewed native assets, controller restart,
direct/HLS playback, and revocation. Its tail search took 45.1 ms at the API
and 49.6 ms to appear in Chromium. This remains a synthetic single-run result,
not representative provider payload, sustained load, or a latency distribution.
The 2026-12-14 100,000-item browser rerun also assigned one synthetic catalog
row the identity under review. The UI showed three exact-identity candidates,
opened the intended catalog row for inspection, then corrected the native
item's identity and verified the candidate, work, and offer relationships.
The final-item search took 44.9 ms at the API and 49.6 ms to appear in
Chromium. This remains synthetic single-run evidence; provider-shaped data,
sustained load, and a latency distribution remain open.
The qualifier also injects an HTTP 503, a 360p connection reset, and a 240p
timed-out request on adjacent HLS segments. Hls.js recovered all three and
kept the durable session active. An integrated rerun delayed a 240p segment
response for 20 seconds; the browser recovered, advanced playback, and
retained the durable session. Isolated 5% and 10% random packet-loss profiles
pass with observed drops, including 20 seconds at 10%, and five-, ten-,
twenty-, and thirty-second 100% loss profiles also recover. Broader real
network profiles, additional hardware decoder profiles, realistic-library
performance, and separate-host recovery remain open. The integrated
browser gate also corrupts a replacement session's
HLS master playlist after a track handoff. The UI reports the fatal
`manifestParsingError` and closes both the failed replacement session and the
prior session awaiting handoff. Arm this interception before initiating the
handoff and bind it to the first new session path; the browser may request the
playlist before the test observes the session-creation response. The browser
also receives deliberately invalid HLS transport-stream segments and verifies
fatal demux-error cleanup. Continue with additional hardware decoder
profiles, real codec incompatibility, longer and real network stalls, and
separate-host recovery.
Keep the deployed provider and physical
receiver gates independent until their environments are available.

A fresh integrated native controller/browser qualification passed on
2026-12-16 after atomic native-library publication was added. Chromium
159.0.8154.6 searched the 51-item viewer-scoped catalog (56.0 ms API, 60.1 ms
visible result), completed direct-content byte-range seek and progress
persistence, rendered the native subtitle, switched tracks, downshifted HLS,
and resumed at 17.43 seconds after controller restart. Hls.js recovered from
HTTP 503, connection reset, timeout, and a 20-second segment stall. A separate
packet-level `netem` pass below tests delay/jitter and constrained throughput on
the HLS byte path; household-network and longer-disruption cases remain open.
Fatal malformed-manifest and transport-stream cases closed the associated
durable sessions; grant revocation denied later segment requests. mpv played
authenticated controller content through Xvfb and a virtual sink (446.03 Hz
audio, 8.0 ms p95 / 12.2 ms maximum reported A/V offset). The subtitle changed
3,516 caption-region pixels and persisted 3,019 ms of progress. The run
recorded 117 successful media API responses out of 130, with expected
authorization failures. This is local integration evidence, not live
Jellyfin/Seerr, representative library scale, LAN, or physical receiver
qualification.

After the HLS encoder-profile wiring, a fresh 2026-12-14 run of
[`qualify_native_media_controller_browser.py`](../scripts/qualify_native_media_controller_browser.py)
passed with the `libx264` CPU override (the default at that time). It again
recovered the isolated index/artwork restore, direct MP4 byte-range seek, Chromium HLS playback and
track selection, adaptive downshift, controller restart/resume, transient HLS
recovery, fatal-manifest/demux cleanup, and grant-revocation denial. Chromium
rendered the selected native subtitle (3,417 changed caption pixels; progress
saved at 3,021 ms); mpv virtual output measured 446.03 Hz audio with 8.9 ms
p95 and 13.5 ms maximum reported A/V offset. The run recorded 116 successful
media API responses out of 129. This verified the CPU HLS override after
adding NVENC configuration; it did not exercise NVENC. The later bounded
NVENC encode and HLS playback results are recorded in the hardware
qualification sections below. The live provider, LAN, and physical receiver
remain open.

The 2026-12-14 virtual-output replay confirms bundled audio playback on the
local PipeWire path. A fresh run of
[`qualify_bundled_audio_virtual_output.sh`](../scripts/qualify_bundled_audio_virtual_output.sh)
played all four bundled FLACs to a temporary PipeWire/PulseAudio null sink;
the captured stereo PCM RMS values were 3,465.9, 782.9, 6,446.6, and 6,654.5
(peaks 29,175, 3,227, 29,138, and 32,768). The 4.0 `thunderstorm.flac` also
reached the stereo sink. Artifacts: `/tmp/ozma-bundled-audio.QXBSLd`. This
confirms local playback only; it does not close source-specific channel
mapping, controller/provider delivery, or physical receiver gates. Continue
with provider-backed qualification once the dedicated scoped viewer and
principal mapping are provisioned, while retaining separate gates for
clean-host recovery and physical receiver evidence. The integrated
controller/browser qualifier now also
selects an embedded subtitle on a registered `ozma-local` offer and verifies
visible caption changes in Chromium and reviews a native asset's external ID
in the Media UI before playback. Next, cover other native-offer browser
failures, representative provider payload and sustained load, movie/series
metadata from a scoped provider library, and separate-host recovery
qualification. Preserve the root
and SDK pins recorded above until the SDK media drafts have been reviewed
against the current typed profile and
conformance requirements.

Keep the media-router plugin registration contract covered at its host
boundary. Its entry point accepts the normal `PluginContext`, honors
`OZMA_MEDIA_ROUTER`, and reads provider configuration from the environment;
the isolated manager loader now resolves the manifest and registers it.
Production startup still uses direct wiring, so keep this as packaging-path
qualification rather than a deployed integration claim.

Phase 7 has started with `controller/jellyfin_compat.py`, a bounded
MediaBrowser authentication facade: public server info, named-user login,
opaque expiring/revocable tokens stored as hashes in a private SQLite file,
current-user/self lookup, and logout. It is now wired into the controller behind
`OZMA_JELLYFIN_COMPAT=1`; enabling it requires Ozma authentication and a
named-user manager, and `OZMA_JELLYFIN_COMPAT_DB` must select an absolute
private database path. Compatibility tokens bind to one Ozma user, are accepted
only on the compatibility routes, and cannot authorize `/api/v1`. Focused
integration qualification covers login failure/success, token persistence and
revocation, self-only user lookup, private database permissions, and denial on
the controller API surface in
[`tests/unit/controller/test_jellyfin_compat.py`](../tests/unit/controller/test_jellyfin_compat.py).
The compatibility surface now also projects `/Users/{id}/Views` and bounded
`/Users/{id}/Items` listing/search/detail routes from the authenticated viewer's
catalog scope. Item and view IDs are stable UUIDs bound to the user and
principal scope. The projection allowlists catalog metadata and omits provider
paths, source records, and external URLs. Item image tags are emitted only for
imported artwork present in the private asset store; image responses verify
root containment, size, and SHA-256 before returning bytes. Focused
qualification covers viewer binding, search, detail lookup, stable IDs across
catalog rescan and compatibility-token rotation, artwork bytes, and path
omission. The token-rotation case logs out the original token, logs in again,
checks that the replacement token differs, confirms the old token is rejected,
and verifies the replacement token resolves the same stable item ID. Playback
info now selects a fresh authorized ready offer for the exact catalog edition
and matches client `DirectPlayProfile` selectors, treating omitted
container/codec selectors as
unbounded. The refreshed focused suite passed all four tests on 2026-12-13.
It evaluates the supported video `CodecProfile` conditions against
probed range type, bit depth, and dimensions; unknown properties and operators
fail closed. It issues a five-minute, item/offer/grant-bound stream ticket; the
stream route rechecks the grant while returning byte-range responses. The
scoped ticket keeps the long-lived MediaBrowser token out of stream URLs. The
PlaybackInfo response exposes the same scoped URL as both `StreamUrl` and
`DirectStreamUrl`, matching the field read by Jellyfin Web's playback manager
while retaining the direct-play URL for API qualification. For the pinned
Jellyfin Media Player native plugin, which consumes `MediaSource.Path`
directly, PlaybackInfo also returns an absolute URL containing that same
scoped ticket and its `PlaySessionId`; the source declares HTTP with an empty
`RequiredHttpHeaders` list. The authenticated user document supplies explicit
read-only audio/subtitle selection defaults used by Jellyfin Web.
Focused tests in
[`tests/unit/controller/test_jellyfin_compat.py`](../tests/unit/controller/test_jellyfin_compat.py)
cover profile mismatch, range reads, wrong-item rejection, and grant
revocation. Session create/play/progress/stop reporting and per-viewer active
session listing are also wired to the compatibility runtime; session events
are accepted only for the same user, item, token, and currently active offer
grant. Playback progress reads from the latest fresh Jellyfin UserData
observation. Session position is runtime telemetry only: no compatibility
progress request writes Ozma native progress or updates the provider. Responses
declare `X-Ozma-Progress-Mode: provider-read-only` until a viewer-scoped
writeback operation is implemented and qualified. Tests verify reported
session position does not replace provider progress. Transcoding, adaptive
delivery, broader device-profile conditions, provider progress writeback, and
the full client operation matrix remain open, so no Phase 7 release gate is
met. Jellyfin Media Player 1.12.0 now completes synthetic local direct play
through its native MPV plugin and virtual video/audio outputs. Continue toward
seek, resume, subtitle, error, and provider-backed qualification against the
pinned build.

Compatibility session admission now enforces a maximum of 32 active sessions
per viewer in one SQLite write transaction. Creation first expires sessions
idle for 12 hours and removes stopped records older than 30 days; reaching the
active limit returns HTTP 429 with a retry hint. Tests fill the limit, verify
the next create is rejected, stop one session, and verify a new session is
admitted. This bounds compatibility-session accumulation; provider-side
session reconciliation and client behavior remain unqualified.
Stream tickets are also capped at 256 unexpired tickets per viewer. Issuance
and authentication remove expired and revoked ticket rows before counting;
logout deletes tickets for that token, while token expiry and revocation
continue to deny any ticket that survives until cleanup. Ticket issuance has a
global cap of 4,096 as well as the per-viewer cap. Login also caps active
compatibility tokens at 64 per viewer, cleans expired/revoked credentials, and
returns HTTP 429 on overflow. Focused tests fill each per-viewer cap, verify
rejection, expire ticket rows, and confirm cleanup allows issuance again. These
bounds prevent short-lived credential accumulation; the catalog-bound stable
item-ID map remains proportional to observed catalog items and still requires
operational retention policy.

For local receiver work, use `scripts/qualify_virtual_media_output.sh` to
generate and play an A/V sample through mpv, Xvfb, and a PipeWire/PulseAudio
null sink, capturing both video and audio and checking seek/resume. A repeat
run on 2026-12-13 captured the expected 640×360 frame (white test-region mean
255/255) and 439.67 Hz audio (RMS 14,188.2); 59 A/V sync samples measured p95
7.1 ms and maximum 12.0 ms. Seek to 8.0 seconds and resume at 8.5 seconds
passed. Artifacts are in `/tmp/ozma-av-virtual.WvTv7C`. This is synthetic
local media through software virtual outputs; it does not satisfy provider or
physical receiver acceptance. The
integrated controller/browser qualification also routes authenticated MP4/HLS
playback through mpv to virtual outputs. These establish local software and
virtual-output behavior for the exercised samples; mpv's A/V sync values are
software timing estimates, not independent hardware measurements, and they do
not qualify a provider deployment or physical receiver.

On 2026-12-13, an existing WAV asset (`/tmp/opencode/ozma-lounge-ssh-reply.wav`)
was played by mpv to the persistent `media_virtual` PipeWire/PulseAudio sink.
The sink monitor captured 13.31 seconds of stereo PCM with RMS 2,573.7 and
501,066 samples above the activity threshold. This confirms real local audio
reached that virtual output; it does not qualify media-server delivery, video
output, or a physical receiver. The attempted MP4 asset had no audio stream and
was not used as audio evidence.

On 2026-12-14, `classical_grieg_morning.flac` from the controller's bundled
demo media was played by mpv to a temporary PipeWire/PulseAudio null sink
(`ozma_user_virtual`). The sink monitor captured 10.24 seconds of stereo PCM
at 48 kHz, RMS 878.8, with 689,284 samples above the activity threshold. This
confirms a real bundled music file reached the virtual audio output in this
run. It does not qualify controller delivery, video, A/V synchronization,
provider behavior, or a physical receiver.

Continue provider-backed acceptance from the existing dedicated Jellyfin
viewer, linked Seerr account, and private credentials. The earlier
`/api/v1/users/me` comparison found that the movie-watch principal was absent;
the current deployed `ozma-controller` now has
`OZMA_MEDIA_PRINCIPAL_USER_ID`, `OZMA_MEDIA_ROUTER_PRINCIPAL_USER_ID`, and
`OZMA_MOVIE_WATCH_PRINCIPAL_USER_ID` set to the same dedicated qualification
user. The voice config is readable inside the container with mode 0600. A
fresh named JWT login matched that principal, and `GET
/api/v1/media/movie-watches` returned HTTP 200 with an empty watch list. The
mode-600 readback is
`/home/matt/.config/ozma/media-qualification/evidence/movie-watch-runtime-2026-12-15.json`.
This verifies deployed runtime wiring for one scoped qualification user; it
does not yet exercise a persisted watch through the deployed watcher across a
controller restart. The controller's voice-config and media-index backing
paths also differ from those in the host qualification fixture, so the
earlier process-scoped watcher reports do not exercise this deployed runtime's
store. The deployed voice config has a pending-watch store, but
`watch_external_requests` is false and no dedicated watch-worker process is
running; the list route therefore does not establish Seerr-feed ingestion in
the service. This also does not establish a multi-viewer household mapping.
Continue with one watch lifecycle bound to the deployed runtime's config and
index, including restart and ambiguous replies, then verify import,
continuation authority, playback, and cleanup. Automatic discovery now walks complete
catalog generations with a durable cursor and publishes an offer only after
viewer-scoped `PlaybackInfo`, exact local item/source identity, and authorized
range readback. Refresh revokes prior item grants before inspection. Policy-
driven optimization selection and dispatch consume those fresh ready offers.
Optimization jobs persist their exact source offer and grant IDs; the index
revalidates that grant at job creation, worker claim, each heartbeat,
assessment, output publication, and offer publication. Preserve destination
readback and offer/grant publication as separate, evidence-backed gates.
Unit and synthetic qualification do not substitute for provider-backed
playback.

A fresh read-only runtime check on 2026-12-15 authenticated the mapped
qualification viewer against Jellyfin (HTTP 200, exact fixture user ID),
searched the viewer catalog for Sintel (HTTP 200, zero matches), and verified
the linked Seerr status endpoint (HTTP 200). The isolated qualification media
root was empty. The protected report is
`/home/matt/.config/ozma/media-qualification/evidence/jellyfin-seerr-runtime-readiness-2026-12-15.json`
(mode 600). This confirms current credential validity and sample cleanup; it
does not qualify household viewer mappings or deployed controller playback.
Using the same viewer token, a fresh isolated live catalog run then completed
a full Jellyfin scan and an immediate incremental poll against principal scope
`qualification-2026-12-14`. Both returned zero items; the full scan published
snapshot revision 1 and the delta remained a delta. The temporary SQLite index
was deleted and Jellyfin was not modified. Protected evidence is at
`/home/matt/.config/ozma/media-qualification/evidence/live-jellyfin-catalog-sync-2026-12-15.json`
(mode 600). This verifies live empty-library reconciliation and delta startup,
not nonempty catalog changes, deletion behavior, or household indexing.

The repeatable
[`qualify_live_jellyfin_revoked_catalog_credential.py`](../scripts/qualify_live_jellyfin_revoked_catalog_credential.py)
check issued a fresh token for the qualification viewer, verified its identity,
logged out only that token, and confirmed Jellyfin rejected it with HTTP 401.
A catalog sync with that revoked token recorded `state=revoked`; an isolated
synthetic sentinel row remained present with `freshness=unknown`. The temporary
index was removed and no provider catalog was changed. Protected evidence is
at `/home/matt/.config/ozma/media-qualification/evidence/live-jellyfin-revoked-catalog-credential-2026-12-15.json`
(mode 600). This qualifies revocation handling against live Jellyfin, while
nonempty real-library retention and outage recovery remain open.

A live read-only discovery check using
[`qualify_live_seerr_scoped_discovery.py`](../scripts/qualify_live_seerr_scoped_discovery.py)
called Seerr's search API for Big Buck Bunny (2008). The single exact result
resolved to `movie:tmdb:10378`; Seerr's
qualification account was confirmed linked to the configured Jellyfin viewer.
That viewer's Jellyfin search returned zero matches, so scoped availability
was reported as unavailable. Seerr's media-status read also found no existing
request or available item for the linked account. No request was submitted and
neither provider was modified. Protected evidence is at
`/home/matt/.config/ozma/media-qualification/evidence/live-seerr-scoped-discovery-2026-12-15.json`
(mode 600). This qualifies live identity and availability discovery for one
work; it does not qualify cross-source ranking or fulfillment from this search.

For a repeat acquisition rehearsal, Seerr's default Radarr instance currently
has `preventSearch=false`. Its settings API accepts a reversible update to
`preventSearch=true` when the full instance object is sent without the
read-only `id` field; live readback returned HTTP 200 for enable and restore,
and confirmed the original false value was restored. Sending the returned
`id` field caused Seerr validation to reject the update with HTTP 400 and made
no change. This was a settings-only check; no request was submitted during
it. Use the readback-before-request and restore-after-cleanup sequence to
prevent an acquisition rehearsal from starting a shared Radarr search.

Migration preparation now retains an explicit viewer-catalog metadata
projection from Jellyfin: overview, genres, tags, studios, people, artwork
image tags, edition/title fields, episode coordinates, provider IDs, and
viewer playback state. The projection deliberately excludes filesystem paths,
media-source objects, and external URLs before rows reach catalog APIs. This
provides importable metadata evidence. A credential-free preflight core now
checks explicit viewer-to-account mappings, permission summaries, item counts,
and required metadata coverage before cutover. A collector can derive one
viewer observation from a viewer-bound Jellyfin adapter and a complete scoped
index snapshot; the household orchestrator requires every configured viewer
to complete collection before evaluating mappings. Mapped scopes must match
the observed viewer scope and remain unique. Callers provide the viewer-bound
adapters, scopes, and account mappings; an administrator-bound adapter can
enumerate Jellyfin users so omitted accounts are reported. The operator import
command now loads the private manifest, runs that multi-viewer preflight, and
can apply catalog, initial progress, explicit account mappings, and verified
root-relative file references to the production index after creating a
backup. It does not copy or modify media files, and the private index marks
adopted paths shared. Artwork transfer, collection reconstruction, provider
file readback, rollback, clean-instance restore, and deployed playback remain
Phase 8 work.

After delegated fulfilment passes, qualify native replacement separately:
direct play and adaptive delivery, authorization and range/manifest/segment
checks, subtitles, progress continuity, backup/restore, migration, rollback,
and the pinned client/transform matrix. Live TV remains delegated as a stream;
keep physical receiver, deployed two-centre operations, and migration gates
open until exercised in their actual environments. Tuner evidence belongs to
the separate future broadcast release.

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
planner: the legacy range-only `Router.recommend` path still cannot insert
converter participants. `VideoFormat` version 3 serializes distinct color,
HDR, and Dolby Vision source facts and preserves unknown HDR state; negotiation
ranges and transform execution still do not reason over those fields. Video and
audio properties now carry basis, source, confidence, and freshness timestamps; a
shared helper classifies evidence as unknown, fresh, or stale. Hard-constraint
checks on concrete transform targets now reject unknown or stale evidence.
The general routing `ConstraintChecker` lacks concrete media facts and rejects
hard media-property intents unless the exact-format planner marks them
verified; the exact target still fails when evidence is unknown or stale.
Subtitle qualification now includes one external English SubRip cue, one
synthetic styled ASS burn-in cue on virtual output, and one PGS image-subtitle
HLS burn-in case through mpv, Chromium, and Kodi. Broad language, style, timing,
audio-sync, provider, and receiver coverage remains open. A live Jellyfin/JMP
qualification discovered and selected the external sidecar through
the visible track menu, then passed native playback controls and cleanup. A
later repeat passed JMP direct play, visible-menu selection, seek/pause/resume,
and zero-session cleanup, but its 1280×720 Xvfb capture was blank white and OCR
found no cue text. Separately, mpv 0.37.0 rendered the same SHA-pinned Sintel
source with an external SubRip sidecar at 3.42 seconds; an MPV `window` capture
visibly contains “OZMA EXTERNAL SRT CAPTION VISIBLE,” and OCR returned that exact
cue. This qualifies one local MPV SRT-rendering case, not JMP window capture or
a physical receiver. Each temporary item was deleted and the qualification
root read back empty. Protected retry, cleanup, and rendered-frame evidence is
stored under
`/home/matt/.config/ozma/media-qualification/evidence/external-srt-jmp-2026-12-15/`
(mode 600).
A separate 2026-12-15 UTC rerun of
`python3 scripts/qualify_ass_subtitle_virtual_output.py` verified the synthetic
ASS case: FFprobe confirmed 640×360 H.264/yuv420p output, mpv advanced to 2.0
seconds under Xvfb, and Tesseract read the exact burned-in cue
`ASS SUBTITLE TEST`. The mode-600 report is
`/home/matt/.config/ozma/media-qualification/evidence/ass-subtitle-virtual-2026-12-15/report.json`;
this remains one synthetic, silent virtual-output case.
`Router.recommend_media` now accepts
an observed source format and exact receiver format, uses only verified
transform capabilities in that router's scope, requires a configured capacity
budget for every declared transform resource, constrains transform latency by
the end-to-end route budget, enforces quality loss and peak resource limits,
requires latency and bandwidth evidence on every link to budget processing
time and cap output bitrate at the route's reported capacity, and rejects
routes whose declared ports cannot carry the selected output. The pipeline
retains the typed transform plan and serializes the same plan for API output.
Hard media-property requirements can now travel in `Constraints` and are
checked against fresh target evidence by the exact-format query. Conflicting
requirements fail during constraint intersection; the range-only route and
general `ConstraintChecker` still cannot evaluate concrete media facts.
A local integration fixture probes a source, verifies an encode capability
against the installed FFmpeg build, selects that capability in
`recommend_media`, passes the selected plan to `execute_ffmpeg_plan`, and
probes the published output. Local-link and two-link tests use the same
semantics; the latter selects a faster, lossier transform when downstream
link latency leaves less processing time. Execution-device placement and SDK
authority apertures remain open. Verified transform capabilities now name an
execution instance, and `recommend_media` requires configured resource
capacity for that exact instance before returning a route. Resource usage is
tracked per instance through a chain, so a downstream transform on another
device is checked against that device's capacity. The returned plan includes
the instance identity, and the FFmpeg executor rejects a plan whose selected
binary path and inventory revision do not match it. This is configured
capacity admission; live reservations, competing jobs, placement topology,
and SDK authority enforcement remain open. Router-wide resource budgets alone
are not evidence that the selected device can run the operation.
Phase 0 and Phase 1 close this remaining model/runtime gap before relying on
format negotiation for media fulfillment.

An initial exact-format chain planner is available in
`controller/routing/transforms.py`. It composes deterministic paths from
verified provider pairs and enforces hop, quality-loss, estimated-latency,
peak per-step resource, and known output-bandwidth budgets. It retains
resource-versus-latency tradeoffs while searching; peak resource demand is the
maximum declared requirement of any sequential step, not the sum across steps.
A bandwidth cap rejects compressed targets with unknown bitrate. The legacy
range-only router still does not consume these plans; the explicit
`Router.recommend_media` path does. It takes the observed source format and
exact receiver format, applies verified capabilities scoped to the router,
combines transform latency with physical link latency, caps output bitrate at
reported route capacity, and rejects undeclared or incompatible output ports.
It includes transform steps and loss evidence in the returned pipeline. A
synthetic local-link and two-link test confirms the same transform semantics;
the additional end-to-end link latency changes the selected chain from the
cleaner slower encode to the faster lossier encode. This does not prove the
availability or placement of an execution device. `controller/routing/ffmpeg_provider.py`
inventories the exact selected build, codec wrappers, and filters. Its listing
parser accepts two- through seven-position encoder/decoder flags and two- or
three-position filter flags, ignores headings and malformed rows, and rejects
empty/unrecognized output as unknown inventory. Captured fixtures and the
installed FFmpeg build pass; other supported build families and a receiver
sample remain unqualified. A focused 2026-12-16 Phase 1 verification passed
the local/full route semantics and verified FFmpeg plan execution with output
probing, including the HDR10-to-SDR tone-map path (3 tests). This establishes
those planner/executor checks only; hardware device admission, receiver
coverage, and the full source × transform × receiver matrix remain open.
Listings remain discovery evidence and do not
become verified transforms. The executor
bounds each step to a fingerprint of the version, build configuration, and
encoder/decoder/filter tables, checks that the selected encoder/filter is
listed, materializes verified remux/video/audio encode, SDR color-convert, and
narrow HDR10-to-BT.709 Hable tone-map steps, then probes and checks each output.
The tone-map path requires HDR10 Main 10 source evidence and an explicit BT.709
8-bit yuv420p target; it requires the selected build's `zscale`, `tonemap`, and
`colorspace` filters and the target encoder. A controlled PQ grayscale-ramp
fixture now compares decoded Hable output against an analytic Hable/BT.709
reference: seven patches from 1 to 1,000 nits measured 5, 41, 103, 140, 182,
218, and 255/255, within six levels of the expected values. Six additional
100-nit BT.2020 primary and secondary patches are compared against an analytic
per-channel Hable, BT.2020-to-709 matrix, clipping, and BT.709 OETF reference;
all six decoded RGB means are within five levels. This is synthetic reference
evidence for one peak, curve, and six colors, not real HDR content, broad gamut
accuracy, perceptual quality, or display playback. The reference test exposed
that the Hable filter's linear output retained the source PQ tag; the final
BT.709 conversion now declares linear input explicitly through the
`colorspace` filter.
Fixture-based video and audio
verifiers check the declared source, encode with that selected build, probe
target fields, and check container and track continuity before producing a
verified capability. A video encode now derives an explicit FFmpeg `fps` filter
when source and target rates differ and composes it with the required scaling
filter; verification and execution both probe the exact target rate, geometry,
duration, and preserved audio/subtitle tracks. A synthetic MPEG-4/AAC fixture
was converted from 160×90 at 24 fps to H.264 at 80×44 and 12 fps; the output
contained 24 counted video frames, retained its AAC track and two-second
duration. This is one software fixture,
not frame cadence or motion-quality qualification across rates and content.
The SDR color verifier accepts only fresh 8-bit yuv420p
input/target color properties, requires an explicit inferred-SDR observation,
preserves codec/container/geometry/frame rate/pixel format, and checks output
color metadata after execution. The SMPTE color-bar fixture converts BT.709 to
BT.2020 primaries/matrix while retaining BT.709 transfer, then converts back
to BT.709 for a first-frame RGB pixel round-trip check (mean channel error ≤1,
p95 ≤4 on FFmpeg 6.1.1). This is a synthetic consistency fixture, not a
perceptual metric or display qualification. A container-only remux verifier applies the same
source/build/output checks and rejects changes to the declared stream
representation. The audio fixture also confirms the video stream remains
unchanged through an audio conversion. Its stereo 48 kHz AAC source has 440 Hz
and 880 Hz tones on separate channels; after conversion to mono 44.1 kHz AAC,
both decoded tones remain present. Decoded source amplitudes were 3260 and
3269 with RMS 3266; output amplitudes were 4604 and 4630 with RMS 4621, about
41% higher RMS. This establishes tone presence, not level preservation. It is
a synthetic steady-tone check, not a listening, loudness, transient, or
perceptual test. Encoder callers supply loss and latency estimates; these
checks do not qualify a broad source matrix. HDR pixel-reference quality,
broad display qualification, subtitle rendering, and hardware path selection
remain open. A private household Jellyfin shim has a user-confirmed Dolby
Vision Profile 5 to HDR10
playback result on a Samsung Q60R; its external host note records PQ/BT.2020
Main 10 HLS output and Kodi playback (`~/code/setup/docs/hosts/kodilounge.md`,
2026-11-22). This is delegated receiver evidence, not
an Ozma-owned transform capability. The source remains private; the selected
Profile 5 facts and both comparison pipelines are reproducible through the
local qualifier. The SDR SSIM result
does not validate HDR10 output. Ten frames across two private sources later
passed the declared numerical tolerance against an independent libplacebo
Dolby Vision application, as recorded in the [qualification matrix](media-format-transform-matrix.md);
mastering-reference quality, larger content coverage, and fresh TV HDR
signaling remain open. The
router now has a separate exact-format media query, and a local routed FFmpeg
plan is executed and probed end to end. Phase 1 acceptance remains open until
capabilities are sourced from placed and qualified execution instances, selected plans are
admitted and executed across the required operations, and the complete source
× transform × receiver matrix is measured. The initial quality-loss budget is
normalized from 0 (no loss) to 1 (complete loss), pending calibration against
measured media-quality metrics.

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
  workflows, jobs, sessions, capabilities, and explanations. The initial
  viewer watchlist is available at `GET/POST/DELETE /api/v1/media/watchlist`;
  it is keyed by stable work ID and named JWT user, and saving an unavailable
  work does not request acquisition or start playback.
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

**Current execution order:** keep the provider-backed and native replacement
gates separate. Credentialed Jellyfin/Seerr catalog, request, Radarr
download/import, authorized offer discovery, authenticated stream delivery,
and virtual audio-output playback have now been qualified with the isolated
Sintel sample. The private viewer mapping is configured in the qualification
fixture; it is not the environment of a long-running deployed controller.
Viewer-authorized playback after a Radarr import passes for the full feature
in standalone mpv, and the fresh Seerr-request-to-import-to-mpv sequence now
passes for one low-resolution Big Buck Bunny sample. One voice-watch replay
also passed under the explicit external-request autoplay policy, preserving
the imported acquisition and reaching `playable`. A separate synthetic
Jellyfin sample now qualifies first-frame timing, independent A/V drift, and
JMP's native MPV backend. The broader client/receiver matrix remains open. A separately indexed
Sintel trailer passed the
pinned client's HTML video route and direct stream playback. Local
optimization publication, virtual-output decode, the
pinned Jellyfin desktop client, Chromium decode, and the authenticated shipped
Media UI now cover the same synthetic 1080p AV1/AAC profile. Continue the
remaining local matrix gaps that can be qualified without deployment
credentials, including broader subtitle and audio samples, HDR references,
and executable hardware paths; record each result in the format matrix with
its receiver and evidence limits. Live TV is streamed from the existing
service, so a local DVB tuner, EPG mapping, and recording qualification are
outside this release; treat them as a separate future broadcast release. The
GTX 1660 SUPER is the requested transcoding device. FFmpeg children now use
`CUDA_DEVICE_ORDER=PCI_BUS_ID` because FFmpeg's default device list is reversed
relative to `nvidia-smi`; HLS selects FFmpeg GPU 0, which then maps to the 1660
SUPER. A synthetic 640×360 H.264/AAC HLS package and virtual-output playback
passed on 2026-12-14. Broader hardware profiles and sustained capacity remain
open. Do not infer live qualification from unit tests or local playback. Once
the provider-backed gate has measured results, complete native client/delivery,
placement, migration, restore, and optimization qualification for the first
household profile. Record each gate as passed only with its named environment,
version, evidence, and limitations.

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

**Qualification status: passed for one linked test viewer, one deployed
Jellyfin/Seerr pair, and the configured Kodi receiver.** Scoped catalog and
existing-item playback, live Seerr request ingestion, restart/lost-reply/expiry
reconciliation, imported-item continuation with advancing Kodi readback, and
launch-only handling have each been exercised against the named services. The
verified-playback Seerr rerun is recorded above. The sample for that run was
downloaded from Blender and staged into the isolated library, so it qualifies
continuation after import; it does not demonstrate a current Radarr indexer
download. Radarr remains optional for this gate. The qualification environment
uses a protected local viewer mapping and temporary controller/catalogue
helpers for the watch lifecycle; a later live readback confirms that the
deployed controller now exposes the configured movie-watch API for the same
dedicated user. That readback does not qualify a deployed background-watcher
run. Broader users, sources, receivers, and the separate native-replacement
gate remain open.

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
| Live TV/DVR ([Jellyfin Live Broadcast](https://jellyfin.org/docs/general/server/live-tv/)) | Delegate streamed live TV to the existing server; tuner, EPG, and DVR qualification are not required for this release. | Separate future broadcast release only if local capture is needed: tuner, EPG/channel mapping, recording and conflict handling. Defer series recording and live timeshift; document retention for recordings. |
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
and source-revision evidence. Exact-format media intents can require fresh
target-property evidence; range-only negotiation and the general
`ConstraintChecker` still lack concrete media facts. The required source ×
transform × receiver matrix remains outstanding. A generated metadata-tagged
HDR10 encode now preserves BT.2020/PQ fields, mastering display, and
content-light metadata through an MP4 output probe; this does not verify PQ
pixel values or playback on an HDR display. A standalone SRT-to-ASS text
sidecar conversion now has an exact negotiated FFmpeg path and checks cue
count, text, start time, and duration against packet evidence on verification
and execution. A synchronized video format can now bind all observed subtitle
tracks and select one explicitly; the FFmpeg burn-in path was exercised with
two embedded text tracks, confirmed subtitle removal and AAC preservation, and
decoded nonblank video pixels. The synthetic 25 fps fixture measured an
18.833 ms change in audio/video packet end-offset and stayed within the 50 ms
packet-timing tolerance. This does not qualify perceived sync or a receiver.
On 2026-12-13, [`qualify_image_subtitle_burn_in.py`](../scripts/qualify_image_subtitle_burn_in.py)
also passed local PGS image-subtitle qualification with FFmpeg
6.1.1-3ubuntu5+4770d2c59ffa3754. The script downloads a SHA-pinned sample,
applies explicit SDR metadata, exercises the selected transform route and
executor, verifies H.264 output with no subtitle stream, and finds 53,747
decoded MP4 frame pixels and 53,220 decoded HLS frame pixels different from
matched subtitle-free encodes at 1.35 seconds (a repeat measured 53,408 HLS
pixels; both exceeded the 1,000-pixel threshold). A 2026-12-15 rerun also played
the burned HLS rendition in mpv 0.37.0 through Xvfb; playback advanced to
1.418 seconds and captured a decoded 1920×1080 frame (1,592,635 bytes). The sample has no audio
track. Protected evidence is at
`/home/matt/.config/ozma/media-qualification/evidence/pgs-hls-mpv-virtual-output-2026-12-15/report.json`.
A native HLS fixture also burns
a selected English `mov_text` stream into its rendition. Comparison of the
lower caption area against a subtitle-off encode detects more than 1,000
differing pixels inside the 0.5–2.5 second cue and at most 100 before and
after. These are one SDR PGS sample and one synthetic text sample; broader image formats, HDR
burn-in, language/role/forced/SDH behavior, perceived timing, and physical
receiver rendering remain open. Broader tone-map reference, hardware, and receiver cases
remain open in the
[format and transform qualification matrix](media-format-transform-matrix.md).

The stereo-to-mono AAC transform now uses an explicit equal-weight stereo
downmix. A generated left-channel 440 Hz/right-channel 880 Hz fixture exposed
about 3 dB of gain from FFmpeg's implicit matrix; the explicit pan filter
preserves decoded tone amplitudes and RMS within 5% of the source mono-decoded
reference. The focused transform regression passes. This closes the measured
level regression for stereo-to-mono on the local FFmpeg build. Explicit
4.0-to-stereo, 5.1/5.1(side)-to-stereo, and 7.1-to-stereo matrices now map
front channels at unity, center at 0.707, and omit LFE where present. The
4.0 back-center channel folds into both outputs at 0.707; matching 5.1
back/side surrounds map at 0.707; each 7.1 back/side pair maps at 0.5.
Each lossy multichannel mix now passes through an explicit lookahead limiter
with a 0.50 sample ceiling to leave AAC reconstruction headroom. Correlated
0.9-amplitude near-full-scale fixtures for all four layouts decode with no sample
above full scale; this verifies that bounded synthetic case, not perceived
quality or every codec/client reconstruction.
Synthetic four-, six-, and eight-channel WAV fixtures with a distinct tone
per channel passed through the verified audio-only AAC route for `4.0`,
`5.1`, `5.1(side)`, and `7.1`: output layout was stereo, mapped tones reached
the expected side and level, and LFE/opposite-side tones were absent.
Downmix requests without one of these explicit qualified layouts now fail
closed instead of using FFmpeg's implicit matrix; an unlabelled six-channel
fixture verifies the rejection. This is isolated-tone evidence plus one
correlated near-full-scale sample per layout. Broad full-scale program material,
loudness, listening, transients, other content, and receiver/audio-quality
acceptance remain open.

The 4.0 route was added and its distinct-tone executor case passed on
2026-12-14. The updated
[`qualify_multichannel_downmix_virtual_output.py`](../scripts/qualify_multichannel_downmix_virtual_output.py)
now accepts `4.0`, `5.1`, `5.1(side)`, and `7.1`, and can exercise a real
source. Its 4.0 synthetic run played the verified AAC output through mpv to a
temporary PipeWire/PulseAudio null sink and captured 131,072 samples per
channel at 48 kHz. Front tones measured 0.0464/0.0462, center 0.0327/0.0326, and
back-center 0.0326/0.0325 in left/right; opposite-front leakage stayed below
0.00008. The 7.1 run captured 131,072 samples per channel: front tones were
0.0463, center 0.0327, surrounds about 0.0232; LFE and opposite-channel
tones stayed below 0.00008. Artifacts:
`/tmp/ozma-4_0-virtual-output-31atjfif` and
`/tmp/ozma-7_1-virtual-output-mmmq3jvy`.

The 5.1 and 5.1(side) profiles now also pass through mpv to separate
temporary virtual sinks. Both captured 139,264 samples per stereo channel at
48 kHz. Front tones measured 0.04508, center 0.03181, and the matching left
or right surround 0.03188; opposite-front and opposite-surround leakage stayed
below 0.00009, and the LFE tone stayed below 0.00008. Artifacts:
`/tmp/ozma-5_1-virtual-output-fki27vm9` and
`/tmp/ozma-5_1(side)-virtual-output-3jhlgwpv`. These close virtual-output
mapping checks for the two layouts on this FFmpeg build; they remain synthetic
tone evidence, not full-program audio quality or physical receiver tests.


On 2026-12-15, a real-program `5.1(side)` excerpt was qualified through the
same virtual stereo output. The source archive was Blender's Big Buck Bunny
surround AVI (220,514,660 bytes; SHA-256
`a8ca6a6337f83f49e5a84058141ffe7aeec0fe87a1d76f1944aca699720735e9`);
`ffprobe` identified AC-3, 48 kHz, six channels, `5.1(side)`. A lossless
15-second excerpt from 60–75 seconds played through mpv after the AAC downmix.
Captured stereo RMS was 0.02001 and peak 0.16083; left measured 0.01896 RMS /
0.10132 peak and right 0.02100 RMS / 0.16083 peak. Both channels exceed the
qualifier's minimum RMS and peak thresholds. Artifacts:
`/tmp/ozma-5_1(side)-virtual-output-fc6cbq9x`. This provides one real-source
program-content check for `5.1(side)`; it does not establish broad loudness,
transient, listening, or physical receiver acceptance.

The bundled four-channel `controller/static/demo_tracks/thunderstorm.flac`
was also probed as 48 kHz/24-bit FLAC with `4.0` layout, transformed through
the same verified AAC route, and played through mpv to the virtual sink. The
capture measured RMS 0.13070 and peak 0.51593; the decoded AAC peak was
0.52639 with no sample above full scale. Artifacts:
`/tmp/ozma-4_0-virtual-output-my5soy98`. Correlated near-full-scale test fixtures
for 4.0, 5.1, 5.1(side), and 7.1 all decoded without samples above full scale.
This remains local evidence; it does not qualify perceived audio quality or
a physical receiver.

On 2026-12-14, [`qualify_multichannel_downmix_avsync.py`](../scripts/qualify_multichannel_downmix_avsync.py)
generated an H.264 video plus distinct-tone 4.0 PCM source, verified and
executed the 4.0-to-stereo AAC plan, then played the transformed file through
mpv to Xvfb and a temporary PipeWire/PulseAudio sink. The output retained H.264
video and probed as stereo AAC; captured channel amplitudes matched the
front/center/back-center routing expectations, with opposite-front leakage
below 4.8 amplitude units. The captured frame had luma deviation 65.3. mpv
reported 57 A/V samples at 7.1 ms p95 and 12.0 ms maximum. Artifacts:
`/tmp/ozma-4_0-avsync-3ffe2qpu`. This qualifies one synthetic A/V transform
profile and mpv's local timing estimate, not real-program audio quality,
independent sync measurement, provider delivery, or a physical receiver.

The A/V qualifier now also accepts `--audio-source` for a real 4.0 recording.
Run it with:

```sh
python3 scripts/qualify_multichannel_downmix_avsync.py \
  --audio-source controller/static/demo_tracks/thunderstorm.flac
```

On 2026-12-14, this combined the bundled `thunderstorm.flac` with generated
640×360 H.264 video, transformed from 4.0 PCM to stereo AAC, and played through
mpv to Xvfb and a temporary virtual audio sink. The frame retained image detail
(luma deviation 65.3); captured stereo audio measured RMS 5,081.2 and peak
24,330. Fifty-seven mpv A/V samples measured 7.1 ms p95 and 12.0 ms maximum.
Artifacts: `/tmp/ozma-4_0-avsync-s_d45n0t`. This joins one real multichannel
program source to A/V transform and virtual-output evidence; it does not
measure isolated channel mapping on that recording, perceptual quality, or
physical receiver behavior. The synthetic distinct-tone default path was
rerun after adding the option and still passed its mapping checks.

This real-source A/V route was repeated on 2026-12-15. H.264 video remained
present, the output audio probed as stereo AAC, the captured frame retained
detail (luma deviation 65.3), and the temporary virtual sink captured RMS
5,079.0 / peak 24,330. mpv reported 56 A/V samples at 7.9 ms p95 and 12.0 ms
maximum. Artifacts: `/tmp/ozma-4_0-avsync-gm35q58z`. The repeat strengthens
local reproducibility only; source-specific channel mapping, perceptual
quality, provider delivery, independent sync measurement, and physical
receiver behavior remain open.

I tightened the real-source qualifier so combined stereo energy can no longer
hide a silent output channel: it now checks each channel's RMS and peak as well
as the aggregate. The rerun passed with left RMS 5,132.5 / peak 23,922 and
right RMS 5,029.3 / peak 24,330; the captured frame's luma deviation was 65.3
and 56 mpv timing samples measured 7.1 ms p95 / 12.0 ms maximum. Artifacts:
`/tmp/ozma-4_0-avsync-w94r9uyd`. This only verifies non-silent stereo output,
not source-specific channel mapping or perceived audio quality.

**Acceptance:** versioned media-format and transform contracts; a source ×
transform × receiver support matrix; explicit known/unknown/probed/measured
states; representative direct-play, remux, codec transcode, HDR10 preservation,
Dolby Vision Profile 5 to HDR10, HDR-to-SDR tone-map, audio conversion, and
subtitle cases. Each matrix cell names evidence and limitations.

The SDK working tree now has draft `org.ozma.media-format/1` and
`org.ozma.media-transform-capability/1` schemas, prose, registry entries, and
conformance fixtures. Its format schema keeps each track property typed and
evidence-bearing, and represents unknown and conflicting facts explicitly.
The runtime adapter in `controller/routing/sdk_media_profile.py` maps probed
presentations to the format schema, including distinct Dolby Vision profile,
level, compatibility ID, and RPU/base/enhancement-layer facts. Missing
FFprobe layer flags stay unknown; separate Jellyfin metadata is not inferred
into those probe fields. The draft schema, profile-5 golden vector, parser,
runtime adapter, and conformance tests now cover this distinction. These are
uncommitted SDK-submodule edits at the
current `549db9b` pin, not an SDK release or a root pin update. The transform
runtime now also has a transform-capability projection that requires
timestamped latency and verification evidence, an exact execution instance,
and explicit resource units; tests validate it against the SDK transform
schema. A local test uses the installed FFmpeg build to verify SDR color
conversion, then projects that capability with its output probe evidence to
the SDK shape. It is still a synthetic local fixture, not receiver
qualification. `TransformPlan.to_dict()` now embeds a draft
`org.ozma.media-transform-plan/1` document when every step has an SDK
capability projection. The SDK registry and conformance suite cover
source/target predicates, ordered steps, aggregate loss/latency, and resources;
the runtime test validates the serialized plan and each step against the
pinned schemas. The outer routing pipeline/API response remains
runtime-shaped, and the SDK draft has not been released or pinned.
Advanced HDR, broad tone-map reference quality, embedded subtitle transforms,
hardware paths, and the full source × transform × receiver matrix remain open.
An eight-second real Profile 5 source was also processed in memory with the
deployed Jellyfin FFmpeg 8.1.2 CUDA filter on the GTX 1660 SUPER; FFprobe
verified the resulting HEVC Main 10/PQ/BT.2020 output. This records a real
delegated transform execution, not Ozma planner/executor support. A four-frame 4K independent libplacebo pixel comparison and a later six-frame temporal comparison on a second 1080p Profile 5 source passed the declared tolerance (ten frames across two sources total). The adopted output metadata policy preserves explicitly reported mastering/content-light fields only when valid for the transformed output; it leaves absent fields unknown and does not synthesize them from Dolby Vision RPU without a validated mapping. Kodi recognized a converted sample as HDR10, but the Pi 5 DRM connector remained at default colorspace/8-bit with no HDR metadata blob; the Wayland/labwc session did not signal HDR10. A standalone GBM/DRM repeat and a synthetic static-metadata HDR10 control also left the DRM HDR metadata empty and colorspace Default. The Samsung EDID advertises PQ and static HDR metadata, but the VC4 HDR DRM infoframe was empty during playback. Larger Profile 5 content coverage and a successful named-display HDR mode readback remain required.
mpv 0.37.0 now decodes generated 640×360 H.264 Constrained Baseline and HEVC
Main 10 profiles with NVDEC on the GTX 1660 SUPER and presents `cuda[nv12]`
and `cuda[p010]` frames through an Xvfb GPU output. The virtual-display frame,
audio tone, seek/pause/resume, and mpv-reported A/V sync are checked by
[`qualify_nvdec_virtual_output.sh`](../scripts/qualify_nvdec_virtual_output.sh);
run `OZMA_NVDEC_PROFILE=hevc-main10` for the 10-bit profile. This qualifies
two local decoder profiles only; it does not qualify real media, HDR color
accuracy, or decoder capacity. The early NVENC failures below used FFmpeg's
default CUDA enumeration, which mapped the selected FFmpeg device to the RTX
3090. They are superseded for the synthetic HLS profile by the successful
2026-12-14 qualification recorded above and the 2026-12-16 rerun: both set PCI
bus ordering, encoded to the GTX 1660 SUPER, verified both HLS variants, and
played them through a virtual output. Other source profiles, sustained
capacity, and physical receiver playback remain open. The executor now
supports an explicit NVENC verification profile through
`verify_ffmpeg_video_transform` with a required GPU index;
the verified transform identity carries that encoder/device selection into
execution. H.264 uses `h264_nvenc` and HEVC uses `hevc_nvenc`; automatic
capability selection still defaults to `libx264`/`libx265`. Command-level
tests confirm GPU 0 is passed to FFmpeg and invalid codec/device combinations
are rejected. The production HLS VOD packager now selects
`h264_nvenc` on GPU 0 by default and uses NVENC preset `p4`; set
`OZMA_MEDIA_HLS_VIDEO_ENCODER=libx264` for an explicit CPU override. Command
construction and configuration validation are tested. A later 2026-12-14
live qualification encoded a synthetic 640×360 H.264/AAC source into 360p and
240p HLS variants on this host's GTX 1660 SUPER, validated both packages, and
played the master playlist through mpv to a virtual output. A separate
1280×720 H.264 encode also ran on the GTX 1660 SUPER and passed `ffprobe`.
The 2026-12-16 controller-container qualification also encoded 24 synthetic
640×360 frames with `hevc_nvenc -gpu 0`; FFmpeg identified GPU 0 as the GTX
1660 SUPER, and FFprobe verified HEVC `yuv420p` output with all 24 frames.
The temporary output was removed. The protected report is
`/home/matt/.config/ozma/media-qualification/evidence/controller-container-nvenc-2026-12-15/hevc-encode-report.json`.
These bounded runs qualify those explicit encode profiles; they do not qualify
automatic transform-planner selection, broad source profiles, sustained
capacity, or playback through Jellyfin Media Player. FFmpeg 6.1.1's
`-hwaccel cuda` decode and mpv's X11
`nvdec-copy` path also failed to allocate CUDA contexts under current resource
pressure, while mpv's direct GPU output path succeeded. Keep hardware execution
out of automatically selected routing plans until source/target-specific
verification and resource admission are qualified. The named hardware results
and limits are recorded in the [qualification matrix](media-format-transform-matrix.md).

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

The focused router regression
`test_router_uses_the_same_transform_semantics_for_local_and_full_media_routes`
now verifies that both a local one-link query and a full two-link
source-to-receiver query preserve the requested source and target formats and
serialize their selected transform's declared quality loss without drift. The
local path selects the slower 0.1-loss transform; added network latency makes
the full path select the 0.4-loss transform. The focused command
`pytest -q tests/unit/test_routing/test_router.py -k
same_transform_semantics_for_local_and_full_media_routes` passed (1 passed,
48 deselected). The complete router file passed all 49 tests with
`pytest -q tests/unit/test_routing/test_router.py`. This closes the
query-semantics comparison for the synthetic verified transform;
real Profile 5 output/display qualification and the wider matrix remain open.

The `test_verified_video_encode_converts_frame_rate_scales_and_preserves_audio`
fixture now obtains its executable plan from `Router.recommend_media` for a
source-to-display route, then passes that exact `Pipeline.transform_plan` to
`execute_ffmpeg_plan`. FFprobe verifies 80×44 H.264 at 12 fps, two-second
duration, preserved AAC, and 24 decoded frames. The complete
`tests/unit/test_routing/test_ffmpeg_executor.py` suite passes (30 tests).
This closes router-selected execution and output-probe verification for one
synthetic SDR video transform; the broad matrix, real Profile 5 target display,
and hardware capacity gates remain open.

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
The 2026-12-14 read-only preflight reached Jellyfin 12.0.0 and Seerr 3.5.1
status endpoints before credentials were provisioned. A mode-600 test fixture
now provides the named Jellyfin viewer, linked Seerr account, and matching
principal mappings for live catalog, request, import, offer-discovery, and
stream checks. The fixture is not wired into the long-running controller
service. Watch restart, lost-reply status reconciliation without a duplicate
request, and expiry with the acquisition still accepted have passed against
live Seerr. Viewer-authorized full-feature playback after Radarr manual import
passes in mpv, with a Jellyfin playback session bound to the mapped test
viewer. The latest fresh Seerr qualification submitted Big Buck Bunny (2008)
as the linked test viewer and approved it with Radarr `preventSearch`
temporarily enabled. Radarr created the record without adding it to the shared
queue. The official Blender Foundation 320×180 H.264/AAC MP4 (64,657,027
bytes) was imported manually. A viewer-scoped Jellyfin stream played in mpv on
Xvfb and the `media_virtual` sink; playback advanced to 25.375 seconds, the
receiver reported 320×180 video, and the audio monitor captured signal (the
last ten seconds had RMS 1,303.4). The first Seerr watch pass, with
external-request autoplay disabled, correctly notified that the item was
ready without starting playback. A replay through
`voice_terminal.resume_movie_watches` used a private config with
`autoplay_requested_movies` enabled and the request inside its 30-minute
authorization window. The worker resumed the existing imported acquisition,
continued under that opt-in, and reported `Playing Big Buck Bunny in lower
resolution on the virtual display.` The viewer-scoped acquisition reached
`playable` and retained the Seerr request ID. A live replay exposed a state
regression that moved an imported acquisition back to `accepted`; the watcher
now reconciles only submitting, unknown, or accepted records. The focused
regression and all 25 Seerr workflow tests pass. Cleanup removed the request,
Seerr media row, Radarr record/file, Jellyfin item, archive, and staging
folder. Readback confirmed provider state absent and the queue still contained
47 unrelated jobs. This qualifies one fresh request-to-import-to-authorized-
continuation playback path. First-frame timing and independent A/V drift were
subsequently measured for a separate native MPV sample; this imported feature
was not played in JMP. The wider receiver matrix remains open.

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
status without deleting records or refreshing source observations. The
controller exposes bounded keyset search, catalog browse, and exact-item read
at `GET /api/v1/media/catalog/search`, `GET /api/v1/media/catalog/browse`, and
`GET /api/v1/media/catalog/items/{provider}/{provider_item_id}`. Browse pages
are cursor-bound to provider, media type, principal scope, and snapshot;
exact-item reads return fresh rows by default. Each route requires a
read-scoped named JWT user
that exactly matches the configured Ozma principal mapping. WireGuard,
anonymous, legacy admin, and other users cannot search this configured view.
Responses retain the principal scope and signed snapshot cursor; malformed
cursors fail with 400 and stale snapshot cursors with 409. Prefix search uses
the scoped title index. Substring search is available with a per-query SQLite
virtual-machine budget of one million instructions; SQLite interrupts broader
queries and the API returns 422 with a prompt to refine the query. A regression
test verifies the interrupted substring query and confirms prefix search is
unaffected. This bounds work rather than making substring matching indexed.
The Jellyfin sync requests a bounded allowlist of migration-useful descriptive
fields and retains them in the provider reference. It omits local paths,
media-source payloads, and external URLs from both the request and stored
projection; a fixture checks this boundary. This is preparation for migration,
not a migration/import capability.
The provider-neutral acquisition projection now persists Seerr request
observations separately from local watch state when its explicit user mapping
is configured; this does not unify the two stores. Provider-backed playback
integration, broader identity ambiguity resolution, and the two-centre
readiness workflow remain open.
Search results now include a conservative derived work/edition identity when
stable external IDs exist: movies use TMDB then IMDb, series use TVDB then
TMDB, and episodes use TVDB. The work ID includes media type and ID namespace;
the edition ID remains provider-item-specific. Titles never create identity,
and unsupported or missing IDs remain unresolved. This projection does not
persist manual identity corrections or qualify metadata-ID accuracy.
`controller/jellyfin_catalog.py` adds a bounded, viewer-scoped, read-only
Jellyfin paged catalog adapter. It commits only after all pages succeed,
rejects changed page totals and malformed pages, and records unavailable or revoked
credentials without replacing the last catalog. It requests the viewer's
`UserData` progress together with catalog identity. Incremental polling uses
Jellyfin's `MinDateLastSaved` filter with a five-minute overlap and falls back
to a full scan after an outage or missing watermark. A delta cannot establish
deletion; only a complete full scan marks absent items stale. The timestamp
filter behavior, overlap target, and periodic full-scan cadence still require
live Jellyfin qualification, and this adapter does not implement durable jobs.
Sync state records `last_full_scan_at` separately from the most recent
successful poll, so incremental runs cannot postpone reconciliation.
`sync_incremental` forces a full scan when this durable timestamp is missing,
the clock moves behind it, or the configured interval expires. The adapter's
provisional default interval is 24 hours; production cadence remains
unqualified. The interval comparison is inclusive: an age of exactly 86,400
seconds starts a full reconciliation, while an age of 86,399 seconds remains
incremental. A deterministic boundary regression test covers both sides; this
verifies the implementation policy, not whether 24 hours is appropriate for a
production viewer scope.

On 2026-12-14 the production adapter completed a viewer-scoped full sync and
then an incremental poll against Jellyfin using a fresh mode-600 temporary
index. The full and delta requests both completed, the delta remained
`full_scan=false`, and the incremental poll preserved the full-scan watermark;
the persistent index was untouched. Both responses contained zero items, so
this confirms the deployed endpoint accepts the adapter's empty scoped sync
sequence but does not qualify `MinDateLastSaved` filtering, changed-item
projection, or deletion behavior. The protected report is
`/home/matt/.config/ozma/media-qualification/evidence/jellyfin-catalog-sync-2026-12-14/full-and-incremental.json`.

A stronger live qualification then took an empty full-scan baseline, staged a
hash-verified 4,372,373-byte sample in the dedicated library, and confirmed the
viewer could see exactly one new item. The next `sync_incremental` completed
with `full_scan=false`, returned one item, and published that exact provider
item into the temporary index without changing the full-scan watermark or
the persistent index. Jellyfin did not return `DateLastSaved` for the item, so
this proves new-item pickup within the overlap window but does not qualify
filter selectivity or changed-metadata projection. Cleanup removed the sample
and NFO, refreshed the library, deleted only the exact stale item with
`DeleteFileLocation=false`, and verified viewer readback 404 and an empty
qualification root. Protected report:
`/home/matt/.config/ozma/media-qualification/evidence/jellyfin-catalog-sync-2026-12-14/new-item-incremental-qualification.json`.

A one-second-overlap selectivity trial returned both its control item and a
newly added item, so it did not establish exclusion of unchanged rows. The
item responses again omitted `DateLastSaved`, leaving the returned control's
provider timestamp unavailable for comparison. A separate live request using
a far-future `MinDateLastSaved` against a known one-item viewer library
returned zero items while an unfiltered request returned one, confirming that
Jellyfin 12.0.0 honors the filter parameter. That check does not establish
production-overlap selectivity or changed-metadata projection. Both temporary
samples were removed; exact stale item metadata was deleted without file
deletion, viewer search returned zero matches, and the qualification root was
empty. Protected report:
`/home/matt/.config/ozma/media-qualification/evidence/jellyfin-catalog-sync-2026-12-14/min-date-last-saved-server-probe.json`.

A first 2026-12-15 production-overlap trial waited beyond five minutes without
polling, so its check-time cursor did not advance and its `received=2` result
was not valid steady-state evidence. A corrected 60-second-margin repeat
advanced the cursor with twelve incremental polls over about six minutes. The
control-only poll completed `full_scan=false`, received zero items, and used a
cutoff 61.325 seconds later than the unchanged control's `DateCreated`. A new
item added afterward was returned alone by the next incremental delta
(`received=1`); its NFO overview was projected, the unchanged control remained
in the index, and the full-scan watermark was preserved. Both exact items and
files were removed, and the qualification root is empty. This qualifies one
production five-minute overlap sequence with one unchanged control and one new
item on Jellyfin 12.0.0, not broad selectivity under concurrent changes or
large catalogs. Protected evidence:
`/home/matt/.config/ozma/media-qualification/evidence/jellyfin-delta-selectivity-2026-12-15/production-five-minute-overlap.json`.

A separate isolated probe using the production `/Items` parameter shape
returned a bare media file (no NFO) unfiltered with `DateLastSaved=null`;
`MinDateLastSaved` returned zero both for a cutoff before its creation time and
for later cutoffs, while `MinDateCreated` behaved as an ignored parameter. A
repeat reproduced the same results. By contrast, the production-adapter
five-minute-overlap run used NFO-backed control and new items. After the
unchanged control aged out, the new item was returned alone, its NFO overview
was projected, and its response still had `DateLastSaved=null`. This narrows
the discrepancy: a bare null-date item is not returned by the filter, while an
NFO-backed newly indexed item is; Jellyfin's effective change timestamp is not
exposed in `DateLastSaved`. Do not infer a general `DateCreated` fallback or
assume all null-date items are incrementally discoverable. Keep periodic full
scans for bare new items and deletion reconciliation. Protected evidence is
`/home/matt/.config/ozma/media-qualification/evidence/jellyfin-delta-selectivity-2026-12-15/null-date-last-saved-filter.json`;
the repeatable probe is
[`qualify_jellyfin_null_saved_date_filter.py`](../scripts/qualify_jellyfin_null_saved_date_filter.py).
I reran the bare-file probe after preserving the first report in
`null-date-last-saved-filter-rerun1.json`. The repeat again found one
unfiltered item, `DateLastSaved=null`, zero results for both earlier and later
`MinDateLastSaved` cutoffs, and `MinDateCreated` returning the item even for a
future cutoff. Both bare-file runs removed the exact temporary item (HTTP
204), refreshed the isolated library (HTTP 204), found zero admin matches, and
verified the qualification root empty. The adapter/NFO-backed delta run
separately removed both exact items (HTTP 204), refreshed the library, found
no admin matches, and verified its root empty.
Broader null-timestamp, boundary-delay, concurrent-change, and large-catalog
qualification remains open; retain periodic full scans for deletion and outage
reconciliation.

A separate live metadata-projection run on 2026-12-15 indexed one isolated
item, updated its NFO overview, and used Jellyfin's targeted `FullRefresh`.
Viewer readback confirmed the new overview. The production-adapter delta
remained `full_scan=false`, received one item, and projected the updated
overview. Initially the item response omitted `DateLastSaved`, leaving
`source_revision` unchanged because the adapter fell back to static
`DateCreated`. The adapter now fingerprints the stable projected metadata
when `DateLastSaved` is absent, excluding viewer-specific `UserData`; unit
coverage confirms metadata changes advance the revision while playback
progress changes do not. A repeated live run confirmed the overview projection
and a changed `source_revision`. Other projected fields and server update
patterns remain open. The exact test item/file and temporary index were
removed, and admin search and the qualification root were empty. Protected
evidence:
`/home/matt/.config/ozma/media-qualification/evidence/jellyfin-delta-selectivity-2026-12-15/changed-metadata-projection.json`.
The corrected five-minute overlap result is recorded above; null-timestamp
filter behavior and broader provider change patterns remain open.

A final Phase 3 live run indexed the temporary item into a fresh private
index, then repeated an incremental sync with a deliberately invalid test
token. Jellyfin returned HTTP 401; the adapter recorded `revoked`, retained
the catalog row as `unknown`, and preserved the last full-scan watermark. This
tests the credential-rejection path without revoking the real account. After
removing the media and exact stale Jellyfin item, a valid complete full scan
received zero items and marked the prior row `stale`; the fresh catalog view
no longer returned it. The persistent index and source files were untouched
after the run. Protected report:
`/home/matt/.config/ozma/media-qualification/evidence/jellyfin-catalog-sync-2026-12-14/live-outage-and-deletion-reconciliation.json`.

`controller/delivery_offers.py` now supplies a side-effect-free selector for
separate work, edition, and rendition offers. It filters by the exact viewer
scope, per-offer playback grant and grant lifetime, fresh readiness evidence,
resolution, and required audio/subtitle tracks. A preferred activatable offer
can be selected with its startup estimate when the request permits that wait;
readiness and activation evidence carry independent timestamps and bind to the
offer's source revision. The result remains
`activatable`, and the selector never wakes storage or claims the estimate is
guaranteed. The selection now retains the exact active grant ID that admitted
it, so a downstream placement can bind to the same authority decision.
`MediaIndex` persists these offers and grants with exact principal
scope, rejects stale offer updates, and makes revocation terminal for a grant
ID. A restart fixture selects the same offer and falls back from the 2160p
bulk copy to the 720p ready copy after its playback grant is revoked. Unit
fixtures also cover wait limits, scope isolation, stale readiness, and track
requirements. `controller/media_placement.py` adds a verified staged-copy
primitive: it requires a staging directory outside the scan root on the same
filesystem, checks free-space headroom, rejects path traversal and symlinked
destination parents, bounds size, verifies the caller's SHA-256 and stable
source file identity, and publishes by atomic no-overwrite link. A matching
existing destination is idempotent. This receipt proves bytes were copied;
concurrent retries for the same target serialize, and staging names are bound
to the job and destination. A copy receipt alone does not imply Jellyfin
visibility or playback. Automatic offer discovery and policy target selection
are not wired to catalog search. `MediaIndex` now stores deterministic,
idempotent placement jobs scoped to a principal and work, with `planned`,
`copying`, `copied`, `verified`, and retryable `failed` states. Each attempt
is recorded;
the atomic staged copy can resume after restart, and a retry can reconcile an
already-published destination by verifying its hash even if the source has
since disappeared. Receipt identity, source revision, hash, and destination
must match the persisted job before the copy is recorded.
`JellyfinCatalogAdapter.verify_placed_item` provides a bounded readback probe
for an item Jellyfin has already indexed:
it confirms the token resolves through `/Users/Me` to the intended viewer,
checks exact path, title, year and provider edition IDs, verifies the selected
media source's codec and resolution, then requests and reads exactly one byte
from an authorized HTTP range. It returns revision-bound destination-readback
evidence bound to the provider item, selected video properties, expected file
hash, and canonical destination path, but does not request a library scan.
`refresh_jellyfin_source_offer` refreshes a known rendition by resolving its
path beneath configured local roots, hashing the stable file, and invoking
that readback probe; `MediaIndex.publish_verified_offer` atomically stores
the fresh readiness evidence and supplied viewer grant, and checks that the
provider item is still fresh at the same catalog revision. Stale or missing
catalog rows cannot publish. This operation does not discover work/edition
mappings or request a library scan.
`MediaIndex.complete_placement_offer` atomically binds that evidence to the
copied job, a ready offer for the same work, viewer, item and rendition, and
an externally supplied currently valid `playback.read` grant.
Only then does the job become `verified` and the offer become selectable;
repeating the same completion is idempotent. Existing SQLite placement tables
are migrated to allow the verified state. Mock transport and catalog tests
cover successful readback and offer selection, wrong viewer and item identity,
denied stream authorization, mismatched rendition, ignored ranges, scope
mismatch, and atomic/idempotent publication. Live Jellyfin readback remains
unqualified. `MediaIndex.list_stale_placement_jobs`
and `recover_stale_placement_copies` now expose a bounded worker path to find
old `copying` records and retry them. The operator supplies a cutoff longer
than the normal copy duration; recovery reconciles a destination already
published before a crash by checking its content hash, without requiring the
source to remain online or its grant to remain active; when no verified
destination exists, the copy cannot resume unless the source grant is still
valid. Expired or changed authorization marks the stale job failed and does
not prevent the recovery batch from continuing. Durable job creation requires
a source grant ID and validates the scoped ready source offer, current
playback grant, five-minute observation freshness, source revision, content
hash, source path fingerprint, and rendition facts. The source grant is
rechecked before every new copy attempt.
`JellyfinCatalogAdapter.resolve_local_item_path` now resolves a scoped item
path only when it is a regular file beneath explicitly configured source
roots. `plan_placement_for_request` selects a fresh ready rendition and carries
its exact grant ID into `plan_placement_from_jellyfin_offer`, which combines
the persisted offer/grant with the resolver and creates the idempotent,
capacity-reserved job. The index rechecks authorization, path fingerprint, and
capacity in its transaction. The viewer-scoped working-set policy selects
pins and latest episodes from one complete catalog snapshot and plans
edition- and source-revision-specific copy paths as an all-or-nothing
capacity-reserved batch, preserving a prior revision until its successor is
verified. The placement worker executes planned batches with `--execute-planned` and can
poll in `--watch` mode; it rejects uninitialized databases and reports
aggregate states without media paths. Policy and job status/cancel routes are
bound to the configured viewer. No deployment database path, service unit, or
timer is configured, and deployed timeout behavior remains unqualified.
`MediaIndex.configure_placement_capacity` now stores a managed byte budget
and physical free-space reserve per destination root. When a
budget is configured, job creation reserves the source's expected size in the
same SQLite transaction as the job; deterministic retries do not reserve
twice, and concurrent job creation cannot oversubscribe that budget. A
successful receipt commits the reservation, while failed attempts retain it
for retry. Working-set planning requires configured capacity and refreshes the
destination inventory before creating its batch.
`MediaIndex.cancel_planned_placement_job` can atomically abandon an unstarted
job or a failed attempt and release its reservation after verifying there is
no destination entry or deterministic staging artifact. Active copies and
copies with receipts remain ineligible. Abandonment is terminal and blocks
retries. Cancellation and worker start serialize transactionally; a concurrent
qualification test confirms exactly one transition wins. The job-state schema
migrates existing reservation rows while preserving their foreign-key
binding. Verified cache copies now support
durable `evicting`/`evicted` states. Eviction takes an exclusive file lock,
checks the receipt hash, defers while an active reader or HLS session holds
the copy, withdraws cache eligibility before unlink, then marks the destination
catalog row stale and releases its committed reservation. Interrupted unlinks
are retried by the worker; an evicted deterministic target can be planned and
verified again with a fresh grant. Before
copying, the worker also checks actual same-filesystem free
space against the larger configured or job-level reserve. This is opt-in per
destination. An operator can reconcile the destination inventory with
`python -m controller.media_placement_worker --database <existing-index.sqlite>
--reconcile-capacity-root <configured-root>`; the scan rejects symlinks and
special files and has a configurable file-count bound. For periodic scans,
add `--watch --inventory-interval-seconds <seconds>`. The worker can refresh
the configured viewer catalog and plan enabled working-set policies with
`--plan-policies`; combine it with `--watch` to poll for policy targets and
with `--execute-planned` to execute the resulting durable jobs. Planning is
bounded by the complete catalog snapshot, policy revision, current source
grants, and configured capacity. This is polling orchestration, not an
event-driven offer refresh or a scheduled wake policy. Deployment capacity
configuration and load qualification, failure and retry load targets,
production eviction qualification, live destination readback, service/timer
wiring, and production lag targets remain open, so the two-centre readiness
and placement acceptance is not met.

Full Jellyfin scans now write each page to an unpublished
provider/principal-scoped generation. Page writes are idempotent; the primary
key rejects repeated identities, and publication verifies the expected unique
item count. One SQLite transaction copies the generation into the live index,
marks absent items stale, advances the snapshot revision, and removes staging
rows. Search sees the old or new complete view. Failed requests discard their
generation; process-abandoned generations are removed after one day at the
next full scan. Publication tracks scan start separately from completion and
rejects a staged generation whose start predates the current full-scan
snapshot. This lets a later-started scan publish even when it finishes after a
previous scan, while preventing an older slow scan from overwriting newer
state. Both staged and single-batch full-scan APIs enforce this ordering. A
deterministic ordering test covers accepted later-started scans, rejected
older staged and direct scans, and catalog preservation; schema migration
backfills the start marker for existing snapshots. The latest Jellyfin
catalog, media-index, migration, and native-library regression run passed 95
tests on 2026-12-14. The full Jellyfin scan no longer retains all pages in
memory.
The adapter defaults to 200-item HTTP pages and groups converted pages into
bounded 500-item SQLite staging transactions. Incremental deltas remain
bounded in memory and commit as one batch. Search caps both returned rows and
SQLite virtual-machine work for substring `LIKE`; queries that exceed the
one-million-instruction budget terminate with `CatalogSearchTooBroad` rather
than scanning the entire scope. The API maps this condition to 422. Substring
search can still inspect rows up to that budget and broad queries can be
rejected; only prefix mode has an indexed title range. `MediaIndex.search_page`
provides HMAC-signed keyset cursors bound to
scope, normalized query, provider/freshness filters, mode, page size, and a
per-principal snapshot revision. Any sync or freshness change invalidates the
cursor instead of mixing pages from different snapshots. Unicode casefold sort
keys use a composite NOCASE index for keyset ordering and prefix range seeks.
The full production query plan verifies a scoped title range for prefix mode;
substring mode uses a bounded scan. `MediaIndex` uses WAL for
concurrent readers and checks the database and WAL sidecar permissions. The
repeatable harness is [benchmark_media_index.py](../scripts/benchmark_media_index.py).
On a local synthetic 100,000-item catalog (Python 3.12.3, SQLite 3.45.1,
Linux), with a foreground search loop during three 500-item staged scans,
peak RSS was 30,132 KiB. A one-item terminal lookup visited an estimated 1 row
in prefix mode and 100,000 rows in substring mode; SQLite reported 36 versus
600,068 VM steps. Concurrent p95 was 0.869 ms for prefix and 27.175 ms for
substring across 1,738 samples per mode. Median update staging took 9.117 s
and publication took 1.149 s in that run. A separate one-scan page-size
comparison measured staging at 8.023 s, 2.557 s, and 1.990 s for 100, 500,
and 1,000 records per stage transaction; 1,000-record batches used about 1 MiB
more process memory and had a longer publication transaction. With the new
one-million-instruction budget, a warm no-match substring query on a separate
100,000-item synthetic catalog returned in 12 ms, while prefix lookup returned
the expected terminal item. This is one local observation, not a latency SLO.
The 2026-12-14 benchmark refresh also assigns a unique TMDB ID to each
synthetic catalog item and measures exact identity-candidate lookup. The
terminal ID returned one matching row without truncation in 1.354 ms at 1k,
6.799 ms at 10k, and 50.493 ms at 100k items. In the 100k case, median update
staging was 2.533 s, publication 1.280 s, and foreground search p95 was
1.444 ms for prefix and 25.211 ms for substring; peak RSS was 31 MiB. This
measures one local synthetic scope and terminal-key hit, not provider paging,
production data shape, or a deployment latency SLO.
The latest 2026-12-14 100k run used ten staged updates with concurrent scoped
search and unique TMDB IDs
([`benchmark_media_index.py`](../scripts/benchmark_media_index.py),
`--sizes 100000 --repeats 10`). It ran on Python 3.12.3 and SQLite 3.45.1,
and returned 2,141 queries per search mode; concurrent
p95 was 1.255 ms for prefix and 22.896 ms for substring. Median update staging
was 2.462 s and publication 1.271 s; the terminal exact-identity lookup
returned one row without truncation in 50.324 ms. Peak RSS was 32,300 KiB and
the final database was 76,939,264 bytes. Prefix lookup matched one row and
used 36 SQLite VM steps; substring search estimated 100,000 rows in scope and
used 600,068 VM steps.
These ten rapid local updates add a repeat distribution under concurrent
search, but remain generated data and short-duration load, not provider-shaped
payload, production concurrency, or a deployment SLO.
These are local
synthetic observations with substantial run-to-run timing variation, not
deployment targets. The harness also checks restart initialization and
abandoned-generation cleanup. A separate process-kill test stops publication
after the live rows have been copied but before stale marking, reopens the
database, verifies the prior complete view and cursor, then retries the staged
generation successfully. Live Jellyfin behavior and production load remain
open P4/S3 qualification items.

A further 2026-12-14 run of the same 100k/10-update benchmark returned 2,137
queries per search mode. Concurrent p95 was 1.527 ms for prefix and 23.444 ms
for substring; median update staging was 2.560 s and publication 1.272 s.
The terminal identity lookup returned one row without truncation in 49.029 ms;
peak RSS was 32,752 KiB and the database was 76,939,264 bytes. Prefix mode
visited one estimated row and used 36 VM steps; substring mode estimated the
full 100,000-row scope and used 600,068 VM steps. Restart initialization took
10.2 ms and removed one abandoned generation in 5.4 ms. This repeat is
synthetic short-duration load and does not establish provider-shaped behavior
or a deployment latency target.

A fresh 2026-12-15 rerun of `python3 scripts/benchmark_media_index.py
--sizes 100000 --repeats 10` still completed all ten staged updates with
concurrent scoped searches. Prefix and substring search each returned 2,102
queries; concurrent p95 was 2.171 ms and 29.504 ms, respectively. Median
staging was 2.884 s, publication 1.416 s, and terminal exact-identity lookup
62.923 ms for one non-truncated match. Peak RSS was 31,696 KiB. Prefix mode
visited one estimated row and used 36 SQLite VM steps; substring mode visited
the 100,000-row scope and used 600,068 steps. Restart initialization took
14.8 ms and removed one abandoned generation in 5.5 ms. The expected indexed
prefix and bounded substring behavior remains intact in this local synthetic
run; latency variation reinforces that these measurements are not deployment
SLOs.

The configured Xvfb/mpv virtual receiver passed a local playback smoke check
with a generated 15-second 1280×720 H.264 test clip. `voice_display.play`
confirmed the loaded file, decoded video parameters, an advancing position,
and an active receiver; a captured Xvfb frame showed the test pattern. This
proves local file-to-virtual-display playback only. A repeat check also
decoded 90 frames through mpv's X11 output on Xvfb (1280×720, H.264); audio
output was intentionally disabled for the virtual display run. Jellyfin
authorization and catalog selection, delegated-stream behavior, receiver
timing and controls, and cleanup remain unqualified for the provider-backed
gate. Next, qualify configured instance capacities under concurrent load and
provider-delegated playback against a fixed Jellyfin asset and named receiver.
A fresh repeat on 2026-12-12 generated a five-second 1280×720 H.264 `testsrc2`
clip and played the local file through mpv's X11 video output on a private
Xvfb display. mpv remained active after two seconds, and an X11 capture from
the virtual display produced a 1280×720 frame with RGB channel means of
124.3, 129.7, and 125.8. The capture was nonblank. Audio output was disabled
for this virtual-display run. The generated media and capture are retained in
`/tmp/ozma-virtual-media.aUUmdW` for this session. This confirms local file
decode and virtual display rendering; it does not exercise Jellyfin, receiver
controls, audio, or physical output.

An additional replay on 2026-12-12 loaded that clip into the configured
virtual receiver at `/tmp/opencode/ozma-jellyfin-display/mpv.sock`. After two
seconds, mpv reported a playback position of 1.967 seconds and decoded
1280×720 `yuv420p` video with BT.709 primaries and matrix; an X11 root capture
was a 1280×720 RGB PNG. The file probes as H.264. This is a fresh confirmation
that media played to the virtual output; it remains a local software/display
check and does not qualify provider access, audio, delegated session behavior,
or physical receiver behavior.

A further replay through the configured mpv IPC socket on 2026-12-12 loaded
the same H.264 test clip, read back a playback position of 1.5 seconds, and
captured a 1280×720 RGB frame from the configured Xvfb display. The clip played
to the virtual output. This repeats the local video-only check and does not
close the Jellyfin delegated playback gate.

The reproducible [virtual A/V output qualification script](../scripts/qualify_virtual_media_output.sh)
generates and plays a 15-second 640×360 H.264/AAC test clip through Xvfb and
a temporary PipeWire/PulseAudio null sink. The latest 2026-12-12 run captured
the expected white video region (RGB mean 255) and a 439.67 Hz tone burst. It
reported 60 mpv `avsync` samples with p95 5.2 ms and maximum 10.8 ms; two
earlier runs reported p95 7.9 ms and 7.1 ms, with 12 ms maxima. These are mpv's
internal software timing estimates for local virtual outputs, not independent
A/V measurement at a receiver. They do not establish perceptual quality or
qualify Jellyfin, Kodi, physical outputs, or provider session behavior.

The same local fixture also passed virtual-receiver control checks: playback
advanced from 0.6 seconds, an absolute seek reached 2.3 seconds, pause read
back as true, resume advanced to 2.6 seconds, and stop returned the receiver
to mpv's idle state. Commands were acknowledged and properties read back over
mpv IPC. This qualifies local file controls only; it does not establish
provider session cleanup, reconnect behavior, or physical receiver controls.

A repeat qualification on 2026-12-13 played a generated 15-second
H.264/AAC clip through Xvfb and a temporary PipeWire/PulseAudio null sink.
The captured 640×360 frame contained the expected white test region (mean
255.0/255); the virtual audio monitor captured a 439.67 Hz tone (RMS 14,188).
mpv reported 60 A/V sync samples, with 5.2 ms p95 and 10.8 ms maximum drift.
Artifacts are in `/tmp/ozma-av-virtual.LINBrY`. This repeats local virtual
video and audio output qualification only; provider access and physical
receiver behavior remain open.

A further run of [`qualify_virtual_media_output.sh`](../scripts/qualify_virtual_media_output.sh)
on 2026-12-13 again played the generated clip through Xvfb and the virtual
PipeWire/PulseAudio sink. The captured video test region measured 255.0/255;
audio measured 439.67 Hz at RMS 14,188. mpv reported 58 A/V sync samples,
with 7.9 ms p95 and 12.0 ms maximum drift. Artifacts are in
`/tmp/ozma-av-virtual.K3dcRv`. This verifies local virtual output for this
synthetic clip, not live provider delivery, seek/resume on a network stream,
or receiver hardware.

After fetching `origin` on 2026-12-13, the same qualification passed again;
`HEAD` remained equal to `origin/main` (`d6e7d653`). mpv decoded the generated
640x360 H.264/AAC clip to Xvfb and the virtual audio sink. The captured test
region measured 255.0/255, audio measured 439.67 Hz at RMS 14,188.2, and 59
A/V sync samples had 5.7 ms p95 and 9.7 ms maximum. Artifacts are in
`/tmp/ozma-av-virtual.8Zjpsw`. This remains a synthetic local virtual-output
baseline; it does not exercise provider-served media or physical output.

After the latest `git fetch origin` on 2026-12-13, `HEAD` still equals
`origin/main` (`d6e7d653`). A fresh run of
[`qualify_virtual_media_output.sh`](../scripts/qualify_virtual_media_output.sh)
played its generated 15-second H.264/AAC clip through Xvfb and the virtual
PipeWire/PulseAudio sink. The 640×360 capture contained the expected white
region (mean 255.0/255); audio measured 439.67 Hz at RMS 14,188.2. mpv
reported 59 A/V sync samples, with 6.4 ms p95 and 10.8 ms maximum drift.
Artifacts are in `/tmp/ozma-av-virtual.2u0bAD`. This confirms the local
virtual-output path for this synthetic clip and does not qualify Jellyfin,
network delivery, or a physical receiver.

The qualification script now also exercises seek, pause, and resume against
that same virtual receiver. On 2026-12-13, the 15-second clip reached 4.77
seconds during the initial observation, sought to 8.00 seconds, held that
position while paused, and resumed through 8.50 seconds. Its video region
measured 255.0/255; the virtual sink captured 439.67 Hz at RMS 14,188.2. mpv
reported 59 A/V sync samples with 5.7 ms p95 and 9.7 ms maximum offset.
Artifacts are in `/tmp/ozma-av-virtual.nKNgqa`. This remains synthetic local
file control and output evidence, with no provider stream or physical receiver.

After fetching `origin` on 2026-12-13, `HEAD` still matched `origin/main` at
`d6e7d6537`. A fresh run generated a 15-second H.264/AAC clip, rendered its
640×360 video through Xvfb, and played audio to the temporary virtual sink.
The captured test region measured 255.0/255; audio measured 439.67 Hz at RMS
14,188.2. mpv observed 59 A/V sync samples with 6.4 ms p95 and 10.8 ms maximum
offset. Playback advanced to 4.77 seconds, sought to 8.00 seconds, held while
paused, and resumed to 8.50 seconds. Artifacts are in
`/tmp/ozma-av-virtual.4rDRbg`. This confirms local synthetic media playback,
virtual audio/video output, and local controls. It does not qualify provider
delivery, network-stream recovery, or physical receivers.

A further run on 2026-12-13 of the same fixture produced 58 sync samples with
6.4 ms p95 and 10.8 ms maximum offset. Playback advanced to 4.70 seconds,
sought to 8.00 seconds, held while paused, and resumed past 8.50 seconds; the
captured video region measured 255.0/255 and audio measured 439.67 Hz at RMS
14,188.2. Artifacts are in `/tmp/ozma-av-virtual.2y9bXu`. This repeats local
synthetic virtual-output qualification only.

Another 2026-12-13 run of [`qualify_virtual_media_output.sh`](../scripts/qualify_virtual_media_output.sh)
played its generated 15-second H.264/AAC clip to Xvfb and a temporary
PipeWire/PulseAudio null sink. mpv advanced to 4.80 seconds, sought to 8.00
seconds, held while paused, and resumed to 8.50 seconds. The captured video
region measured 255.0/255; audio measured 439.67 Hz at RMS 14,188.2. Sixty
sync samples had 5.2 ms p95 and 10.8 ms maximum offset. Artifacts are in
`/tmp/ozma-av-virtual.1Py0fZ`. This confirms local synthetic virtual-output
playback and controls only; it does not measure perceived sync or qualify
provider delivery, network-stream recovery, or a physical receiver.

A repeat on 2026-12-13 again played the generated A/V clip through Xvfb and
the temporary virtual sink. Video test-region mean was 255.0/255, audio was
439.67 Hz at RMS 14,188.2, and 60 A/V sync samples had 5.2 ms p95 and 10.8 ms
maximum offset. Playback advanced to 4.80 seconds, sought to 8.00 seconds,
remained paused there, and resumed to 8.53 seconds. Artifacts are in
`/tmp/ozma-av-virtual.N2tj78`. This is local synthetic media and software
virtual-output evidence; it does not cover provider streaming or receiver
hardware.

The controller now registers the documented media-router health, search, and
play endpoints. Search is read-scoped and bound to the configured named Ozma
user; playback is write-scoped; health is admin-only and strips provider URLs
and error bodies. The provider viewer is configured server-side rather than
chosen in a request. Kodi command/readback ambiguity returns an explicit
`playback_outcome_unknown` result. Media search now reports
`complete=false` and names unavailable providers when it returns partial
results, so a provider outage cannot be presented as a complete no-match
search. Voice play results carry the same search completeness evidence, and
incomplete zero-result searches report `search_incomplete`. Provider error
details are kept out of the API response and logs. Focused router/API
qualification passes 24 tests, covering scopes, user binding, evidence,
health sanitization, partial search, and unknown playback outcomes; together
with API governance and voice watch tests, the current regression run passed
72 tests. Configure
`OZMA_MEDIA_ROUTER_PRINCIPAL_USER_ID` for an operator-approved Ozma identity
before enabling search or playback. Local tests do not establish live provider
behavior.

The FFmpeg parser compatibility step is covered by captured two/three-position
fixtures, empty/unrecognized-output checks, unavailable-binary handling, and
one installed-build test. Remaining parser evidence is one real build and
receiver sample per supported family. The local catalog now covers signed
keyset cursors, Unicode ordering/search, wildcard escaping, filter/scope
binding, stale-snapshot rejection, schema migration, staged-generation
publication and cleanup, WAL sidecar permissions, and production-query prefix
plan selection. The repeatable harness covers 1k, 10k, and 100k catalogs with
search work, foreground p95, stage/publish duration, peak RSS, page size, and
restart cleanup. A fault-injection test aborts publication after staged items
have been copied but before stale marking, verifies the previous catalog and
watermark remain intact, then retries successfully. A separate hard-kill test
confirms the same recovery after process termination. The poller accepts a
bounded page-size setting; choosing its production value, acceptance bounds,
the 24-hour full-scan cadence, and live Jellyfin behavior remain open. An
adapter regression now exercises a real incremental HTTP 503: the current
catalog remains available as unknown, the sync state becomes unavailable,
and recovery forces an unfiltered full scan that marks a deleted item stale.
Separate coverage verifies the five-minute overlap query and that delta sync
does not stale items absent from its result. `test_jellyfin_catalog.py` passes
21 tests. This verifies adapter behavior under controlled responses, not
Jellyfin's deployed timestamp-filter semantics. Next: (1) verify page size,
full-scan cadence, and latency limits against production catalogs; (2) confirm
the outage behavior on the deployed Jellyfin version; and (3) qualify
delegated Jellyfin playback of a fixed asset for first frame, audio drift,
seek, resume, and cleanup. Keep provider parity and native transforms behind
those measured runtime results.

**Deployed Jellyfin delta-overlap qualification (2026-12-15):** I ran
`scripts/qualify_jellyfin_delta_selectivity.py` with the private qualification
credentials against the isolated, empty `/bulk/media/ozma-qualification`
library. The production `JellyfinCatalogAdapter` completed a one-item full
baseline, then made 11 regular overlap polls receiving the unchanged control
while it remained in the five-minute window. On poll 12, the saved cutoff was
61.321 seconds past the control's Jellyfin change timestamp. The subsequent
incremental scan completed without a full scan, received exactly the new item,
projected its NFO overview, retained the unchanged control, marked no items
stale, and preserved the full-scan watermark. This verifies the deployed
Jellyfin timestamp filter and configured real-time library monitor for this
fixed synthetic workload. Cleanup deleted both exact Jellyfin item records
(HTTP 204 each), refreshed the library (204), confirmed zero matches for both,
removed both media directories, and left the qualification root empty. The
sanitized evidence is
[`production-five-minute-overlap.json`](</home/matt/.config/ozma/media-qualification/evidence/jellyfin-delta-selectivity-2026-12-15/production-five-minute-overlap.json>)
(mode 0600). This closes the deployed overlap check for the two-item fixture;
it does not select production pagination/full-scan cadence or qualify outage
recovery on the deployed server.

**Jellyfin page-size survey (2026-12-15):** A read-only measurement of the
admin-visible catalog found 19,225 Movie/Series/Episode records. At five
representative offsets for each requested page size, the largest response
bodies were 221,046 bytes at 100 items, 438,401 at 200, 1,111,386 at 500, and
2,219,698 at 1,000. Maximum request latency was 807.50, 800.65, 861.46, and
939.37 ms, respectively. The sampled pages stayed below the adapter's 4 MiB
body cap. Only counts, byte lengths, and timings were saved in
[`jellyfin-page-size-2026-12-15.json`](</home/matt/.config/ozma/media-qualification/evidence/jellyfin-page-size-2026-12-15.json>)
(mode 0600); no item records or credentials were saved. The configured
qualification viewer currently sees zero catalog items, so the admin-wide
sample is an upper-scope payload survey, not viewer-scoped poller qualification
and did not by itself justify changing the 200-item default. Full pagination
qualification below later resolves the page-size choice; viewer-specific
sync cadence remains open.

**Full Jellyfin pagination qualification (2026-12-16):** I scanned the entire
administrator-visible catalog with the same field list and 4 MiB page limit as
`JellyfinCatalogAdapter`, retaining only page counts, byte lengths, timings,
and transient item-ID uniqueness checks. All 19,449 reported Movie/Series/
Episode IDs were received exactly once at each qualified size. Page size 100
used 195 pages (max 755,219 bytes; max page latency 1.21 s), 200 used 98
pages (max 1,508,302 bytes; 2.10 s), and 500 used 39 pages (max 3,448,556
bytes; 4.37 s). A 1,000-item first page was 5,044,277 bytes, exceeding the
adapter's 4 MiB bound and was rejected. Evidence is in the mode-600
[`100`](</home/matt/.config/ozma/media-qualification/evidence/jellyfin-full-page-size-100-2026-12-16.json>),
[`200`](</home/matt/.config/ozma/media-qualification/evidence/jellyfin-full-page-size-200-2026-12-16.json>),
and
[`500`](</home/matt/.config/ozma/media-qualification/evidence/jellyfin-full-page-size-500-2026-12-16.json>)
reports; no item records or credentials were saved. Retain 200 as the
production page-size default: it paginates the complete upper-scope inventory
with substantially more headroom below the body cap than 500, while halving
the request count of 100. The configured qualification viewer still sees no
items, so this qualifies the payload and pagination bound against the larger
administrator scope, not viewer-specific filtering or sync cadence. The
provisional 24-hour full-scan interval remains subject to production cadence
qualification.

**Expired-watermark full-scan reconciliation on Jellyfin (2026-12-16):** I
ran the production `JellyfinCatalogAdapter` with the selected 200-item page
size and 24-hour interval against the live administrator-visible catalog. A
temporary index contained one synthetic fresh sentinel and a completed
full-scan watermark aged 86,556 seconds. `sync_incremental` selected and
completed an unfiltered full scan, received and indexed all 19,449 current
items, and marked the absent sentinel stale; the scan took 151.22 seconds.
The temporary index was removed, and the mode-600 report contains only
aggregate counts and timing:
[`jellyfin-full-scan-expiry-2026-12-16.json`](</home/matt/.config/ozma/media-qualification/evidence/jellyfin-full-scan-expiry-2026-12-16.json>).
This qualifies real provider pagination, projection, atomic publication, and
deletion reconciliation when the stored watermark is beyond the configured
interval. The worker checks every 60 seconds after each poll, but a continuous
24-hour production cycle has not been observed; the configured qualification
viewer has the one-item scoped scan here; the isolated 201-item viewer scan
below later closes large viewer pagination for one restricted library.
The first live adapter attempt found a provider item with `ProductionYear`
outside the normalized index range and correctly refused to publish a partial
snapshot. `_convert` now preserves that raw provider value while omitting it
from normalized `release_year`; three boundary/type regressions cover values
below and above the accepted range and booleans. The repeat completed the full
catalog successfully.

**Jellyfin outage recovery with live resynchronization (2026-12-16):** A
temporary transport returned one controlled HTTP 503 for the incremental
request; it did not interrupt the shared Jellyfin service. The adapter marked
the sync unavailable and the cached sentinel `unknown`, preserving it without
claiming deletion. The next poll used the live Jellyfin transport and, because
the prior sync was unavailable, sent an unfiltered full scan. It received and
published all 19,449 administrator-visible items in 98 pages, changed the
absent sentinel to stale, and completed in 153.35 seconds. The mode-600 report
is
[`jellyfin-outage-recovery-2026-12-16.json`](</home/matt/.config/ozma/media-qualification/evidence/jellyfin-outage-recovery-2026-12-16.json>);
the temporary index was removed, with no item records retained. This verifies
fail-closed state and live resynchronization after an injected outage response;
the shared server itself was not taken offline.

**Deployed catalog-worker continuity observation (2026-12-16):** The
deployed `ozma-controller` is healthy and has emitted 684 completed
Jellyfin catalog poll records since its start at 2026-12-15 02:30:01 UTC.
The observed window ran from 02:30:12 through 13:58:58 UTC; all 684 polls
completed as incremental (`full=False`) with zero visible items. The last
durable full-scan watermark was 2026-12-14 21:31:07 UTC, so the configured
24-hour policy should trigger its next deployed reconciliation at or after
2026-12-15 21:31:07 UTC (2026-12-16 08:31 AEDT), if the service remains up.
The sanitized snapshot is
[`deployed-catalog-worker-observation-2026-12-16.json`](</home/matt/.config/ozma/media-qualification/evidence/deployed-catalog-worker-observation-2026-12-16.json>); it stores aggregate counts and times only, not item data or credentials. This advances
continuity evidence but does not yet prove a full 24-hour uninterrupted
worker cycle or the post-watermark full scan. This earlier observation predates
the isolated viewer-pagination pass below; nonempty-catalog freshness and the
continuous 24-hour cycle remain open.

**Viewer-pagination qualification cleanup (2026-12-16):** An attempted
201-entry, two-page qualification was interrupted before the production
adapter ran: the deployed incremental poller unexpectedly ingested 27 bare
test files on its first pass and six on subsequent passes, so the null
`DateLastSaved` behavior did not isolate this write from the deployed scope.
All 201 staged files were removed; exact Jellyfin deletion returned HTTP 204
for all 201 entries and a retry for the six residual pathless provider rows
returned HTTP 204 for each. Follow-up provider search returned zero entries
and the qualification root is empty. The deployed catalog briefly contained
33 fresh test rows; a full `JellyfinCatalogAdapter.sync` against the deployed
store completed with zero provider items and marked 40 absent rows stale,
including all 33 test rows. The deployed sync state is complete and the
service remains healthy; the post-reconciliation snapshot revision is 97 and
the next deployed poll at 2026-12-15 14:11:02 UTC completed with zero items.
Protected aggregate evidence is
[`jellyfin-viewer-pagination-2026-12-16.json`](</home/matt/.config/ozma/media-qualification/evidence/jellyfin-viewer-pagination-2026-12-16.json>).
This is cleanup and recovery evidence only; it is not a pagination pass. Do
not repeat viewer-scale staging while the deployed poller can read the same
scope. Continue with an isolated provider/controller scope that cannot write
to the deployed index. The corrective full scan reset the persistent
full-scan watermark to 2026-12-15 14:10:29 UTC; the next deployed interval
reconciliation is due at or after 2026-12-16 14:10:29 UTC. The prior
continuity observation's earlier due-time estimate was superseded by this
cleanup reconciliation.

**Isolated viewer pagination qualification (2026-12-16):** The retry used a
temporary Jellyfin virtual folder and least-privilege viewer restricted only
to that folder, with a separate temporary index. The deployed viewer's folder
policy excluded the test library, and its worker continued to poll with zero
items. The production `JellyfinCatalogAdapter` completed a full scan of all
201 visible test items at page size 200, issuing exactly two viewer-scoped
requests at offsets 0 and 200, publishing 201 fresh records, and marking the
absent sentinel stale. Cleanup returned HTTP 204 for all 201 exact item
deletions and for removal of both the temporary library and user; provider
search returned zero, the root was removed, and no test titles entered the
deployed index. Reusable procedure:
[`qualify_jellyfin_isolated_viewer_pagination.py`](../scripts/qualify_jellyfin_isolated_viewer_pagination.py).
Mode-600 aggregate evidence:
[`jellyfin-isolated-viewer-pagination-2026-12-16.json`](</home/matt/.config/ozma/media-qualification/evidence/jellyfin-isolated-viewer-pagination-2026-12-16.json>).
This closes large viewer pagination for one isolated viewer/library and the
selected page-size boundary; it does not establish broad concurrent catalog
change behavior or a 24-hour worker cycle.

**Viewer-scoped expired-watermark scan (2026-12-16):** Using the configured
qualification viewer and isolated Jellyfin library, I staged the pinned sample,
confirmed exactly one viewer-visible item, and seeded a temporary index with a
completed full-scan watermark older than 86,405 seconds. `sync_incremental`
selected an unfiltered full scan, indexed that viewer-visible item, and marked
the absent sentinel stale in 0.505 seconds. Cleanup deleted the exact Jellyfin
item (HTTP 204), refreshed the library (HTTP 204), found zero admin matches,
emptied the isolated root, and removed the temporary index. The mode-600
aggregate report is
[`jellyfin-viewer-full-scan-2026-12-16.json`](</home/matt/.config/ozma/media-qualification/evidence/jellyfin-viewer-full-scan-2026-12-16.json>).
This verifies viewer binding and full-scan behavior for one scoped item; it
also includes a viewer-scoped failure-recovery case. An injected 503 on the
incremental request changed both cached rows to `unknown` and marked sync
unavailable; the next live request omitted the delta filter, restored the
one visible item, and marked the absent sentinel stale in 0.633 seconds.
Cleanup again deleted the exact sample and emptied the library. This verifies
fail-closed recovery for the configured test viewer, but not a provider being
actually offline, pagination for a large viewer library, or an uninterrupted
24-hour worker cycle.

The latest benchmark was run on 2026-12-13 on Linux x86_64 with Python 3.12.3
and SQLite 3.45.1, in WAL mode with 500-item pages and three update scans per
catalog. It seeded and revised one synthetic viewer scope; concurrent
foreground searches repeatedly returned no matches. The table reports median
staging/publication time for the three updates and p95 concurrent search
latency; peak RSS is process high-water mark. The fresh repeat below showed
low 100k publication time and consistent indexed prefix work, while concurrent
search latency varied with the load available to this shared host.

| Catalog items | Queries per mode | Update stage median | Publish median | Prefix search p95 | Substring search p95 | Peak RSS |
|---:|---:|---:|---:|---:|---:|---:|
| 1,000 | 66 | 0.025 s | 0.015 s | 3.058 ms | 2.652 ms | 24.5 MiB |
| 10,000 | 285 | 0.241 s | 0.117 s | 2.791 ms | 6.420 ms | 28.5 MiB |
| 100,000 | 565 | 2.420 s | 1.002 s | 1.215 ms | 22.680 ms | 30.5 MiB |

At 100k, the measured prefix lookup visited one row and used 36 VM steps;
the matching substring query inspected the full 100k-row scope and used
600,068 VM steps. Abandoned-generation cleanup removed the injected stale
generation in 5 ms. This establishes repeatable synthetic scale data, not
production latency bounds: one scope, generated titles, a single concurrent
search thread, no provider pagination/network delay, and no production catalog
shape. The measurements do not select a production page size or scan cadence.
The 2026-12-13 repeat completed all three cases in 14 seconds; abandoned
generation cleanup was 3–5 ms, and initialization after reopen took at most
11 ms. The 100k update staged in a median 2.420 s and published in 1.002 s.
The current 100k case was also repeated with page sizes 200 and 1,000. Update
staging medians were 4.621 s, 2.571 s, and 1.885 s at page sizes 200, 500,
and 1,000; publication medians were 1.058 s, 1.006 s, and 1.020 s. Peak RSS
ranged from 29.4 to 30.0 MiB. The configured runtime exposes
`OZMA_JELLYFIN_PAGE_SIZE`, validated from 1 through 1,000; its default remains
200. The synthetic benchmark lacks real Jellyfin payload sizes and server
pagination costs, so it does not justify changing that default before live
viewer-scoped measurement.

An optional controller catalog poller is now wired behind a complete explicit
configuration: `OZMA_MEDIA_INDEX_PATH`, `OZMA_JELLYFIN_URL`,
`OZMA_JELLYFIN_API_KEY`, `OZMA_JELLYFIN_USER_ID`,
`OZMA_MEDIA_PRINCIPAL_SCOPE`, and `OZMA_MEDIA_PRINCIPAL_USER_ID`. The scope
and user ID bind the provider catalog to one named Ozma login. Before each
sync it checks Jellyfin `/Users/Me`
and requires the returned user ID to match the configured viewer. It then
syncs only into that configured principal scope and stops on controller
shutdown. With no settings it remains disabled; partial configuration is
reported without starting a sync. Bounded keyset search is exposed at
`GET /api/v1/media/catalog/search` and enforces the same named-user mapping.
The live qualification now exercises this provider client against Jellyfin
12.0.0 with a dedicated viewer and private initialized index. It completed a
viewer-scoped full sync with one Sintel item, then a full reconciliation after
cleanup marked that item stale. A follow-up app-startup integration probe
loaded the same private configuration, started the catalog worker, returned
HTTP 200 for a named-user catalog search, and returned 403 for an unmapped
JWT user. That probe exposed a four-value runtime tuple being passed to the
three-argument sync worker; startup now passes only index, adapter, and scope,
with a regression test for the binding. The production API app's startup path
was exercised locally through TestClient against the live Jellyfin service;
the same startup also configured the private Seerr/movie-watch runtime. A
mapped viewer's empty watch list returned HTTP 200 and an unmapped user's
watch-list request returned 403. Live `GET /api/v1/media/discovery/seerr?q=Sintel`
returned the exact `movie:tmdb:45745` result under `catalog_projection=joined`,
with availability left `not_checked` and no catalog items after cleanup; the
search did not submit a request. The long-running deployed controller service
was not yet configured when this local startup probe ran. It was deployed
later on 2026-12-15; the current Compose environment contains the catalog,
viewer-scope, media-index, and receiver-origin settings, and its health and
container HLS NVENC path are qualified above. The local TestClient result does
not prove that the long-running instance completed a provider catalog sync.
That gap has since been checked directly: the deployed sync state is complete
at snapshot revision 83, with the latest incremental completion at
2026-12-14 22:24 UTC and the last full scan at 21:31 UTC. All 23 cached
Jellyfin rows are stale after cleanup, and an authenticated search through the
deployed API returned HTTP 200 with zero Sintel matches for the mapped
qualification viewer. Protected mode-600 evidence is
`/home/matt/.config/ozma/media-qualification/evidence/deployed-jellyfin-catalog-2026-12-15/viewer-bound-search.json`.
This confirms deployed provider-sync state and viewer-bound search against an
empty library; it does not qualify current media metadata or broad outage
recovery behavior.
Later sections qualify one production-overlap delta, metadata change, provider
playback, request-watch restart/continuation, and named-client playback. Exact
null-`DateLastSaved` behavior under broader concurrent changes, outage
recovery, large catalogs, and the complete provider/client operation matrix
remain open qualification gates.

Native-only startup also accepts `OZMA_MEDIA_INDEX_PATH`,
`OZMA_MEDIA_SOURCE_ROOTS`, `OZMA_MEDIA_PRINCIPAL_SCOPE`, and
`OZMA_MEDIA_PRINCIPAL_USER_ID`; it exposes the scoped catalog and delivery API
without starting the Jellyfin poller. Run
`python3 scripts/register_local_media_library.py --index <absolute-path> --principal-scope <scope>`
after setting the source-root allowlist to scan and publish native offers.
Native-only mode was exercised locally on 2026-12-14; it does not supply
external metadata identity, provider integrations, or deployed authorization
evidence.

The qualification host runs Jellyfin `queen` 12.0.0 at `127.0.0.1:8096` and
Seerr 3.5.1 at `127.0.0.1:5055`. A dedicated Jellyfin viewer was created and
validated during the 2026-12-14 runs, then linked to a Seerr account. The
private mode-600 qualification file contains scoped settings and API tokens.
Use Jellyfin's `Authorization: MediaBrowser ... Token=...` header; raw
`X-Emby-Token` probes were not representative of the configured clients. The
controller's catalog adapter uses the full authorization scheme. This
configuration is kept out of the deployed controller environment.

After correcting the authorization scheme, the stored admin token returned
HTTP 200 from `/Users`, the stored viewer token returned HTTP 200 from
`/Users/Me`, and the configured Seerr key returned HTTP 200 from its status
route. The Seerr qualification user readback matched the intended Jellyfin
viewer. The viewer-scoped production adapter completed a full sync; its library
was empty before the new playback sample was staged. This supersedes the
earlier raw-token HTTP 401 result.

### Phase 4 — Cross-provider discovery and request fulfilment

Add source ranking, edition disambiguation, time-aware availability, and
provider capability reporting. Reuse the existing Seerr request and Jellyfin
watch workflow, and optional Radarr observations. Make requests durable,
confirm consequential actions, deduplicate retries, track transitions through
import, and offer continuation when media becomes available. Each acquisition
adapter is independently scoped; add Sonarr and season requests in a follow-on.
The durable viewer-scoped watchlist API is implemented. It stores stable work
IDs independently of provider availability, deduplicates by work ID within a
named JWT user's scope, survives controller restart in the media index, and
does not itself request acquisition or playback. Unit and API tests cover
idempotency, same-title distinct works, cross-user isolation, removal, and
operation with `OZMA_MEDIA_INDEX_PATH` alone. The API implementation is
qualified locally. The native media UI now loads this viewer's watchlist,
supports saving an unavailable movie by stable TMDB ID, shows when a saved
work appears in catalog search, and exposes Play as a separate action. The
authenticated `GET /api/v1/media/discovery/seerr` searches exact movie
matches without submitting a request and labels availability `not_checked`;
results use stable `movie:tmdb:<id>` work identities. The Chromium fixture
searches the Seerr UI, saves an unavailable fixture by that identity, verifies
no HLS session starts, finds the saved work in catalog search, and then plays
only after a separate explicit action. This qualifies the UI flow against a
simulated Seerr/catalog/watchlist API. The 2026-12-15 live provider probe
confirms exact Seerr identity and the linked viewer's unavailable Jellyfin
state. A separate live controller API run exercised Seerr discovery and the
empty viewer-scoped catalog join; positive matching to a fresh catalog item
and delivery offer was still synthetic evidence at that point. The later
deployed positive join is recorded in the live qualification section above.
On 2026-12-13 the full
Chromium run passed in Chromium
159.0.8154.6, decoded 640×360 HLS through 5.77 seconds, completed a segmented
seek, verified the saved-work flow, subtitle selection, progress checkpoint,
and restart resume at or beyond 5.76 seconds. It made 12 authenticated HLS
requests against the fixture. Seerr discovery now joins fresh catalog records
by exact TMDB work identity inside the catalog's bound viewer scope; it never
joins by title. The response retains provider IDs, edition identity, source
revision, catalog observation time, and freshness. Matching delivery offers
are included only when their provider item and source revision match that
fresh record, with offer readiness observation kept separate from a live
playback-grant check. Seerr availability remains `not_checked`; discovery does
not submit a request or start playback. API fixtures prove same-work matching
and exclude a same-title/different-TMDB item, a stale catalog record, and a
record in another viewer scope. This local read-only join is not live-provider
qualification. A durable provider-neutral acquisition projection now keeps
Seerr request state distinct from local playback watches and reconciles
uncertain outcomes by read-only status checks. Voice requests can optionally
bind `OZMA_SEERR_REQUEST_SERVER_ID`, `OZMA_SEERR_REQUEST_PROFILE_ID`, and
`OZMA_SEERR_REQUEST_ROOT_FOLDER` as an all-or-none per-request Radarr target;
the root must be a safe absolute provider path. This lets an operator direct a
test request to an isolated profile and root without changing Seerr's global
default. The dedicated viewer token,
matching provider user ID, and fixed Sintel test movie have now been exercised
live. Seerr request acceptance, Radarr download and import, viewer-scoped
catalog reconciliation, and authorized offer rediscovery passed for this
sample; the request, imported file, and provider item were removed after the
run. The lost-reply qualification used the same test movie and an explicit
HD-720p qualification target: after Seerr accepted one POST, the request
process was killed before its caller received the response. A fresh
`--resume-watches` process recovered `submitting` through `unknown` to
`accepted` by reading Seerr status, with one request total. The 12-second
viewing intent expired while the acquisition remained accepted. Seerr's
request `DELETE` returned 204 and left a terminal status-4 history row, which
the adapter now treats as inactive; the Radarr record and local test watch
were cleaned up, and SABnzbd remained paused. Live request-status readback
also recovered the provider request ID after a lost reply. This qualifies
live request deduplication and restart/expiry state, not a live download from
the shared paused client. Source activation and cache placement still require
observed wake, copy, grant, and residency evidence.
Full-feature direct-play authorization and playback after Radarr import have
passed in mpv. A fresh Seerr request-to-import-to-viewer-playback pass and one
external watch continuation under the explicit autoplay policy are recorded
near the top of this plan. First-frame timing and independent A/V drift now
pass on one short direct-play sample through Jellyfin Media Player's native
MPV backend; qualify the remaining receiver and full-feature profiles.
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

The existing `controller/voice_seerr.py` and `controller/voice_pending.py`
provide a durable, viewer-scoped movie watch that resumes after restart and
keeps playback outcomes uncertain after an interrupted display command.
`controller/tests/test_voice_seerr.py` and
`controller/tests/test_voice_pending.py` cover approval, availability polling,
Radarr queue observations, restart recovery, concurrent delivery, and a lost
Seerr POST reply without retrying the request. After an ambiguous POST outcome,
the client reads the same movie's Seerr status once. If Seerr now reports that
the movie is requested or available, the workflow treats the intent as
fulfilled without resubmitting; if the readback still shows no request or is
unavailable, the outcome remains unresolved and is never retried automatically.
A test fixture verifies the accepted-lost-reply path sends exactly one POST.
Explicit Seerr 400/401/403/404/422 responses record a rejected terminal state
and stop the watch. The distinction is covered by HTTP and durable-watch tests.
A timed-out viewing watch expires independently
of Seerr's accepted acquisition; the recovery fixture confirms the request
remains outstanding and no provider cancellation is inferred or issued. This
workflow now writes a provider-neutral acquisition observation into `MediaIndex`
when `OZMA_MEDIA_INDEX_PATH` and the explicit
`OZMA_MOVIE_WATCH_PRINCIPAL_USER_ID` mapping are configured. The idempotency
key binds to the durable watch occurrence. `submitting`, `accepted`, `queued`,
`imported`, `playable`, `unknown`, and `rejected` acquisition states are
persisted independently from local watch and playback states. A scoped Radarr
queue observation advances an accepted request to `queued`; a complete queue
read that no longer contains it advances that current status to `unknown`,
while a failed or truncated page does not infer absence. A matching Jellyfin
library observation advances it to `imported`; the virtual receiver's
loaded-video and advancing-position readback advances it to `playable`.
Accepted acquisitions remain outstanding when a watch expires or is cancelled.
Explicit Seerr rejections and uncertain POST outcomes are projected separately,
and a successful Seerr response ID is retained when provided. A restart reuses
the watch occurrence and does not replay the provider POST. This is a local
state projection; Seerr still has no provider idempotency key, and uncertain
outcomes are reconciled by a read-only Seerr status request during watch
recovery. A positive read advances `unknown` to `accepted`; a negative or
unavailable read leaves it unknown and never resubmits the request. Rechecks
are limited to one per 60–300 seconds while the watcher stays up. The terminal
lists pending watches and cancels one
by its listed watch ID. The controller also exposes
`GET /api/v1/media/movie-watches` and
`POST /api/v1/media/movie-watches/{watch_id}/cancel` when
`OZMA_VOICE_CONFIG_PATH` points to the same private voice configuration used by
the watcher and `OZMA_MOVIE_WATCH_PRINCIPAL_USER_ID` binds it to one named Ozma
JWT user. Read and cancellation require that exact user and the corresponding
read or write scope. The watch listing includes its separate acquisition state
when the durable index is configured; `GET /api/v1/media/acquisitions` also
lists outstanding and completed acquisition records after a local watch is
removed. `Seerr.status` now validates the `mediaInfo` object, request list,
media status codes (1–5), and request status fields (1–4); malformed readback
raises a sanitized `SeerrError`.
When a POST reply is ambiguous, that readback error preserves the unknown
outcome and the original error without retrying the POST. Lost-reply fixtures
verify malformed request lists, out-of-range media status codes, and
out-of-range request status codes each send exactly one POST. A fresh
2026-12-13 run of
`python3 -m pytest -q controller/tests/test_voice_seerr.py controller/tests/test_voice_pending.py`
passed 32 tests. Local qualification also passed 29 MediaIndex tests,
18 Seerr/voice tests, three viewer-bound watch/discovery API tests, and 18 API
governance tests. These cover durable idempotent state transitions, provider
request ID retention, queued/imported/playable progression after delayed
availability, ambiguous-outcome status reconciliation without a duplicate
POST, stale and incomplete Radarr queue reads, explicit rejection, expiry and
cancellation without acquisition cancellation, same-work catalog joining,
stale and cross-scope filtering, and unauthenticated discovery side-effect
checks. Each returned watch now includes a stable
`movie:tmdb:<id>` work identity derived from Seerr's TMDB movie ID, so clients
can join an unavailable request to later catalog offers without title matching.
The watch and media-index records remain separate stores and join by the stable
occurrence ID. Series acquisition, provider consistency behavior under live
Seerr/Jellyfin conditions, and provider-backed fulfilment qualification remain
open.
Cancellation stops only the local availability watcher;
it does not claim to withdraw an already accepted Seerr request. A race with
delivery returns conflict, and completed/cancelled watches are omitted from
the active listing. API tests cover private configuration, user isolation,
scope enforcement, cancellation and the terminal result. Voice turns also
accept “cancel/stop watching for <exact title> [year]”. The command cancels
only one uniquely matched active watch; it refuses ambiguous editions and
reports that an accepted Seerr request remains outstanding. Voice-turn
cancellation is covered with exact-title, year-disambiguation and ambiguity
tests. A separate long-running `--resume-watches` worker now checks its shared
watch database every 250 ms during otherwise idle poll waits, so a spoken
cancellation from another voice-terminal process stops the worker promptly
when its final local watch is cancelled. A cross-process runtime test uses a
30-second provider poll interval, cancels by title from a second `run_turn`,
and confirms the worker exits within one second without entering playback.
Cancellation remains local and does not withdraw a Seerr request already
accepted by the provider. On 2026-12-13 the voice Seerr/pending and
authenticated movie-watch API slices passed 26 tests, including a stable
`movie:tmdb:21` work identity in the watch listing. Series acquisition,
two-centre placement, deployed physical eviction, and activation recovery
remain open.
A fresh 2026-12-14 run of `controller/tests/test_voice_seerr.py` and
`controller/tests/test_voice_pending.py` passed 32 tests, including the
cross-process spoken-cancellation case. The later 2026-12-14 live Seerr request
and watch-recovery runs are recorded above. An intervening credential probe
reported HTTP 401 because it used the raw token header rather than Jellyfin's
MediaBrowser authorization scheme; that diagnosis was corrected in the
credential update near the start of this document. Subsequent authenticated
catalog and named-client playback checks passed as recorded below. The Seerr
request key remains valid.
Cancellation uses a compare-and-set transition before playback dispatch, and
the terminal and API paths are tested without provider credentials.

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

The Jellyfin catalog adapter now requests and retains the stable series ID,
season ID, and numeric season/episode coordinates for episode records. The
deterministic working-set selector uses exact provider series identity and
numeric season/episode ordering, selects at most the latest two episodes, and
matches only fresh catalog records and ready offers with the same source
revision and viewer scope. Pinned movie works use TMDB identity while retaining
each provider item as its own edition. Renditions above the configured height
or missing required audio/subtitle tracks are excluded. The index-backed entry
point requires a completed Jellyfin sync, traverses one revision-bound browse
snapshot, and rechecks the sync revision before selecting. An incomplete or
concurrently changing snapshot, missing selected series, or unorderable episode
fails closed; selection does not perform provider I/O or create placement
jobs. Unit qualification covers edition separation, freshness, viewer
isolation, height/track constraints, latest episode ordering, paginated
snapshot traversal, incomplete sync, and incomplete ordering. The catalog
runtime now resolves selected targets into edition-specific placement jobs,
requires configured destination capacity, reconciles existing destination
inventory, and reserves the complete batch atomically after rechecking current
source grants and readback evidence. Qualification verifies missing capacity
is rejected before source path resolution and that accepted batches reserve
their bytes. Desired working-set policy is now stored in the scoped media index with a monotonic revision
and compare-and-swap updates. The runtime can load that policy, select targets
from its complete fresh catalog snapshot, and plan a batch whose reservation
transaction rejects a policy revision changed during planning. Policy
configuration now has viewer-bound read/write API routes with revision checks;
operator storage roots are read only from explicit controller environment
settings and are omitted from responses. The placement worker can execute a
bounded batch of durable planned copies after the index rechecks source grants
and capacity. Scoped APIs expose placement job progress and cancellation of
unstarted or cleanly failed copies; paths and source hashes are not returned,
and only a verified readback state is labeled playable. Successful placement publication now also
adds the verified destination item to the scoped catalog in the same database
transaction as its offer, grant, and verified job state. Derived placement
offers recheck the original source grant during selection, authorization, and
streaming, so revoking or expiring that grant withdraws cache eligibility even
before physical eviction. Jellyfin readback searches a complete
bounded viewer listing for exactly one item at the copied canonical path. The
runtime checks stable edition identity, movie/episode metadata and episode
series identity, then verifies the destination rendition and an authorized
one-byte range against the copied bytes before atomically publishing its offer
and viewer grant. A local integration fixture copies real bytes, rejects a
wrong edition without publishing, then passes readback, verifies idempotent
publication, and confirms source-grant revocation removes the derived offer
from selection and authorization. Library scan triggering and lag, this flow
against deployed Jellyfin, scheduled wake orchestration, event-driven refresh,
and live two-centre qualification remain open. A polling worker path now
refreshes the configured viewer catalog and plans enabled policies with
`--plan-policies`, and can execute those jobs with `--execute-planned`. Policies
can opt into eviction with `evict_out_of_policy`; every enabled policy must
opt in. The worker evicts only after a revision-stable catalog selection,
protects pinned work, keeps selected items without an eligible replacement,
and waits for a verified current target before retiring its older revision.
A local qualification test confirms an open delivery descriptor and an
unexpired HLS session each prevent eviction, then confirms withdrawal, unlink,
capacity release, unmanaged-file accounting, and safe re-planning after
eviction. Policy qualification confirms opt-in is required, pins are protected,
and an incomplete catalog snapshot causes no deletion. A failed copy can
release its reservation after staging and destination checks prove no bytes
remain. On 2026-12-13, Python compilation passed and the focused placement,
delivery, index, catalog runtime, worker, Jellyfin catalog, API governance,
and HLS suites passed 150 tests. No
deployed service or timer currently runs it.
The upstream refresh on 2026-12-13
confirmed the root checkout still matches `origin/main` at `d6e7d6537`; no
upstream commits needed to be integrated for this change.

On 2026-12-13, `python3 -m compileall -q` passed for the placement worker and
catalog runtime, and the focused placement worker, catalog runtime, index,
Jellyfin catalog, API governance, placement, and HLS suites passed 131 tests.
After adding one-shot and watch-mode CLI coverage, the affected suites pass
132 tests total. The worker tests verify policy refresh precedes execution on
each poll and neither CLI report exposes viewer scope.
The virtual-output qualification was also repeated: a generated 640×360
H.264/AAC clip rendered the expected white region, the virtual audio monitor
captured 439.67 Hz at RMS 14,188.2, and mpv reported 59 A/V sync samples with
6.4 ms p95 and 10.8 ms maximum offset. Seek to 8.00 seconds, pause at 8.00,
and resume through 8.50 seconds passed. Artifacts are in
`/tmp/ozma-av-virtual.jnAH2x`. These are local fixture qualifications; they do
not close live-provider or deployed placement gates.

### Phase 5 — Receiver selection and streaming-provider launch

Use graph context to select a receiver and a provider playback method. Start
with Jellyfin/Kodi and local display paths. Add deep-link/app launch for a
streaming provider as a follow-on. Track launch confirmation separately from
playback state.

**Acceptance:** resolve a request across multiple sources; choose among
receivers using declared capabilities and user policy; handle unavailable app,
unsupported control, ambiguous item, and lost command reply; expose the exact
confidence/evidence level to clients.

The local Kodi router now strips an optional release-year qualifier before
provider search, filters on that year, preserves separate same-provider IDs
for same-title/same-year entries, and returns an explicit ambiguity result
before issuing playback when multiple editions or a movie/show pair match.
The resume fallback is retried only after an explicit JSON-RPC error; a lost
`Player.Open` transport failure, server error, or unreadable reply returns an
uncertain outcome and is never resubmitted.
Before reporting success, Kodi readback now also matches the active player's
library item ID and media type to the requested item. Mocked router tests cover
year selection, ambiguous matches, selected-item readback, explicit resume
rejection, and lost-reply non-retry. These checks do not qualify a live Kodi
receiver or actual command reconciliation; those remain in the receiver/provider
gate.
Media search and playback records now expose bounded evidence to their callers:
provider-reported item identity, normalized-title similarity with an explicit
non-probability score definition, the basis and runner-up score for fuzzy
selection, and the matching Kodi item ID/type readback after playback starts.
Ambiguity responses include candidate identities and their search evidence.
Next-episode playback records the selected series and episode basis. The
catalogue route now distinguishes a receiver's matched `launched` receipt
from verified `playing` state. A launch returns `Status.LAUNCHED` with an
explicit unverified-playback message and cannot advance an acquisition to
playable; a mismatched launch identity remains `unknown`. Focused tests cover
both responses. This establishes the local evidence contract; a deployed
receiver that reports launch without playback remains to be exercised.
focused router and Jellyfin voice tests pass 15 cases, including provider
identity, exact year selection, ambiguous candidates, and Kodi confirmation
evidence. A fresh focused run passed 17 cases, adding fuzzy-match runner-up and
next-episode selection evidence. A fresh 2026-12-14 read-only probe found no
Kodi process; the expected `127.0.0.1:8080/jsonrpc` path returned HTTP 404
while port 8080 was owned by a Java process. No Kodi credentials are
configured, so this remains API-shape and mocked receiver evidence; live
receiver selection and playback are unqualified. Search results now identify
unavailable providers and mark partial results explicitly;
the voice play path returns `search_incomplete` rather than a false no-match
when an outage leaves no candidate. A focused rerun covering the router,
viewer-bound media API, Jellyfin voice adapter, playback sequences, and voice
terminal passed 31 tests. Provider error details are not included in responses
or logs. This verifies local error reporting and compatibility with the
existing voice adapters, not live provider availability.

A subsequent read-only receiver probe reached the Pi 5 `kodilounge` over the
documented SFFPC SSH hop. Authenticated Kodi JSON-RPC reported Kodi 21.3 and
JSON-RPC 13.5. It also showed an internal video player advancing at normal
speed (12:54 of 58:51). No item identity was read, no playback or settings
were changed, and the active session was left alone. That probe established
receiver reachability and API health, not playback qualification. The private
qualification fixture still has no Kodi HTTP credentials or durable provider
mapping. Private read-only report:
`/home/matt/.config/ozma/media-qualification/evidence/kodi-receiver-2026-12-14/live-readonly-probe.json`.

The next live run confirmed zero active Kodi players before opening a temporary
viewer-token Jellyfin stream. `Player.Open` received a reply, Kodi reported
video playback advancing to 4.35 seconds, and `Player.Stop` returned it to
idle. The provider's viewer-scoped `PlaybackInfo` returned a source before the
launch. Cleanup removed the exact indexed item and downloaded file and revoked
the viewer token. This is direct Jellyfin-to-Kodi receiver evidence; the
controller's Kodi adapter has no configured HTTP credentials or durable
viewer-to-receiver mapping, and this run made no TV HDR-mode or decoded-frame
observation. Private report:
`/home/matt/.config/ozma/media-qualification/evidence/kodi-live-playback-2026-12-14/report.json`.

The later protected qualification config now contains Kodi HTTP Basic
credentials, and the configured `MediaRouter.play` path has been exercised on
this same receiver. Its live playback and idle-cleanup evidence is recorded
near the end of this document; it supersedes the earlier statements above
that the adapter had no credentials and that live adapter playback was
unqualified. That run did not capture Kodi output or TV HDR signaling; the later
grant-bound playback qualification is recorded below, while receiver output
readback remains open.

A fresh read-only preflight on 2026-12-15 authenticated to the configured Pi 5
Kodi receiver and read JSON-RPC 13.5; the receiver was idle with zero active
players. No controller API was listening on ports 7380, 18765, or 18766 (the
last port belongs to Jellyfin Media Player), and the receiver-reachable
`OZMA_MEDIA_RECEIVER_CONTENT_ORIGIN` is not configured. The protected report is
`/home/matt/.config/ozma/media-qualification/evidence/kodi-live-playback-2026-12-14/grant-route-preflight.json`.
That preflight was followed by the isolated grant-bound receiver run described
below. There is still no persistent controller API listener or configured
deployment origin; only the temporary qualification listener was receiver
reachable.

Phase 5 now exposes the write-scoped `POST /api/v1/media/control` operation
for idempotent pause/resume, absolute seek, and stop on one active Kodi video
player. It refuses absent or ambiguous active-video state, validates the
target and position, and confirms each mutation through Kodi readback; a lost
command reply or failed post-command readback returns an unknown outcome that
must be reconciled before retry. The focused router and API suites pass 30
tests. A live write-scoped API run against `kodilounge` started a short
library item from an idle receiver, confirmed the selected item ID, paused
and repeated pause without toggling, resumed, sought to 20 seconds using the
introspected absolute-time schema, and stopped to zero active players. An
initial attempt used Kodi's relative-seconds seek form and did not confirm the
requested absolute position; the final run used `Player.Position.Time` and
passed. The protected report is
`/home/matt/.config/ozma/media-qualification/evidence/kodi-live-playback-2026-12-14/media-control-api.json`.
This qualifies the local API handler and live Kodi control path, not a
deployed controller service, grant-bound playback, decoded-frame or audio
capture, or TV HDR readback.

On 2026-12-15 the controller gained a separate write-scoped
`POST /api/v1/media/offers/{offer_id}/play` handoff. It revalidates a ready
offer against the authenticated viewer's active delivery grant, creates a
five-minute read-scoped content ticket, and asks Kodi to open the controller's
explicitly configured `OZMA_MEDIA_RECEIVER_CONTENT_ORIGIN` URL with that ticket
as a cookie. Kodi must read back the exact content endpoint before the route
reports `playing`; ambiguous or lost command outcomes remain unknown. The
router and API tests exercise ticket delivery, origin validation, exact path
readback, viewer binding, configured origin loading, grant-bound control, and
unavailable offers. The focused router/API suites passed 39 tests; the combined
content delivery and router/API command passed 40.

On 2026-12-15 the repeatable
[`qualify_kodi_granted_offer.py`](../scripts/qualify_kodi_granted_offer.py)
qualification ran an ephemeral production-handler API on a receiver-reachable
LAN address, with an isolated SQLite index, one temporary local-library offer,
and one viewer grant. Kodi 21.3 / JSON-RPC 13.5 opened the exact grant URL and
read it back through `Player.GetItem`. With the cookie ticket present, Kodi's
`HEAD` probes returned 200 and its initial and nonzero byte-range `GET`s
returned 206; playback advanced to 1 second. The write-scoped control API
confirmed pause at 1 second, resume at 2 seconds, and stop. Grant revocation
then made further Kodi `HEAD` probes return 404. Cleanup verified zero active
Kodi players, the exact grant revoked, and the temporary media and index
removed. The protected report is
`/home/matt/.config/ozma/media-qualification/evidence/kodi-granted-offer-2026-12-15/report.json`.
This closes live grant-bound Kodi delivery, playback readback, basic controls,
and withdrawal for one real sample. The temporary API is not a persistent
deployment; production origin configuration, decoded-frame/audio capture,
receiver display/HDR readback, and broader device coverage remain open. Kodi's
unauthenticated probes previously returned 401 because the content endpoint
did not support `HEAD`; viewer-bound `HEAD` now returns metadata without a body
and the repeat passed without those denials. Operator setup is documented in
the media-router README.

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

### Phase 6 — User-authored capture and media workflows (follow-on)

Introduce a typed workflow definition and execution boundary for operator-
defined capture through explicitly bound providers or devices. Add processing,
indexing, access policy and serving as separate steps. Keep credentials and
device bindings scoped to individual steps. This is a follow-on capability and
is not required for the current streamed-live-TV release.

**Acceptance:** workflow validation, least-authority execution, resumable job,
resource exhaustion, cancellation, unavailable input, partial processing,
output indexing, authorization denial, and explicit provenance from source to
derived asset. Verify that an output's sharing policy is independently
evaluated.

**Deferred broadcast profile:** Only if local capture is later required,
qualify a tuner and guide source, channel mapping, a scheduled one-off
recording, and overlapping requests with a single tuner. Make conflict
handling, recording visibility and retention observable. Test an EPG update,
missed recording, and expiration. Use the SDK's live clock model for tune-in;
series rules and live timeshift are later profiles. Streamed live TV remains
delegated and does not depend on this profile.

Typed definitions in [`media_workflow.py`](../controller/media_workflow.py)
distinguish tuner, provider, and device capture profiles; require explicitly
bound resources and per-step scopes; reject inline credentials; bound capture
and processing inputs/outputs and runtimes; validate ordered inputs; and require
indexing, independent sharing-policy evaluation, and serving steps. A tuner
recording is one-off and requires a mapped channel ID, absolute UTC start, and
bounded duration; recurrence is rejected for this profile. The
`media_workflow_runtime.py` engine stores idempotent jobs and revision-checked
step checkpoints in `MediaIndex`, resumes partial jobs explicitly, checks
current binding identity and scopes before effects, calls the authorization
boundary for every step, evaluates sharing policy independently, and records
content hashes and parent hashes as artifact provenance. Cancellation is
persisted in the index and observed between steps and through the adapter's
cancellation callback. The adapter must enforce the passed deadline and
terminate its work; the engine detects output-size and elapsed-time overruns
after the call. Artifact URIs reject userinfo, query tokens, and fragments so
provider credentials cannot leak into durable job state. A real adapter still
needs qualification for hard resource
containment. Twenty-one workflow tests cover schema checks, backup/reopen persistence,
idempotency, compare-and-swap, owner-scoped cancellation, unavailable-tuner
resume, partial output resume, resource admission denial, authorization denial,
policy separation, and provenance. The controller now exposes owner-scoped
workflow job creation, owner-filtered listing, status, cancellation, explicit
resume, dispatch, and tuner-conflict reconsideration under
`/api/v1/media/workflows/jobs`. Listing can filter the durable job state and
includes each visible tuner reservation for lost-response reconciliation. Job
ownership is derived from the named JWT user; missing identity is rejected,
and cross-user reads appear as not found. Conflict reservations are returned
on creation and status responses. Execution is queued onto tracked detached
worker tasks so capture duration does not hold the HTTP response open; durable
checkpoints remain the recovery source. Dispatch returns 503 while no runtime
adapter is configured. Tuner dispatch returns conflict for a conflicted or
non-scheduled reservation and cannot begin before the reserved UTC start; an
elapsed window is marked missed. The startup scheduler polls for due tuner
jobs, marks elapsed scheduled reservations missed, and requeues checkpointed
running jobs after restart. A durable SQLite worker lease is renewed while a
worker runs and expires for recovery; step adapters must still honor their
stable idempotency key and hard deadline. The end-to-end fake-adapter API test
observes a due tuner job progress to a completed workflow and reservation.
The runtime has no
registered tuner, provider, indexing, policy, or serving adapters. The index
now reserves a validated one-off tuner
workflow atomically against all scopes on that tuner. Overlapping requests are
durably marked `conflict` with an observable count; an accepted request is
never preempted, and a conflict can be reconsidered after the blocking
reservation is cancelled. Reservation state records scheduled, recording,
completed, missed, and cancelled outcomes. Cancelling a planned/idle workflow
and releasing its scheduled reservation is atomic; a successful capture closes
an active reservation. An updated guide revision can
explicitly remap a channel before recording starts, and completed reservations
surface when their declared retention deadline is due. The new tests exercise
  two simultaneous overlapping submissions, the conflict and reconsideration
flow, EPG remapping, missed state, retention visibility, scope filtering, and
backup/restore. This is schedule-ledger behavior with synthetic guide data; it
does not tune or record a broadcast, enforce retention deletion, or establish
real EPG mappings. Physical device execution, hard runtime/memory/storage
limits, live authorization, and output playback remain open acceptance work.
On 2026-12-13, the media-focused regression suite covering routing, provider
catalog, media-index, workflow, and API governance passed 823 tests. This is
software and fixture evidence; it does not change the physical capture or
deployed provider gates.
On a fresh run, the broader current slice passed 859 tests across routing,
controller media modules, API governance, media-router API/plugin tests, and
voice Seerr/pending-watch workflows. The command was
`python3 -m pytest -q tests/unit/test_routing tests/unit/controller/test_api_governance.py tests/unit/controller/test_*media*.py controller/tests/test_voice_pending.py controller/tests/test_voice_seerr.py controller/tests/test_media_router.py`.
This regression run checks local software behavior only and does not close the
live provider, receiver, or deployment gates; tuner execution belongs to the
deferred broadcast profile.
After adding compatibility for the installed FFmpeg `trace_headers` AV1
sequence-header layout, the same media/routing/API-governance regression
command passed 892 tests on 2026-12-13. This includes both supported AV1 trace
layouts and the low-level profile where the bitstream omits tier and twelve-bit
fields. The controller/browser qualification separately confirmed the parsed
codec string selects authenticated AV1 direct play and records offset-range
seek progress. Physical tuner execution is deferred; live receiver/provider
gates remain open.
A fresh rerun on 2026-12-14 of the same media-focused command passed 915 tests
in 106.75 seconds, after the multichannel downmix A/V qualifier was added and
hardened. This confirms the current root software slice; live provider,
receiver, separate-host recovery, and deployment gates are still open.
The same command was rerun on 2026-12-14 against the current worktree and
passed 921 tests in 131.07 seconds after adding the explicit NVENC command
profile. This refreshes local routing, controller media, API governance, and
Seerr/pending-watch regression evidence only; it does not qualify an actual
NVENC encode or close the deployed provider, receiver, separate-host recovery,
or deployment gates.
After adding the opt-in NVENC HLS packager, the same command passed 923 tests
in 109.15 seconds on 2026-12-14. This includes environment validation and
command selection for GPU 0; hardware execution remains unqualified.
After tightening GPU-index validation against boolean and non-integer values,
the focused FFmpeg executor and HLS package suites passed 37 tests in 21.88
seconds on 2026-12-14.
Another focused rerun on 2026-12-14 passed 882 tests in 87.91 seconds across
`tests/unit/controller/test_*media*.py`, Jellyfin compatibility, Seerr and
pending-watch workflows, and `tests/unit/test_routing`. This command omits API
governance and browser integration tests, so it refreshes software regression
evidence without changing the live provider, receiver, or deployment gates.
The full media/routing/API-governance/Seerr regression command was rerun on
2026-12-14 against the current worktree and passed 930 tests in 108.86 seconds.
The subsequent integrated Chromium qualification also passed as recorded
above. These local results do not close live-provider, LAN, receiver, or
separate-host recovery gates.
On 2026-12-15, the same command was rerun against the current worktree and
passed 962 tests in 133.86 seconds. The first run exposed a stale API test
fixture whose tuner recording window was already in the past; the startup
scheduler correctly marked it missed before the test submitted its conflicting
reservation. The fixture now schedules one hour ahead, and the full rerun
passes. This is software regression evidence only and does not close live
provider, receiver, or deployment qualification.
Host inspection on 2026-12-13 found no `/dev/dvb` devices and no local TVHeadend,
MythTV, or HDHomeRun service. Local capture remains deferred and would require
an explicitly provisioned source if that separate broadcast profile is taken up.

### Phase 7 — Jellyfin client compatibility facade

Expose a bounded Jellyfin-compatible API profile over the unified model and
fulfilment engine. The first qualification target is
[Jellyfin Media Player 1.12.0](https://github.com/jellyfin/jellyfin-media-player/releases/tag/v1.12.0)
on Linux (Ubuntu 24.04), configured by entering the Ozma server URL on the LAN.
Automatic discovery is outside this profile. Pin the exact client build and OS
in the qualification report, and qualify newer clients separately.
Add Plex-compatible profiles only after equivalent client and operation
matrices are agreed. Maintain native Ozma APIs as the richer interface.

The compatibility facade advertises Jellyfin API baseline 10.10.7 in
`/System/Info/Public`; the first pinned desktop client's web shell rejected the
former `0.1.0` value as an unsupported server before login. The version field
allows the client to start its compatibility flow and does not claim full
10.10.7 endpoint parity. Unsupported operations remain explicit release gaps.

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

On 2026-12-13, Jellyfin Media Player 1.12.0 on Linux (the client reports
Linux x86_64, Ubuntu 24.04) connected to the local compatibility fixture,
authenticated, and displayed the Movies library and Arrival item. The initial
empty intros shape was corrected to `{"Items":[]}`. Inspecting the pinned
client's profile found an unbounded `Type: Video` direct-play selector and a
`VideoRangeType != DOVI` codec condition. The previous implementation rejected
these shapes; it now accepts the unbounded selectors, applies the supported
condition to probed format facts, and rejects the same offer when it is marked
Dolby Vision. The focused compatibility suite covers both profile outcomes.

After refreshing the fixture's time-limited offer and configuring its source
root, the actual Jellyfin Web `ApiClient` used the pinned client's
`NativeShell.AppHost.getDeviceProfile` result to obtain one direct-play source
through `getPlaybackInfo`; its ranged request returned HTTP 206 with 1,024 MP4
bytes (`Content-Range: bytes 0-1023/298782`). This verifies profile negotiation
and stream delivery through the client's own API object against the fixture.
The reproducible
[`qualify_jellyfin_compat_api_client.py`](../scripts/qualify_jellyfin_compat_api_client.py)
qualification now performs those three calls through the running pinned
client's remote-debugging session and checks the range response without
printing its stream ticket. The packaged MPV extension loader initially
requested a `file://` script from the proxied HTTP page and Chromium reported
`net::ERR_UNKNOWN_URL_SCHEME`. Serving the installed extension scripts over
local HTTP loads the MPV plugin global in the client. The first visible Play
attempts then exposed three client-contract gaps before decoding: the user
document omitted audio/subtitle selection preferences, Jellyfin Web selected
`MediaSource.Path` for native direct play while the projection intentionally
omitted provider paths, and its MPV plugin derived `PlaySessionId` from the
stream URL. The source also needed an explicit empty `RequiredHttpHeaders`
list for the `Http` protocol. The compatibility response now provides
conservative read-only preference defaults and uses the five-minute scoped
ticket URL as `Path`, with the created play-session ID in the URL; it still
reveals no provider filesystem path or long-lived MediaBrowser token.

After those fixes, the pinned client sent `POST /Items/{id}/PlaybackInfo`
(HTTP 200), `POST /Sessions/Playing` (HTTP 204), and progress updates (HTTP
204). Jellyfin Media Player 1.12.0 selected its MPV video player and advanced
from 23.25 to 25.25 seconds while unpaused. A captured Xvfb frame shows the
decoded 640×360 `testsrc2` color pattern at
`/tmp/ozma-jmp-screen-playing.png`. Audio captured from a temporary
PipeWire/PulseAudio null sink was 48 kHz stereo, 17.07 seconds long, and
contained a 440 Hz tone at RMS 2,047 over active samples; artifact:
`/tmp/ozma-jmp-virtual-testsrc2.wav`. Stopping the player cleared its local
player state, and the client `/Sessions` query returned an empty list. A repeat
run sought from 1.46 to 8.88 seconds, held at 8.88 seconds for two seconds
while paused, then resumed past 9.88 seconds; the post-seek decoded frame is
`/tmp/ozma-jmp-screen-seek-resume.png`. Stop again cleared the local player
and `/Sessions` returned an empty list. The fixture has no deployed provider
or receiver. A/V drift and cleanup during interruption remain unmeasured.
These results close the synthetic pinned-client direct-play decode, seek,
pause, resume, and stop checks; the full client matrix and deployed
provider/receiver gates remain open. Refresh the fixture before its offer
freshness window expires.

The same pinned client was qualified with an embedded English `mov_text`
track. PlaybackInfo projected the subtitle at stream index 2 as default and
not forced; selecting index 2 through the active Jellyfin playback manager
rendered “OZMA EMBEDDED SUBTITLE TEST” over the moving video frame at 4.46
seconds. The Xvfb capture is `/tmp/ozma-jmp-subtitle-playing.png`. A fresh
2026-12-13 run selected the same English `mov_text` stream through the visible
subtitle menu: its row displayed `eng - mov_text`, matched the projected
`DisplayTitle`, and set playback state `SubtitleStreamIndex=2`. The repeatable
[`qualify_jellyfin_media_player_playback.py`](../scripts/qualify_jellyfin_media_player_playback.py)
now drives visible Play through CDP, checks native-player time advancement,
selects an optional subtitle index through the visible menu, exercises
seek/pause/resume, then verifies player and session cleanup. Its 2026-12-13
run selected index 2, sought to 8.62 seconds, held at 8.62 seconds while
paused, resumed to 9.62 seconds, and found no active sessions after stop.
Playback was routed through a temporary virtual audio sink; a 48 kHz stereo
capture contained a 440 Hz FFT peak, with 1,209–2,046 RMS across active
one-second windows. Artifact: `/tmp/ozma-jmp-virtual.2GRqJC/audio.raw`.
The default sink was restored after playback.

A fresh replay on 2026-12-13 used the isolated compatibility fixture at
`127.0.0.1:18765` and routed MPV audio to a temporary PulseAudio null sink.
Jellyfin Media Player 1.12.0 again selected its native MPV player and visible
English `mov_text` row (`eng - mov_text`, stream index 2), advanced, sought to
8.62 seconds, remained paused there, resumed to 9.58 seconds, and stopped with
zero active sessions. The 48 kHz stereo virtual-sink capture had 15 active
250 ms windows at a median 440.0 Hz and RMS 2,046.2; the default audio sink was
restored after the run. The follow-up incompatible-profile check showed the
explicit no-compatible-stream error, created no player or session, and still
showed the client's duplicate generic error dialog. The temporary local
fixture server was stopped after qualification. These are pinned-client local
results; provider-backed playback and physical receiver acceptance remain
open.

The compatibility PlaybackInfo projection now gives each audio and subtitle
stream a `DisplayTitle`, composed from its available language, role, and codec
metadata, with a codec/type fallback. It now also projects `IsHearingImpaired`
from subtitle format evidence, preserving explicit false values and omitting
unknown default/forced/SDH fields. The compatibility fixture asserts a second
English SDH `subrip` track has the `English - SDH - subrip` label, is marked
hearing-impaired, and is not forced, while the first embedded text track keeps
its unknown forced and SDH state unknown. The focused compatibility suite
passes 4 tests. The pinned client's visible menu and track selection still
pass only for one embedded text subtitle. External tracks, image subtitles,
client-side language/role/forced/SDH behavior, and perceived timing remain
open.

The same pinned client now has a reproducible no-compatible-stream check in
`qualify_jellyfin_media_player_playback.py --expect-incompatible-profile`.
Against the synthetic offer, it supplies a deliberately mismatched container
profile, receives no source, displays the explicit “This client isn't
compatible with the media” error, starts no native player, and leaves no
playback session. The Web client also displays a second generic request error
dialog for this response. This proves fail-closed server behavior and visible
error reporting, while leaving duplicate-error presentation as a client
limitation and the remaining Phase 7 error matrix open. The compatibility
facade now prefers direct play when the profile matches and can negotiate a
bounded HLS path when the client explicitly advertises H.264/AAC. Its
compatibility integration test covers private package publication, scoped
ticket propagation through master and variant playlists, segment reads,
GPU-index routing, and package cleanup on Stop. The encoder is mocked in that
test; actual NVENC encoding and playback through the pinned client remain
unqualified. The remaining Phase 7 error matrix and provider-backed profile
are still acceptance gaps. A separate live client run now verifies one forced
HLS transcode-selection path, described below; that single profile does not
close the broader transcode matrix. The expanded
`pytest -q tests/unit/controller/test_*media*.py
tests/unit/controller/test_jellyfin_compat.py
tests/unit/controller/test_jellyfin_catalog.py tests/unit/test_routing` run
passed 885 tests on 2026-12-14 after the startup wiring and NVENC failure-
surface fixes. This confirms local regression coverage only; it does not close
provider-backed or hardware qualification.

The HLS packager now classifies known NVENC/CUDA initialization signatures
without returning raw FFmpeg diagnostics. Both native and compatibility
playback surfaces report GPU unavailability and clean the failed package
reservation; focused tests assert the message and cleanup behavior.

A production startup audit found two consecutive FastAPI constructions in
`controller/main.py`: the first included the Jellyfin compatibility runtime,
then was overwritten by a second app that omitted it. Startup now constructs
one serving app with both media-router and Jellyfin-compatibility runtimes.
`tests/unit/controller/test_media_runtime_wiring.py` guards this production
wiring invariant, and the compatibility suite passes with the fix.

Compatibility streaming now revalidates the stream ticket and its login token
at every 64 KiB read boundary, together with the offer grant and file identity.
Logout revokes the token, deletes its stream tickets, and marks its playback
sessions stopped in one SQLite transaction. The focused
`tests/unit/controller/test_jellyfin_compat.py` suite passed 4 tests. Its HTTP
fixture revokes the login during the first read of a 200 KB response and
confirms no second file chunk is read; it also verifies the existing ticket
can no longer authorize a stream, no active sessions or tickets remain, and
the revoked token fails `/Users/Me`. This qualifies server-side cessation of
further reads; the pinned client's visible logout and interrupted-playback
behavior still need direct client qualification.
The combined media, compatibility, and routing regression command
`python3 -m pytest -q tests/unit/controller/test_*media*.py tests/unit/controller/test_jellyfin_compat.py tests/unit/test_routing`
passed 831 tests after this change. This verifies local cross-module behavior;
it does not replace live provider or receiver qualification.
A current-worktree media/routing regression rerun on 2026-12-15 used
`python3 -m pytest -q tests/unit/controller/test_*media*.py
tests/unit/test_routing/test_*media*.py controller/tests/test_media_router.py`
and passed 269 tests in 87.78 seconds. This refreshes local media API, index,
delivery, workflow, migration, placement, optimization, and routing coverage;
it does not substitute for the open provider, network, deployment, or receiver
release gates.

A repeat of the real-client qualifier on 2026-12-13 could not start native
playback because the local Ozma compatibility API was unavailable: the active
Jellyfin Media Player proxy at `127.0.0.1:18767` returned HTTP 502 when its
configured Ozma backend at `127.0.0.1:18765` refused the connection. No MPV
player started, and the `/Sessions` cleanup readback also failed through that
unavailable API. The qualifier now preserves the primary launch failure and
reports cleanup verification failure separately. This run establishes a
local runtime availability gap only; the earlier successful synthetic client
run remains evidence for its original fixture and runtime state.
On a fresh 2026-12-13 run, the real Jellyfin Media Player 1.12.0 client on
Linux/Ubuntu 24.04 qualified the optimized AV1/AAC/`mov_text` profile against
the active local controller fixture. The test used a 30-second stream-copy
playback fixture made from durable optimization job
`b62d10fd98b7cf659a528ecf7d048cc4`, preserving its AV1, AAC, and subtitle
streams while providing enough duration for seek/resume. PlaybackInfo for the
client's own device profile returned one direct-play MP4 source with AV1, AAC,
and `mov_text`; a ranged stream request returned HTTP 206. Visible Play started
the native MPV player, stream index 2 was selected through the visible subtitle
menu, playback advanced, seek reached 8.67 seconds, pause held at 8.67, resume
advanced to 9.67, and Stop left zero active sessions. The incompatible-profile
follow-up displayed the explicit rejection, created no player or session, and
retained the known duplicate generic error dialog. A single 750 ms advancement
sample had been too short for this player's position updates, so the qualifier
now polls for advancement for up to five seconds. The temporary controller
fixture was stopped after the run. This qualifies the pinned software client
against the AV1 optimization profile; it does not qualify hardware decoding,
other client builds, a live provider, or a physical receiver.

The relevant local media implementation and routing regression suites were
also run together on 2026-12-13: `pytest -q tests/unit/controller/test_media_*.py
tests/unit/controller/test_jellyfin_compat.py
tests/unit/controller/test_jellyfin_catalog.py tests/unit/test_routing` passed
856 tests. A fresh rerun of the same command on 2026-12-13 passed 857 tests
against the current worktree. This is unit and local integration evidence,
not provider or receiver acceptance.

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

An initial local direct-file delivery path now serves
`GET /api/v1/media/offers/{offer_id}/content` when the configured media catalog
runtime is bound to the caller's named JWT and
`OZMA_MEDIA_SOURCE_ROOTS` contains a JSON array of operator-owned absolute
roots. The viewer-scoped
`GET /api/v1/media/offers/select?work_id=...` endpoint applies the existing
grant-aware selector to resolution and required-track constraints, returns
only a ready offer, and supplies its content URL; it never activates storage.
Before opening a file the content endpoint rechecks the offer's fresh catalog
revision, readback evidence, and active viewer grant. External provider offers
require evidence no older than five minutes. Native `ozma-local` offers may
use their registration readback for the lifetime of their scoped grant because
the track, direct-content, and HLS paths rehash the file and confirm its
canonical path before use. Native records resolve from their stored root index
and relative path under the configured root allowlist. External Jellyfin files
resolve through a shared migration adoption or the viewer-bound provider
adapter. Both paths verify file bytes and canonical path against the offer
readback while retaining the verified descriptor. The adoption path rejects
symbolic links and paths outside the root.
It supports full responses, one byte range, suffix ranges, ETag/If-Range, and
416 for malformed, multiple, or unsatisfiable ranges. It rechecks grant expiry
or revocation between 64 KiB response chunks, so interruption is bounded at
the application chunk boundary. The API fixture now revokes the actual
persisted offer grant after the first chunk check; the response stops at
64 KiB, and the remaining flow continues only after a new immutable grant ID
is issued. Automated API qualification covers wrong-user denial, range reads,
stale If-Range fallback, invalid ranges, withdrawn grants, and this mid-stream
revocation. A provider-free fixture also registers a synthetic MP4 as an
`ozma-local` item and serves a 206 byte range with no provider adapter; another
viewer is denied. A source observation ten minutes old remains selectable
inside its one-year grant, with bytes reverified on playback. Track probing
resolves the same registered path, and the native HLS route packages it, serves
its authenticated master and variant playlists, and returns an MPEG-TS segment.
A repeat scan after a source revision change publishes a replacement grant
and invalidates the old one.
The adopted-file fallback
has an API fixture that imports a shared path, prevents the provider adapter
from resolving it, and successfully exercises range, track, and HLS delivery
through the stored root-relative record. Browser startup and seek for one
registered native sample are qualified below; diverse media coverage,
large-file LAN load, conversion, and deployed client/server restart behavior
remain open.

Ready-offer publication and authorization in `MediaIndex` validate the offer
against the provider and revision of its scoped catalog row. The operator
command [`register_local_media_library.py`](../scripts/register_local_media_library.py)
scans at most 10,000 video files under `OZMA_MEDIA_SOURCE_ROOTS`, probes video
dimensions and codec, hashes each source, and registers a root-index/relative-
path reference. It derives item and asset work IDs from configured root
position and relative path; titles do not merge works, so metadata matching
must explicitly add reviewed external IDs before different editions join one
work. Each file receives a ready offer only after content and path readback,
with a one-year viewer grant. The operator scan stages its full catalog
generation and commits catalog rows, verified offers, and grants in one
SQLite transaction; an offer-publication failure rolls back the whole new
snapshot. A failure-injection case raises after the first offer write and
confirms the prior catalog and grant remain intact while the new item stays
unpublished. The scan is operator-invoked and not incremental. A fresh
2026-12-14 focused media-index and local-library suites passed 45 tests, and
the broader `python3 -m pytest -q tests/unit/controller/test_*media*.py` run
passed 217 tests. Coverage verifies registration, viewer isolation,
provider-free HTTP range delivery, revision/grant invalidation, failed-scan
recovery, and transactional rollback on offer-publication failure.
Native registration and direct delivery now have a local qualification path.
Reviewed external identity linking
for native items is now available in the Media UI. It binds the review to the
file's exact source revision, records the reviewer separately from provider
facts, preserves the root-scoped edition ID, and rekeys its ready offers,
durable HLS session offer snapshots, and playback progress to the reviewed
work ID. It rejects identity changes while placement or optimization jobs
reference the offers. A rescan with the same bytes preserves the review; a
changed source revision clears it so a replacement asset is not silently
matched. A combined index, API governance, catalog runtime, and media-router
API run passed 91 tests. The production UI build passed, and the integrated
Chromium qualifier completed the review in the UI before playing the linked
offer without a provider adapter. This qualifies explicit native item review
and playback; multi-item matching review, collision resolution, large-library
performance, conversion, multi-format client coverage, and deployed restart
behavior remain open. The shipped Chromium catalog UI now also passes a
synthetic 100,000-item first-page browse, next-page cursor, and final-item
prefix search; one tail search took 44.0 ms at the API and 48.8 ms until visible.
This does not qualify identity review at that scale, a repeated latency
distribution, realistic provider payloads, or production database load.

On 2026-12-14, controller startup was qualified in native-only mode with an
index path, configured roots, and explicit principal scope/user mapping but no
Jellyfin credentials. Startup exposed the catalog routes and did not start a
Jellyfin poller. The operator scan then registered a synthetic H.264/AAC MP4;
authenticated catalog search returned its root-scoped asset work identity,
track probing reported H.264, the same viewer received a full response and a
206 byte range, and another user received 403. The HLS API produced an
authenticated manifest and media segment without a provider adapter. After
appending bytes and rescanning, the prior grant was rejected and a fresh offer
was authorized. The focused media library, identity, index, and catalog runtime
suites passed 66 tests, and the documented CLI invocation scanned a temporary
one-file library and published one offer. This qualifies local native
registration, catalog read, direct delivery, tracks, and HLS paths. It is
synthetic host-local evidence and does not qualify real media coverage, large
libraries, LAN performance, or deployed recovery.

The track-discovery route now rechecks its exact offer grant after probing and
validating the media descriptor. A regression revokes the grant from inside
the probe callback and verifies the in-flight request returns 404 instead of
publishing track metadata after revocation. The focused local-library route
qualification passed with this check; this is local authorization-race
coverage, not provider revocation timing or receiver qualification.

The same day, `qualify_native_media_controller_browser.py` completed in
Chromium 159.0.8154.6 after the provider-backed HLS workflow and a controller
restart. It searched and played registered `ozma-local` AV1/AAC and H.264/AAC
items with the provider adapter removed from the runtime, decoded 640×360
video, sought to 20 seconds through nonzero authenticated HTTP 206 ranges, and
persisted 20,000 ms of viewer progress. The direct branch did not load the HLS
engine. For each profile, the qualifier reopened the same SQLite index behind
a new controller, reauthenticated, displayed “Resume from 20 seconds,” and
resumed at 20.00 seconds without a provider adapter. These are two synthetic
native browser profiles, not diverse real media; household network performance,
physical receivers, and deployed restart and recovery remain unqualified. The
native API fixture also embeds English `mov_text` in an explicitly tagged
BT.709 H.264/AAC file, probes the track without a provider adapter, selects it
for HLS burn-in, and serves the resulting MPEG-TS segment. FFmpeg decoding of
selected-subtitle and subtitle-free HLS variants found at least 500 differing
pixels in the lower caption region at 1.0 s. At the time of this qualification,
Chromium verification of subtitle rendering from a native offer remained
open; that gate was closed by the follow-up run below.

On 2026-12-14, the integrated
[`qualify_native_media_controller_browser.py`](../scripts/qualify_native_media_controller_browser.py)
run registered a separate H.264/AAC fixture with embedded English `mov_text`
under `ozma-local`, restored it into an isolated media root, and then removed
the provider adapter from controller runtime. Chromium selected subtitle
stream 2 in the shipped Media UI, created the authorized native HLS session,
and rendered the cue. At the same 3-second cue position, the lower caption
region differed by 3,441 pixels between subtitle-enabled and subtitle-free
HLS output from that same native offer; the saved native viewer checkpoint was
3,020 ms. Chromium was `159.0.8154.6`. The run then fetched an authorized
segment, revoked the offer grant, and confirmed a repeat authenticated
segment read returned HTTP 404. The full qualifier also
passed its direct native seek/progress/restart/resume, controller recovery,
provider-fixture revocation, and virtual A/V playback checks. This closes the
local synthetic Chromium subtitle-rendering gate for one embedded text track
and confirms grant revalidation on a native HLS segment. Image subtitles,
other text codecs, other browser failure cases, real-media timing/appearance,
provider delivery, and physical receivers remain separate open gates.

The Chromium HLS client starts loading at the saved position and configures a
2-second target forward buffer, 3-second maximum, 256 KiB byte cap, and zero
back-buffer retention. Earlier 2026-12-13 measurements used the furthest
buffered range, even when it was disjoint from the playhead; their 9.49–9.50
second values and a later 13.51-second value are not contiguous forward-buffer
measurements. The qualifier now measures the range that contains the playhead.
In a corrected 2026-12-14 integrated run, Chromium adapted a controller-backed
HLS stream from 360p to 240p under an emulated 32 KiB/s link. After grant
revocation, the contiguous range was 5.51 seconds ahead and playback continued
for 3.33 seconds before stopping; the next segment returned HTTP 404, and the
durable session was removed. The run also passed HLS retry/recovery, track
switching, restart/resume, subtitle rendering, and direct MP4 seek/resume, and
reported 101 successful media API responses out of 114. The fixture bounds the
contiguous forward buffer or continuation at 10.5 seconds. This is a local
bound for Chromium 159.0.8154.6, Hls.js 1.7.5, and this two-second VOD profile;
it is not a guarantee for other clients, segment lengths, or a physical
receiver. Bytes already in browser memory remain playable until that buffer
drains.

The local [`media_hls.py`](../controller/media_hls.py) packager now creates
private HLS VOD packages from a source whose SHA-256 is supplied by the
authorized caller. It caps the ladder at three non-upscaled H.264 renditions,
encodes the selected source audio track to AAC (defaulting to the first track),
forces common segment
keyframes, bounds FFmpeg time, diagnostics, output bytes and file count,
checks free-space reserve, verifies the HLS VOD manifests and segment files,
checks aligned segment durations and probes each rendition before atomically
publishing a mode-0700 package. With FFmpeg 6.1.1-3ubuntu5, executable tests
packaged a synthetic 640x360/four-second source both with and without audio:
each produced aligned 360p and 240p playlists with two two-second segments.
The authenticated HTTP HLS path now creates durable, viewer-bound sessions
from fresh authorized offers, stores packages privately, and serves only
allowlisted manifests and segments after rechecking the viewer grant. The
route test creates a session from a generated 1280×720 H.264/AAC source,
retrieves its real master and variant playlists and MPEG-TS segment, denies a
different viewer, reopens the durable media index to confirm session survival
across a fresh index instance, and denies delivery after grant revocation. It
also revokes the persisted grant after request authorization and before the
first segment chunk; the route sends no segment bytes after the grant check
fails. This joins real FFmpeg
packaging to authenticated HTTP delivery. A native controller UI route at
`/ui/media` now browses and searches the scoped catalog through bounded,
snapshot-cursor pages, selects a ready offer, creates an HLS session, and plays
through HLS.js. The player sends the in-memory JWT on manifest and segment XHRs and
uses the browser's controls; grant enforcement remains server-side. The
offer selector also accepts an edition identity and excludes other cuts or
provider editions that share the same work. The native UI submits the
selected catalog item's work and edition IDs together. Unit qualification
covers two authorized editions; the integrated controller/browser run passes
with provider-derived edition IDs bound to their offers.
2026-12-13 integrated qualification also seeded 53 scoped catalog entries,
loaded the first browse page in the shipped Chromium UI, then used **Load
more** to find entries beyond page 50 through the snapshot cursor. It confirms
the visible browse flow is wired to bounded pagination; the catalog and API
remain synthetic local fixtures and do not qualify LAN latency or live
provider paging. The controller now serves its built SPA shell for deep links
such as `/ui/media`,
while resolving existing UI assets beneath the UI bundle root. A controller
API test verifies the deep link and a referenced JavaScript asset load without
an API token; media APIs still enforce the viewer JWT. The reproducible
[`qualify_native_media_shell.py`](../scripts/qualify_native_media_shell.py)
starts the actual controller and loads `/ui/media` in Chromium `159.0.8154.6`;
the compiled media heading rendered with no browser errors. That UI-shell run
uses auth-disabled controller configuration and no media runtime, so it does
not qualify catalog access, authorization, or playback. Running
[`qualify_native_media_browser.py`](../scripts/qualify_native_media_browser.py)
with a local authenticated fixture server and real FFmpeg package decoded the
HLS stream in Chromium `159.0.8154.6` at 640×360, advanced through the first
segment, then sought across segments and reached 5.51 seconds. A deterministic
eight-second delay on the second 360p segment caused HLS.js to switch to the
240p variant for later segments; playback continued at 426×240. The browser
made seven authenticated HLS requests. The fixture server stands in for
catalog, offer, and session APIs, and the delay is not a measured network
profile. This proves client rendition switching and segmented seek against a
real HLS presentation, not the deployed API, Chromium compatibility across
builds, live offers, or LAN startup/seek targets. The qualifier now checks the
ordered transition within the initial playback: the delayed highest-level
segment must precede a lower-level segment request, and Chromium must report
the lower rendition's output height before the reauthentication/restart flow.
A fresh run on 2026-12-13 completed in Chromium `159.0.8154.6`: it decoded
640×360 video, reached 5.77 seconds after segmented seek, restored playback at
or beyond the saved 5.76-second checkpoint after reauthentication, and made
11 authenticated HLS requests. The eight-second delay on the 360p segment was
followed by a 240p segment, and Chromium observed rendered heights `[360, 240]`.
The fixture then dropped the 240p `segment_00003.ts` connection. HLS.js
requested that segment from 360p and playback continued; it did not retry the
same failed URL. Pause and pagehide each persisted progress, and two progress
requests canceled during teardown occurred after checkpoint persistence.
The PGS run also passed: it observed rendered heights `[720, 1080, 720, 1080,
720]`, showing a 1080p-to-720p downshift after the delayed 1080p segment and a
fallback to 1080p after the dropped 720p `segment_00003.ts` connection. HLS.js
requested the segment from the other rendition and playback continued. The
authorized PGS track rendered 119,068 changed caption-region pixels against
the subtitle-free reference in the earlier run. A fresh 2026-12-13 rerun with
Chromium 159.0.8154.6 rendered 119,272 changed caption-region pixels, reached
5.78 seconds after seek, resumed at or beyond the stored 5.77-second
checkpoint, and made 13 authenticated HLS requests. It again observed the
1080p-to-720p downshift and fetched a dropped 720p segment from 1080p to resume
playback. These synthetic authenticated fixtures prove the UI's bandwidth
adaptation, segmented seek, cross-rendition recovery after a socket drop,
image-subtitle rendering, resume, and progress flows for this browser build;
the fixed delay is not a household-network profile, and the fixture server is
not the deployed controller. The UI now reads probed,
viewer-authorized audio and subtitle track choices, lets the viewer select
them, and sends their global FFprobe stream indexes when creating the HLS
session. Subtitle selection supports text and image burn-in for verified SDR
video. The authorized track endpoint declares HLS burn-in support per subtitle
format and SDR evidence; the UI disables unavailable choices and retains the
reason. HLS session schema migrations persist the selected subtitle stream,
language, and kind. The packager
rejects an unknown/non-audio index or unsupported subtitle before writing
output. A two-language H.264/AAC API fixture selected the Japanese 880 Hz
track, verified the returned stream identity, persisted that selection across
a fresh media-index instance, then decoded the packaged HLS audio at 880 Hz.
The API fixture also selected an English text subtitle and verified its stream
identity and metadata persisted across reopening the index. Existing indexes
migrate the new HLS session track columns. The Chromium fixture selected that
second audio track through the UI and verified the selection reached the HLS
session request. This qualifies choosing an audio track when creating a
session. Mid-playback audio and subtitle switching is qualified separately
below. On 2026-12-13 the
Chromium qualification also selected an authorized text subtitle stream,
sent its stream index to session creation, played the resulting real FFmpeg
HLS package, sought across segments, and adapted from 360p to 240p under a
deterministic segment delay. A fresh run of
`python3 scripts/qualify_native_media_browser.py --pgs-image-subtitle` also
selected the SHA-pinned PGS track in Chromium 159.0.8154.6, played the real
FFmpeg HLS package at 1920×1080, sought across segments, and switched between
720p and 1080p renditions under the same deterministic segment delay. The PGS
browser fixture compared the lower-half Chromium canvas against a matched
subtitle-free rendition at the 1.35-second cue and found 118,775 grayscale
pixels differing by more than 10 levels. This joins the package-level pixel
check in `qualify_image_subtitle_burn_in.py` with browser-frame evidence for
this PGS sample. Both browser runs use simulated catalog/session APIs. Measured
LAN startup/seek performance, subtitle timing/perceptual quality,
interruption/resume, and deployed client restart remain open.

The integrated controller/Chromium qualification now changes audio and
subtitle selection during HLS playback. It prepares a distinct session for the
English audio stream with subtitles off, resumes at 2.03 seconds after
switching from 2.02 seconds, then closes the prior session once the replacement
fragment is buffered. Closing is write-scoped and bound to the configured
viewer; a different principal received 403, the close returned 204, and the
old master playlist returned 404. The replacement session and its track choice
survived controller restart and were reused by the reauthenticated client.
A focused MediaIndex regression also verifies that a scoped close cannot
discard another viewer's session; all 29 media-index tests pass.
Session admission permits at most two overlapping sessions per viewer and
four globally to bound the handoff. This is a synthetic local fixture, not a
measured receiver interruption or deployed server result. Starting a search,
browsing a new catalog snapshot, selecting another item, or switching from HLS
to direct MP4 now closes the viewer's previous HLS session after stopping its
player; the integrated qualification verifies this cleanup before starting a
different item.

A fresh `--pgs-image-subtitle` run on 2026-12-13 again selected the SHA-pinned
PGS track in Chromium 159.0.8154.6, decoded 1280×720 video, sought across
segments to 5.5 seconds, and adapted between 720p and 1080p. Chromium observed
26,591 changed pixels in the caption region against the subtitle-free
rendition. It made 12 authenticated HLS requests; resume after reload reached
at least 5.77 seconds and the authorized text/PGS playback state remained
viewer-scoped. This confirms the synthetic browser fixture, not subtitle
timing or perceptual acceptance on real media.

A fresh default-profile run on 2026-12-13 decoded 640×360 video in Chromium
`159.0.8154.6` at 5.79 seconds, sought across segments to 5.5 seconds, selected
the authorized text subtitle, and made 12 authenticated HLS requests. The UI
resumed from stored progress, persisted pause and `pagehide` checkpoints, and
after reload resumed at or beyond 5.77 seconds. Two later progress fetches
were canceled during teardown after the checkpoint had been acknowledged.
This revalidates the simulated-API browser flow; the LAN performance and live
provider limits above still apply.

The reproducible
[`qualify_native_media_controller_browser.py`](../scripts/qualify_native_media_controller_browser.py)
now exercises the built client against the actual controller app and its media
API handlers. It signs into a temporary named user, searches a seeded scoped
catalog, selects a viewer-granted offer and subtitle/audio tracks, creates a
real FFmpeg HLS package, and serves its manifests and segments through the
authenticated API. Chromium `159.0.8154.6` decoded 640×360 video at 2.01
seconds; a rerun asserted that audio stream 2/Japanese and subtitle stream
3/English were retained in the durable HLS session. A local Seerr fixture
returned an unavailable TMDB work, which the viewer saved
to the watchlist without starting HLS playback; the entry remained after
controller restart and index reopen. Pause stored about 2.0 seconds of
progress for the scoped viewer. The still-authorized HLS manifest and segment remained
available after restart; reauthenticating and starting the same track
selection reused the persisted package and resumed in Chromium at 2.01
seconds. The same named viewer fetched 1,024 bytes from the selected offer's
direct-content URL and received HTTP 206 with `Accept-Ranges: bytes`; a second
authenticated request at a nonzero offset returned the exact requested
1,024-byte `Content-Range`. The 2026-12-13 integrated controller/browser run
exercised successful API operations plus expected 404 denials after grant
revocation. It verifies the local synthetic controller-to-browser Seerr
discovery, scoped watchlist, HLS, progress, and direct-play flows across a
controller restart, including named JWT authentication and recovery. The
Seerr endpoint is a local fixture, so request acceptance, provider-side state,
and live Jellyfin behavior remain unqualified.

A fresh integrated run on 2026-12-13 passed the same controller/browser path:
Chromium 159.0.8154.6 completed direct MP4 byte-range seek and progress
persistence, saved the unavailable Seerr work without playback, switched audio
and subtitles during HLS playback, and resumed the durable HLS session at
2.01 seconds after controller restart. After grant revocation, the browser
stopped at the expected segment boundary with 9.50 seconds buffered and
continued 9.42 seconds. The run also played the authenticated MP4 through mpv
and virtual outputs, measuring 446.03 Hz audio, 8.0 ms p95 and 12.2 ms maximum
mpv-reported A/V sync, and verified seek/pause/resume by IPC. The qualification
now permits HTTP 404 only for optional migrated-artwork requests, which return
404 when the fixture has no imported artwork; other API errors still fail the
run. The run passed with only those expected missing-artwork and revoked-HLS
responses. This remains synthetic local API and media evidence, not live
Seerr/Jellyfin or physical receiver qualification.

A fresh integrated controller/browser qualification passed on 2026-12-14
using Chromium 159.0.8154.6. It restored the index and artwork into an
isolated root, verified and rebound both adopted media files, retained
viewer-authored metadata corrections through provider rescan, and completed
authenticated direct MP4 playback, range seek, track selection, HLS playback,
controller restart/resume, and grant-revocation checks. It also deliberately
linked a native item to the wrong existing Jellyfin work, queried exact
viewer-scoped identity candidates, opened the matching catalog item for review,
then corrected the native item's external ID. Readback confirmed the old work
still contained only the Jellyfin item, the corrected work contained only the
native item, and the native offer followed its item's corrected identity. The
candidate response omitted provider paths. The HLS browser resumed at 2.03
seconds after restart; after grant revocation its 9.50-second buffer drained
for 9.41 seconds before waiting, and later requests returned HTTP 404. Native
embedded `mov_text` changed 3,430 caption-region pixels against the
subtitle-free rendition. The direct MP4 also played through mpv/Xvfb and a
temporary virtual audio sink: the 640×360 frame decoded, captured audio
measured RMS 693.2 at 446.03 Hz, and 58 mpv sync samples measured 9.9 ms p95
and 15.0 ms maximum. Seek to 30.00 seconds, pause, and resume past 30.50
seconds passed. The run reported
91 successful media API responses out of 105, with expected authorization
denials after revocation. This refreshes local synthetic/controller evidence;
it does not qualify live provider behavior, real-media coverage, or a physical
receiver.

The identity-collision API and legacy-index migration changes passed all 63
tests in `tests/unit/controller/test_media_index.py` and
`tests/unit/controller/test_api_governance.py`. The production Media UI build
also passed with `tsc -b` and Vite; the browser qualification above exercised
the candidate-list and correction controls in Chromium. The candidate lookup
uses viewer/type/freshness and reviewed-ID SQLite indexes and returns at most
50 rows with an explicit truncation marker.

On 2026-12-14, the broader regression command
`python3 -m pytest -q tests/unit/controller/test_*media*.py tests/unit/controller/test_jellyfin_compat.py tests/unit/test_routing`
passed 841 tests. The current network-isolated Podman recovery qualifier and
the integrated Chromium native/controller qualifier also passed after the
catalog identity schema migration. These remain synthetic/local qualifications;
they do not close provider-backed or physical-receiver acceptance.

The native media UI selects browser direct play when the fresh track probe
identifies MP4 with H.264 video, or an AV1 Main 8-bit 4:2:0 stream with an exact
RFC 6381 codec string, plus at most one AAC audio track, no embedded subtitles,
the selected default audio, and browser support for the exact MP4 codec list.
Other offers continue through HLS so alternate audio and subtitle selection
remain available.
On 2026-12-13, [`qualify_av1_browser_decode.py`](../scripts/qualify_av1_browser_decode.py)
loaded the published 1920×1080 AV1/AAC candidate from a local HTTP source in
Chromium `159.0.8154.6`, decoded 73 frames, and sought to 2.02 seconds. It
reported `probably` for the exact
`av01.0.08M.08,mp4a.40.2` codec declaration. The controller track endpoint now
extracts AV1 sequence-header profile, level, tier, and bit depth from both
supported FFmpeg `trace_headers` layouts; it accounts for tier and twelve-bit
fields omitted by the bitstream where the AV1 syntax defines their defaults.
The integrated controller/browser qualification then selected a viewer-granted
640×360 AV1/AAC MP4 in the shipped Media UI, issued its path-scoped ticket,
sought to 20.00 seconds via `Range: bytes=1900544-` (HTTP 206), and persisted
20,000 ms for that scoped viewer. This proves the authenticated controller and
UI direct-play path for this Chromium build and this AV1 profile; it does not
qualify other AV1 profiles, browser builds, or receiver hardware.
To qualify the optimization profile through that same shipped path,
`qualify_native_media_controller_browser.py` now accepts
`OZMA_BROWSER_DIRECT_MEDIA` for a supplied AV1/AAC file of at least 59 seconds;
the qualifier probes its codec and dimensions, then checks the rendered UI
dimensions against the probe. A 60.012-second stream-copy loop of the published
1920×1080 candidate from job `b62d10fd98b7cf659a528ecf7d048cc4` passed on
Chromium `159.0.8154.6`. The authenticated UI selected direct MP4, decoded at
1920×1080, sought to 20.00 seconds using an offset HTTP 206 range
(`bytes=12353536-`), and persisted 20,000 ms for the viewer. The integrated run
also passed HLS track selection, controller restart/resume, grant revocation,
and virtual-output checks. This closes the local shipped-UI AV1 Main level 8
path gap for this browser build and fixture; live provider, LAN, hardware
decoder, and physical receiver qualification remain open.
`POST /api/v1/media/offers/{offer_id}/content-ticket` rechecks the viewer grant
and issues a five-minute, audience-bound JWT as an HttpOnly, SameSite Strict
cookie scoped to that offer's exact content path. The auth middleware accepts
it only for `GET` on that content route; the URL contains no bearer token. A
cross-offer request without a separate ticket returns HTTP 401. The content
handler continues to recheck grant and file identity for every 64 KiB chunk.
Direct playback progress writes carry the offer ID and recheck its active
grant; HLS progress continues to derive identity from its durable session.
The content-ticket endpoint is authorized at the viewer's `read` scope.

On 2026-12-13 the integrated controller/browser qualification selected a
single-track H.264/AAC MP4 in the shipped Media UI, issued the path-scoped
ticket, sought to 20.00 seconds through `Range: bytes=2752512-` (HTTP 206), and
persisted 20,000 ms for the scoped viewer. The fixture delays only its local
direct-content response to ensure the seek occurs beyond read-ahead. The same
run verified that the ticket returns HTTP 404 with no media payload after its
grant is revoked. A second multitrack/subtitle fixture still selected the HLS
path, resumed the durable package after controller restart, and stopped new
segment delivery on grant revocation; its measured browser continuation was
9.41 seconds with 9.50 seconds buffered ahead. A separate direct-video probe
sought a 24,107,320-byte file to 30.03 seconds and observed
`Range: bytes=8388608-` (HTTP 206).
The ticket cookie's path, HttpOnly, SameSite, and five-minute lifetime
attributes were checked, as was denial of a request to another offer path.
The ticket was successfully issued with a read-only JWT. The production UI
build passed before this integrated run.

The qualification also passed authenticated MP4 delivery through mpv to Xvfb
and a PipeWire/PulseAudio null sink. mpv decoded 640x360 video, captured audio
at RMS 693.2 with a 446.03 Hz zero-crossing estimate, and recorded 57 sync
samples with p95 8.9 ms and maximum 13.5 ms. IPC observed start at 0.50 seconds,
seek to 30.00, stable pause, and resume past 30.50. Even through the throttled
local proxy, mpv requested only `Range: bytes=0-`; offset-range seeking remains
unqualified for mpv. These are local synthetic fixtures and a local-file
adapter. Live Jellyfin stream behavior, actual receiver timing, measured LAN
startup/seek targets, and household-network performance remain unqualified.
The local file adapter, synthetic offer, absent live Jellyfin/Seerr, simulated
household network, and unmeasured startup/seek targets remain limits.

A fresh 2026-12-13 run of
[`qualify_native_media_controller_browser.py`](../scripts/qualify_native_media_controller_browser.py)
again passed on Chromium 159.0.8154.6. The actual controller handlers served
authenticated HLS and direct MP4, preserved progress across restart, reused the
durable HLS session, and denied subsequent requests after grant revocation;
the generated mp4 also played through mpv/Xvfb and a virtual audio sink. The
browser sought to 20.00 seconds through HTTP 206 and persisted 20,000 ms. After
revocation, Chromium's 9.50-second buffer drained for 9.41 seconds before
waiting, and later playlist/segment requests returned 404. mpv decoded
640×360 video, captured 446.03 Hz audio, and recorded 58 sync samples with
8.0 ms p95 and 12.2 ms maximum offset. These are synthetic local/controller
fixtures, not live provider or household-network measurements.

The latest integrated controller/browser qualification passed on 2026-12-13
with Chromium 159.0.8154.6. It exercised authenticated H.264 range delivery,
AV1 UI direct-play seek and progress, HLS track selection and controller
restart/resume, grant revocation, and mpv playback through Xvfb and a virtual
audio sink. The HLS browser resumed at 2.03 seconds after restart; after grant
revocation, its 9.50-second buffer drained for 9.42 seconds before waiting and
later playlist/segment requests returned 404. The AV1 UI seek reached 20.00
seconds using an offset HTTP 206 range and persisted 20,000 ms. mpv decoded
640×360 video, captured 440 Hz audio at RMS 693.2 and 446.03 Hz measured, and
reported 58 A/V sync samples with 8.9 ms p95 and 13.5 ms maximum offset. These
are synthetic local/controller and virtual-output results; live provider
delivery, measured LAN performance, and physical receiver behavior remain open.

A fresh integrated qualification later on 2026-12-13 passed again against the
actual controller handlers. Chromium 159.0.8154.6 completed authenticated
nonzero MP4 range delivery, direct seek to 20.00 seconds with 20,000 ms
progress, HLS track replacement, controller restart, and durable-session
resume at 2.04 seconds. Revoking the HLS grant stopped new segment delivery;
the browser drained its 9.49-second buffer for 9.40 seconds before waiting,
and later segment/playlist requests received 404. mpv decoded the generated
640×360 MP4 through Xvfb and a virtual sink, measured 446.03 Hz audio at RMS
693.2, and reported 58 A/V sync samples at 8.9 ms p95 and 13.5 ms maximum.
Its throttled direct-play read still requested only `bytes=0-`; offset-range
seek in mpv remains unqualified. A diagnostic repeat with mpv's
`--force-seekable=yes` still observed only the initial `bytes=0-` request, so
that option did not close the gap. This run confirms local authenticated
controller, browser, and virtual-output behavior only; the local-file adapter,
synthetic offer, and lack of live provider, LAN, and receiver measurements
remain limits.

The Media UI now imports `hls.js` only after the selected offer needs HLS;
browsing and direct MP4 playback no longer load the HLS engine. The production
build emits an 18.74 kB MediaPage chunk (5.66 kB gzip) and a separate 599.99 kB
HLS chunk (186.91 kB gzip). A fresh build and integrated Chromium/controller/
mpv qualification passed after this change, including direct byte-range seek,
HLS progress and session recovery across restart, grant revocation, and virtual
output seek/pause/resume. The remaining large HLS chunk is loaded only for HLS
playback; Chromium observed no HLS chunk request during browsing or direct MP4
playback, then loaded the chunk on HLS selection. In this run mpv reported 57
sync samples at 8.9 ms p95 and 13.5 ms maximum offset; the browser's HLS buffer
drained in 9.42 seconds after revocation. Live provider and LAN performance
remain unqualified.

Native HLS playback progress is now stored by principal scope, work ID, and
edition ID. The authenticated progress write derives the media identity from
an active HLS session and rechecks its grant; a viewer cannot write another
viewer’s progress or submit an arbitrary work identity. Progress is
checkpointed every 15 seconds and on pause/end, and positions at or above 90%
are stored as watched. A fresh index restores progress and the index backup
test includes it. Hidden-tab and `pagehide` events send an authenticated
keepalive checkpoint. The Chromium fixture resumed from a stored 2-second
position, sought to 5.5 seconds, and confirmed progress writes on both pause
and a simulated `pagehide`. It then reloaded the client, reauthenticated
because the JWT is memory-only, reopened the item, and resumed at 5.76 seconds
from the persisted checkpoint. Two additional progress fetches were canceled
during teardown after that checkpoint had been acknowledged; the restarted
client still resumed from the stored position. API qualification verifies
viewer isolation and denies a progress write after grant revocation. Browser
API calls are simulated, so this does not qualify deployed progress exchange,
abrupt process termination before a checkpoint is acknowledged, or migration
reconciliation. Jellyfin catalog ingestion now requests and preserves
`RunTimeTicks` with viewer-scoped `UserData`. The progress read API returns
Jellyfin's watched/resume projection separately from native progress, bound to
the authenticated mapped principal, stable work identity, exact provider item,
fresh catalog row, and source revision. Jellyfin ticks convert at 10,000 per
millisecond; missing `UserData` and stale rows do not expose an old checkpoint.
Failed staged scans preserve the previous checkpoint, and the backup/restore
fixture confirms the projection survives with its source catalog record.
The UI prefers native resume state when available and falls back to fresh
provider resume state. Focused qualification covers projection, tick/runtime
conversion, scope isolation, native/provider separation, missing progress after
an update, watched-state conversion, mismatched work/provider IDs, failed scans,
backup/restore, and stale rows; 55 media-index, catalog-adapter, and
authenticated API tests passed, and the UI production build passed on
2026-12-13. This is
local fixture evidence only; live Jellyfin progress polling, credential
revocation, provider update/deletion behavior, and any progress writeback are
not qualified.
The Chromium browser qualification now also exercises resume precedence: when
native progress is absent it seeks to the returned Jellyfin checkpoint; after
a newer native checkpoint is saved, reauthentication and reload seek to the
native checkpoint instead of the older provider value. The fixture asserts the
provider item ID in the read request and observes the initial and restart seek
events on Chromium 159.0.8154.6. It uses simulated catalog and progress APIs,
so this verifies UI projection and precedence, not live Jellyfin polling.
Browser adaptation has only the deterministic throttled fixture above, not a
measured household network profile. The revocation check bounds application
delivery before each segment chunk and now measures client-buffered playback
in Chromium; see the 2026-12-14 run below. Household network behavior remains
unqualified.

On 2026-12-13 the reproducible
[`qualify_virtual_media_output.sh`](../scripts/qualify_virtual_media_output.sh)
fixture generated a 15-second H.264/AAC clip, played it through mpv using an
Xvfb display and a PipeWire/PulseAudio virtual sink, and captured both outputs.
The expected 640x360 video region measured 255.0/255 mean intensity; captured
audio measured RMS 14,188.2 and 439.67 Hz against the 440 Hz test tone. The
playback monitor reported 58 A/V sync samples, with 5.8 ms p95 and 9.8 ms
maximum offset. mpv advanced to 4.70 s, sought to 8.00 s, held there while
paused, and resumed past 8.50 s. Artifacts are in
`/tmp/ozma-av-virtual.BzgTxy`. A repeat run on 2026-12-13 reported 59 A/V
sync samples, 6.4 ms p95 and 10.8 ms maximum offset; mpv advanced to 4.77 s,
sought to 8.00 s, held there while paused, and resumed past 8.50 s. The captured
video region measured 255.0/255; audio RMS was 14,188.2 at 439.67 Hz. This
confirms a local virtual output path only;
it does not qualify a browser, Jellyfin delivery, or a LAN receiver.
The latest repeat on 2026-12-13 produced 59 A/V sync samples (5.7 ms p95,
9.7 ms maximum); mpv sought to 8.00 s, paused at that position, and resumed
past 8.50 s. The virtual display captured the expected 640×360 frame and
440 Hz tone (439.67 Hz). Artifacts are in `/tmp/ozma-av-virtual.D5sDZe`.
This remains synthetic local software-output evidence.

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

[`media-migration-operations.md`](media-migration-operations.md) gives
operators the current dry-run, apply, media/artwork/index protection, restored
root rebinding, credential reauthorization, and client rollback procedure. It
marks media-byte backup, clean-host restore, and live-Jellyfin rollback as
operator responsibilities that still need deployment rehearsal.

The index now exposes `MediaIndex.backup(destination)`, which uses SQLite's
online backup API to create an integrity-checked, mode-0600 snapshot and
publishes it without overwriting an existing destination. A targeted restore
test opens the snapshot as a fresh index and verifies catalog state, a saved
watchlist entry, viewer-scoped playback progress, a viewer-scoped offer and
grant, a planned optimization job, and its capacity reservation; it also
checks private file permissions and no-overwrite behavior. The migration
runtime fixture now also backs up post-import state, restores it to a new index
path, and verifies the migrated item metadata, viewer mapping, library access,
post-cutover progress, and shared adopted-file reference. A second viewer's
catalog item also survives the snapshot and remains unavailable under the
migrated viewer's scope. The restored index resolves and hashes the original
root-relative media file and reads its bytes unchanged through the
verified-file reader. This remains local fixture
recovery: SQLite snapshots do not include media bytes, artwork files, or
provider credentials. The integrated fixture now stages media into a separate
recovery root, removes the original fixture root, restores the index, and
rebinds the adopted root only after every adopted file's size and SHA-256
match. The controller then serves browser and virtual-output playback from
that recovered root, including restart/resume and grant revocation. This is an
isolated same-host recovery rehearsal; provider credentials, clean-host
provisioning, physical host failure, client rollback, and deployed recovery
remain open.

`scripts/qualify_media_recovery_container.py` passes with rootless Podman and
`python:3.12-slim-bookworm`. It runs network-isolated, restores the SQLite
snapshot with the relocated media-root map, restores artwork against that
index, and verifies adopted-file resolution and hashes inside the container.
It builds a disposable controller-requirements image from
[`scripts/media-recovery/Containerfile`](../scripts/media-recovery/Containerfile),
copies only controller code and static assets into a temporary runtime tree,
and starts `controller/main.py --virtual-only` with the restored index and
roots. The production startup path discovers the native media runtime and
provides health and named-viewer token routes. The configured viewer selects
the restored offer, reads an HTTP 206 media range, and retrieves restored
artwork over authenticated routes. A second named user is denied offer
selection, media-range access, and artwork reads with HTTP 403. Host-side
checks confirm the mounted media/artwork bytes and mode-0600 files. A fresh
2026-12-14 rerun passed against the production entrypoint in the
network-isolated container. This qualifies service startup and viewer
isolation after recovery; `--virtual-only` and network isolation do not qualify
hardware services, separate-host provisioning, physical host failure, client
rollback, or deployed recovery.

**Recovery-container rerun against the current controller tree (2026-12-16):**
The network-isolated Podman rehearsal passed again using the cached Python
base and pinned recovery API image. The container restored the SQLite backup,
rebound the adopted media root after the original media and artwork roots had
been removed, and started the production controller entrypoint. Named-viewer
login, offer selection, HTTP 206 range delivery, and artwork read passed; a
second viewer received HTTP 403 for offer selection, media range, and artwork.
Host-side media/artwork hashes and mode-0600 checks passed. This revalidates
clean-container recovery against the latest controller change; it does not
establish separate-host provisioning, physical host failure, provider
credential recovery, client rollback, or deployed recovery.

A third 2026-12-14 rerun passed with rootless Podman and the pinned
`python:3.12-slim-bookworm` base image: the restored production controller
served the relocated adopted-file range and artwork to the mapped viewer, and
returned HTTP 403 for the second viewer's offer, media-range, and artwork
requests. The host-side byte and private-mode checks passed against the current
controller tree. This repeats the same-host, network-isolated evidence; the
external deployment and physical recovery gates remain open.

A fresh 2026-12-14 rerun after the HLS encoder-profile changes passed the same
network-isolated rootless Podman recovery path: the restored controller served
the relocated media range and artwork to the mapped viewer, denied the second
viewer with HTTP 403, and passed host-side byte and private-mode readback. This
confirms the default HLS configuration did not regress recovery startup or
authorization. It remains same-host synthetic evidence, not separate-host or
deployed recovery qualification.

The current worktree's recovery-container rerun initially stopped while
copying the controller tree because `users.json.lock` was root-owned and the
fixture copier excluded `users.json` but not its lock file. The copier now
excludes that runtime lock alongside the user database. A repeat passed through
rootless Podman with networking disabled: the restored production controller
served the adopted media range and artwork to the mapped viewer, denied a
second viewer's offer, media-range, and artwork requests with HTTP 403, and
passed host-side byte/hash and mode-0600 checks. This closes the current-tree
same-host recovery-container check; it does not prove clean-host provisioning
or physical host recovery.

A fresh current-tree recovery-container run on 2026-12-15 again passed using
rootless Podman and the pinned Python 3.12 slim Bookworm image. The restored
production controller started without network access, returned a named-viewer
token, served the relocated adopted-media HTTP 206 range and restored artwork,
and denied a second viewer's offer selection, media-range, and artwork reads
with HTTP 403. Host readback confirmed relocated media and artwork bytes,
hashes, and private modes. The run repeats same-host, synthetic recovery and
authorization evidence; separate-host provisioning, external secrets,
physical host failure, and deployed client rollback remain unqualified.

A current-tree rerun passed on 2026-12-15 using the prebuilt recovery API image
and rootless Podman. The recovery qualifier now uses `--userns=keep-id` with
the invoking UID/GID for Podman, and the invoking UID/GID for Docker, so
network-isolated containers can read the private mounted workspace and leave
temporary files removable by the host user. It restored the relocated index,
media, and artwork, started the production controller, served an authorized
HTTP 206 range and artwork to the mapped viewer, and returned HTTP 403 for a
second viewer's offer, range, and artwork requests. Host verification passed
for media/artwork bytes, hashes, and mode-0600 files. This repeats the same-host
container gate; separate-host provisioning and deployed recovery remain open.

The recovery-container qualifier was rerun again against the current worktree:
rootless Podman restored the index, rebound the media root, and restored
artwork in a network-isolated container. The production controller served the
mapped named viewer's offer, an HTTP 206 range, and artwork; it denied a
second viewer's offer, range, and artwork requests with HTTP 403. Host-side
media/artwork byte and private-mode verification passed. This confirms the
same-host recovery regression remains clear; separate-host provisioning,
physical host failure, and deployed rollback remain open.

**Current recovery-container rerun (2026-12-16 04:47 local):**
`python3 scripts/qualify_media_recovery_container.py` passed again with rootless
Podman and network isolation. The restored production controller returned a
named-viewer token, served the relocated media range with HTTP 206 and the
restored artwork, and returned HTTP 403 for a second viewer's offer, range,
and artwork requests. Host-side byte, hash, and mode-0600 checks passed. This
repeats current-tree same-host recovery evidence; no clean-host, physical-host,
external-credential, or deployed rollback claim is added.

`MediaIndex.rebind_migration_root` supports that recovery step: it validates
the destination directory, rejects symbolic-link and escaping paths, verifies
every shared adopted file against stored size and SHA-256, then updates the
root mapping in one SQLite transaction. A regression confirms a mismatched
copy leaves the original mapping intact and a verified copy resolves only
under the new allowlisted root. The media-index and migration-runtime slice
passed 42 tests after this recovery operation was added. A fresh run on
2026-12-13 of `python3 -m pytest -q tests/unit/controller/test_media_index.py
tests/unit/controller/test_media_migration.py
tests/unit/controller/test_media_migration_runtime.py` passes 59 tests. The
rootless Podman container recovery qualification was also rerun on this date
and passed named-viewer API access, explicit second-viewer denial, byte-range,
artwork, relocated-root, and private-file-mode checks described above.

The integrated 2026-12-13 controller/browser qualification now carries this
restore path through relocated adopted files: it imports two source files,
backs up the post-import index, restores it to a new path, copies both files
into a separate recovery root, removes the original root, verifies both copied
hashes, and atomically rebinds the index root mapping. It separately backs up
the indexed artwork, restores it against the recovered index into that recovery
root, removes the original artwork root, and verifies authenticated artwork
serving from the restored files. It updates destination path readback evidence
for the recovered media paths before starting the controller. Playback then
passed browser MP4 range seeking and HLS track selection,
controller restart/resume at 2.03 seconds, and grant revocation. This rerun
confirmed a nonzero MP4 range (`bytes=8388608-`, HTTP 206), persisted the
20-second direct-play checkpoint, and returned to HLS playback after changing
tracks at 2.02 seconds from the 2.01-second prior position. HLS playback
continued 9.41 seconds from a 9.50-second buffer after revocation before
waiting; later segment and playlist requests returned 404. The recovered-root
run also played through mpv and virtual outputs (446.03 Hz audio, RMS 693.2;
58 A/V sync samples at 8.9 ms p95 and 13.5 ms maximum). This joins local
index/artwork restore, byte relocation, hash-verified root rebinding, controller
startup, authenticated artwork, and software playback in one synthetic
fixture. It does not prove separate-host
provisioning, live provider behavior, LAN performance, independent A/V timing,
or physical receiver playback. mpv still requested only `bytes=0-` during
direct seek; Chromium exercised nonzero byte ranges.

The integrated controller/browser qualifier was rerun on 2026-12-13 against
the current worktree and passed. Recovery restored and rebound relocated media
and artwork; the UI saved viewer-scoped metadata corrections and a rescan
preserved them. Chromium decoded 640×360 direct MP4, sought to 30.04 seconds,
read a nonzero authenticated byte range, and persisted progress. mpv decoded
the authenticated controller stream through Xvfb and the virtual audio sink
(446.03 Hz, RMS 693.2; 58 A/V timing samples at 8.0 ms p95 and 12.2 ms max).
The shipped UI also completed Seerr search, watchlist save, catalog and offer
selection, HLS track changes, restart/resume at 2.02 seconds, and progress
persistence. Revoked grants stopped subsequent HLS requests after 9.40 seconds
of buffered playback; expected denied requests were returned as 404. The run
reported 55 successful media API responses out of 66, including expected
authorization denials after revocation. It remains synthetic local evidence,
not provider deployment, LAN, or physical receiver qualification.

The index now stores a viewer-scoped manual metadata overlay separately from
provider observations. The write-scoped catalog route accepts only a small
allowlist of descriptive fields and an expected source revision; reads expose
both provider facts and the effective merged metadata. A complete staged
rescan updates provider facts without replacing local corrections, and the
SQLite backup carries the overlay into restore. The focused index and API
governance suites pass 55 tests, including cross-user denial, stale-revision
rejection, rescan preservation, and backup/restore. The migration regression
now also moves the adopted fixture file on disk from `Arrival/Arrival.mkv` to
`Movies/Arrival.mkv`, then repeats the import with a newer provider checkpoint.
It verifies the file bytes remain identical, the stored relative path resolves
to the moved file, the provider item and canonical work identity remain stable,
the local metadata correction survives, and newer provider progress does not
replace the Ozma checkpoint. The migration, runtime, and media-index regression
slice passed 57 tests on 2026-12-13, including this move/reimport case and the
runtime dry-run/apply/repeat check. This strengthens local migration evidence;
file moves observed and reconciled by a live Jellyfin rescan still
require provider-backed qualification. After adding the overlay schema,
effective name fallback, and root file audit, a combined catalog, migration,
index, and API governance run passed 100 tests on 2026-12-13. These fixtures
still do not establish live provider behavior.

The Media page now loads a fresh catalog item before editing, displays
allowlisted provider facts separately from account-scoped corrections, and
saves changes through the revision-guarded write route. A stale revision
reloads current provider facts and requires the viewer to review and submit
again. Blank or provider-matching fields remove the local override so current
provider values show through. The production UI build passed after this
integration; deployed user interaction and rescan behavior still require a
configured viewer runtime.

The 2026-12-13 controller/browser qualification now exercises this editor on
the shipped Media page: it saves an overview and genre correction, confirms
the provider projection remains separate, performs a complete synthetic
catalog rescan with changed provider metadata, and verifies the local
correction remains in both the UI and index. The same full run passed scoped
catalog and Seerr browsing, authenticated direct-content ranges, browser
direct-play seek and progress, HLS playback and track changes, controller
restart/resume, grant revocation, and mpv/Xvfb virtual-output A/V capture.
These are synthetic/local integration results; Jellyfin and Seerr credentials,
provider-side mutations, LAN targets, and physical receiver behavior remain
unqualified.
The latest integrated run also seeds one content-addressed migrated artwork
asset in a private store and imports its viewer-bound catalog reference. The
authenticated artwork route returned the PNG, and Chromium loaded the 32×32
image through the shipped Media UI. This verifies local API-to-browser display
for a stored asset; it does not qualify artwork completeness or transfer from
a live Jellyfin server. Other fixture entries without artwork return the
expected optional 404, while the browser qualification still fails on other
unexpected media API errors.
`controller/media_migration.py` provides a deterministic, credential-free
preflight report over viewer-scoped observations and an explicit mapping
manifest. It blocks readiness for unmapped or duplicate viewers, orphan
mappings, unknown or reused Ozma accounts, and missing required metadata; it
reports the permissions and item counts supplied for each mapped viewer. The
report and mapping types contain no credential field. A collector verifies
each viewer adapter's `/Users/Me` identity, reads a fixed permission allowlist,
and counts fresh metadata from a complete catalog snapshot while detecting
sync changes. The household orchestrator aborts the report if any configured
viewer cannot be observed. The administrator adapter reads the explicitly
configured `/Users/{id}` profile, verifies its returned identity and
administrator policy, and confirms that identity appears in the complete
`/Users` inventory before comparing provider profiles with collected viewer
profiles and reporting omissions. This supports Jellyfin API-key credentials,
for which `/Users/Me` returns HTTP 400 even though the key can read the
configured admin profile and full inventory. Focused fixtures cover these
cases, but the
controller runtime still binds one viewer through environment settings and
does not provision administrator and per-viewer adapters or expose a
migration command integrated with service configuration. The standalone
operator command is `python3 scripts/media_migration_preflight.py`. It reads a
mode-0600 JSON manifest named by `OZMA_MEDIA_MIGRATION_MANIFEST`, containing
`version: 1`, explicit viewer IDs/account UUIDs/principal scopes, token
environment-variable names, required metadata fields, and per-viewer file
root mappings with operator IDs plus Jellyfin and local root paths. Supply the
Jellyfin origin, an administrator API key and user ID, one token environment
variable per viewer, and a private `OZMA_MEDIA_MIGRATION_INDEX_PATH` distinct
from the production media index. The command refreshes each viewer's catalog
into that staging index, audits movie and episode paths against the configured
roots, compares mappings to the administrator's full `/Users` inventory, and
prints a report without tokens or absolute paths. File auditing checks
existence, regular-file status, symlinks, duplicate file references, and
logical versus unique bytes; it does not hash, move, or adopt media. The report
includes allowlisted permissions for every discovered viewer, including
viewers without a mapping; configured viewer profiles must match the admin
inventory, and profiles and inventory are re-read to detect changes during
collection. Exit status 0 means the preflight found no listed blockers, 1
means the report has cutover blockers, and 2 means configuration or provider
observation failed.
This is an acceptance building block, not a completed migration workflow. It
also rejects mapping scopes that do not match the collected viewer scope or
that are reused across viewers. It re-reads the viewer identity, permissions,
and account inventory after collection and aborts if they change during the
run. On 2026-12-13, the focused migration, runtime, and Jellyfin adapter run
passed 46 tests; this verifies report rules and collection behavior against
local fixtures, not live migration behavior. A 2026-12-15 live read-only
preflight then completed against the configured Jellyfin server using the
stored API key, explicit admin identity, a password-authenticated qualification
viewer, and a private staging index. The provider returned six user profiles;
only one viewer/account mapping and viewer credential were configured, so the
report correctly listed five unmapped and unobserved provider viewers and
returned `ready_for_cutover=false`. The qualification viewer's library had
zero migration items. The protected mode-600 report is
`/home/matt/.config/ozma/media-qualification/evidence/jellyfin-migration-preflight-2026-12-15/report.json`;
the staging database and manifest are private as well. This validates the
live-provider operator preflight path and identifies the missing household-wide viewer
inventory and mappings; it does not qualify cutover, a real media import,
artwork transfer, rollback, or deployed recovery.
A mode-600 mapping worksheet now records the same six Jellyfin profiles (two
administrators) alongside the deployed Ozma account inventory, which currently
contains only the dedicated qualification member. Its Ozma UUID, principal
scope, and viewer-token environment fields are deliberately blank for every
provider account; it does not guess household associations. The worksheet is
`/home/matt/.config/ozma/media-qualification/evidence/jellyfin-migration-preflight-2026-12-15/account-mapping-worksheet.json`.
The earlier live preflight's one mapped UUID belongs to the separate protected
qualification `users.json` and does not match the deployed controller account
UUID. The worksheet records it as qualification-only and explicitly excludes
it from household mappings.

A current media/routing regression run initially exposed four stale migration
fixtures: they omitted the administrator identity from the provider's `/Users`
inventory, while the live adapter now verifies the configured administrator
profile and requires the complete provider inventory. The fixtures now model
separate administrator and viewer identities, including an explicitly mapped
administrator for successful dry-run/import cases and an unmapped administrator
case that correctly blocks readiness. The focused migration suites pass all 22
cases, and the complete media/routing set passes all 867 cases. This is local
contract evidence; the live household manifest, per-viewer credentials, and
staging index remain missing, so cutover is still not ready.

The operator command `python3 scripts/media_migration_import.py` now builds a
dry-run from the ready preflight. It hashes each validated local file, imports
the complete viewer-scoped catalog into the configured production index, and
stores only a root ID plus relative path for each adopted file. `--apply`
requires `OZMA_MEDIA_INDEX_PATH` and a new absolute
`OZMA_MEDIA_MIGRATION_BACKUP_PATH`; the command creates the private SQLite
backup before one transaction records viewer/account mappings, catalog rows,
adopted file identities, and initial Jellyfin watched/resume state. Repeating
the import updates the same provider item records and paths, leaves local
metadata corrections intact, and does not replace progress already recorded
in Ozma. Adopted paths remain marked shared and are never retirement eligible
through this workflow. The importer reads and hashes files without moving or
modifying them. Collection inventory now imports viewer-visible Jellyfin
BoxSets with ordered movie, series, and episode membership, metadata, and a
revision over the metadata and ordered members. Read APIs expose collection
summaries and bounded membership pages only to the configured named JWT
viewer; membership pages return provider item IDs and path-free collection
metadata plus the matching path-free catalog projection. The Media page now
lists these collections and pages through ordered member titles, years, and
types, retaining provider item IDs for identity. Fixture governance coverage
checks pagination bounds and rejects a different viewer; the focused API and
media-index slice passed 37 tests, and the production UI build passes.
Migration now downloads tagged item and collection artwork during dry-run,
allowing the provider's image response, MIME type, signature, and size to be
checked before apply. Supported types are JPEG, PNG, WebP, and GIF; each image
is limited to 8 MiB and the complete import to 256 MiB. Apply writes
content-addressed files below the private `OZMA_MEDIA_ARTWORK_ROOT` directory
and stores only relative references, digests, MIME types, and viewer/entity
identity in the index. The viewer-bound artwork endpoint checks the digest
before returning bytes; the Media page lazily loads primary artwork for catalog
items and collections when present. Preflight also captures Jellyfin's
`EnableAllFolders` and `EnabledFolders` policy from both the viewer token and
administrator inventory; missing, malformed, or inconsistent access policy
blocks cutover. Apply stores the explicit folder IDs per principal scope, and
`GET /api/v1/media/catalog/library-access` exposes that policy only to the
mapped viewer. `scripts/media_migration_artwork_store.py backup CURRENT_INDEX
CURRENT_ARTWORK_ROOT ARTWORK_BACKUP_DIR` now exports only indexed current
artwork into a new private directory, verifying source size and SHA-256 and
writing a manifest bound to each viewer/entity reference. Its `restore`
operation is run as `python3 scripts/media_migration_artwork_store.py restore
RESTORED_INDEX ARTWORK_BACKUP_DIR NEW_ARTWORK_ROOT`; it checks that manifest
against the restored index, verifies each
backed-up image again, and copies it into a new private artwork root; a corrupt
image is rejected and the partial destination is removed. The migration
runtime fixture exercises backup, index restore, artwork restore, mode-0600
files, and corruption rejection. This protects imported artwork in a separate
recovery artifact; deployed backup scheduling and clean-host startup remain
open. Local mock qualification covers dry-run,
backup, apply, root-relative media adoption, content-addressed artwork storage,
repeat import, and backup/restore. The rollback command
`python3 scripts/media_migration_restore.py BACKUP DESTINATION` verifies a
private index snapshot and integrity-checks a restored copy at a new path; it
never replaces an existing index. For recovery on a host with different media
mount paths, repeat `--root-map PRINCIPAL_SCOPE ROOT_ID NEW_DIRECTORY`; the
command verifies every adopted file before rebinding the restored root, and
removes the newly restored index if any requested rebind fails. A command-level
fixture verifies successful relocation and rejection/cleanup for mismatched
bytes. The local migration fixture restores the
pre-import snapshot, verifies the imported catalog and progress are absent,
and confirms the source media bytes remain unchanged. For an operational
revert, stop the controller, preserve the post-cutover index and artwork store,
restore the pre-import snapshot to a new path, point
`OZMA_MEDIA_INDEX_PATH` there, restart, and point clients back to Jellyfin.
On 2026-12-13, the operator restore command itself was run against a private
synthetic pre-cutover snapshot. The restored CLI output retained its scoped
catalog item, passed SQLite `integrity_check`, had mode 0600, and refused an
existing destination without changing its marker bytes. This qualifies the
command's local restore and no-overwrite behavior; it does not rehearse a live
controller cutback or restore external artwork and media bytes.
Before the revert, run
`python3 scripts/media_migration_export_progress.py CURRENT_INDEX EXPORT.json`
to create a mode-0600 export. It records the mapped Jellyfin account, exact
provider item matches, position and duration in milliseconds and Jellyfin
ticks, and watched state; unmatched native-only editions are marked. The
export states that no provider writeback occurred. Review and reconcile these
records through the provider's supported account interface; Ozma does not yet
automate writeback. Restoring the pre-import snapshot alone does not replay
progress written after that snapshot. Preserve the post-cutover index and
artwork store separately; SQLite backup does not include artwork bytes.
On 2026-12-13, the progress-export command itself produced a private export
from a synthetic migrated index. It matched the Jellyfin account and item,
converted 5,600 ms to 56,000,000 ticks, marked an unmatched native edition,
declared `provider_writeback_performed=false`, used mode 0600, and refused to
overwrite an existing export. This exercises the operator artifact without
writing progress to a provider.
The live Jellyfin move-and-rescan probe on 2026-12-15 used the official
Big Buck Bunny sample with matching TMDB and IMDb IDs. After the linked
viewer's progress was set to seven seconds, the file directory was moved within
the isolated library and Jellyfin rescanned. Jellyfin assigned a new item ID
and returned progress at zero despite the unchanged provider IDs. A repeat
using an item without provider IDs behaved the same way. Both runs deleted the
exact test items/files and verified an empty qualification root. The
provider-backed report is
`/home/matt/.config/ozma/media-qualification/evidence/jellyfin-migration-move-2026-12-15/report-provider-id.json`;
the no-provider-ID repeat is `report.json` in the same private directory. This
is a negative provider result: Jellyfin does not preserve item ID or progress
for this path move. The migration importer now carries Ozma progress to a
replacement provider edition only when viewer scope, stable work identity, and
adopted-file SHA-256 match and exactly one predecessor exists. Changed bytes,
a different work ID, and multiple possible predecessors do not transfer
progress. A new migration regression qualifies the replacement-ID case and
these fail-closed cases; the media-index and migration-runtime slice passes 54
tests. The exact live move has not been imported through the complete
migration runtime because household viewer mappings are incomplete, so
deployed move-and-rescan continuity remains open.
Artwork for other providers and deployed rollback rehearsal, provider file
readback, and playback of adopted records still require qualification.
The migration preflight/import, Jellyfin catalog, media-index, and catalog
runtime regression slice passed 106 tests on 2026-12-13. This validates the
import state machine and adopted-file delivery against fixtures; it does not
qualify a deployed household.
After adding artwork transfer and serving, the focused Jellyfin adapter,
migration runtime, media index, and artwork API governance slice passed 70
tests on 2026-12-13; `python3 -m py_compile` and the Media UI production build
also passed. The image fixtures verify transfer and digest checks locally,
not Jellyfin artwork completeness or a deployed migration.
The backup-restore rehearsal addition also passes its media-index and
migration-runtime tests; it is a clean-path file restore fixture, not a live
controller or client cutback. The migration-runtime fixture also exercises
the private post-cutover progress export, including account and provider-item
mapping and tick conversion. The media-index and migration-runtime suites now
pass 41 tests; both operator command help paths, Python compilation, and
`git diff --check` pass.
After adding explicit folder-policy capture and the viewer-bound library access
read route, the migration observation, Jellyfin adapter, migration runtime,
and media-index slice passed 85 tests. The focused access-route and migration
import governance pair passed 2 tests, with Python compilation passing again.
Those migration and operations acceptance items remain open.

On 2026-12-13, `scripts/qualify_virtual_media_output.sh` played a generated
640×360 H.264/AAC clip through mpv to the Xvfb display and a PulseAudio null
sink. The captured frame contained the expected white test region; the audio
monitor measured 439.67 Hz at RMS 14,188.2; mpv reported 60 A/V sync samples
with 5.2 ms p95 and 10.8 ms maximum offset. Seek to 8.00 seconds, pause, and
resume through 8.50 seconds passed. Artifacts are in
`/tmp/ozma-av-virtual.tM0djP`. This is synthetic local receiver evidence and
does not close live-provider, physical receiver, or deployed household gates.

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

A reproducible synthetic qualification command is available at
[`qualify_media_optimization.sh`](../scripts/qualify_media_optimization.sh).
The command now calls the shared `assess_optimization_candidate()` admission
gate against probed source and output signatures, so track, chapter, color,
geometry, frame rate, duration, savings, and VMAF checks exercise the same decision code
as unit qualification. `controller/media_optimization_worker.py` now runs
policy-keyed jobs persisted in the media index, verifies source revision and
candidate hash, records running and qualified checkpoints, skips already-AV1
inputs before encoding, reserves the maximum policy-eligible output size in the
shared destination-capacity ledger, checks estimated VMAF scratch space before
encoding, publishes accepted candidates atomically without overwriting, and
can resume a qualified staged output after interruption. On publication it
reduces the reservation to actual bytes; rejected, skipped, and never-started
cancelled jobs release it. The original remains in place. A fresh run on
2026-12-13 reached `published` with job `60e5de824db87b149da4b1def7e8a82f`:
the synthetic 1080p source was 4,292,139 bytes, the AV1 result was 2,817,368
bytes (34.36% smaller), and mean VMAF was 97.381715. The AAC packet hash was
preserved and the capacity ledger committed exactly 2,817,368 bytes. It used
FFmpeg 6.1.1-3ubuntu5, libvmaf commit `17a67b2`, and the pinned `vmaf_v0.6.1`
model (SHA-256 `5950d61fa1f861bd45d8149d80539ed9f3376cfc2495b8f0fa8e9f57cb131ee3`). Artifacts are in
`/tmp/ozma-vmaf.FNkzcg`; this synthetic run does not prove client playback.
The qualification command passed again on 2026-12-13 with job
`7ccd620e20c414c24cbd08f194fc6a78` and artifacts in
`/tmp/ozma-vmaf.DBx0hP`. The durable worker again published 2,817,368 bytes
from a 4,292,139-byte source; independently assessed savings were 34.36%,
mean VMAF was 97.381715, the AAC stream hash matched, and committed capacity
matched the output size. This repeats the synthetic profile result, not
household-media or client-playback acceptance.
Another full qualification on 2026-12-13 published job
`d3ad8b6d0e6fd6376f1d643abc69fa72` in one attempt. It reproduced the same
4,292,139-to-2,817,368-byte result, mean VMAF 97.381715, matching AAC stream
hash, and committed capacity of 2,817,368 bytes. Artifacts are in
`/tmp/ozma-vmaf.8Ay0AD`; the fixture remains synthetic and does not qualify
household media or client playback.
The latest qualification now includes an English SRT cue and two chapters.
Job `565be02e4dad68957c471ee3dbe71ba3` published in one attempt, preserving
the subtitle language, extracted cue text and timing, both chapter titles and
boundaries, BT.709 fields, and the AAC packet hash. The 3,774,644-byte source
became a 2,474,891-byte AV1 candidate (34.43% smaller) at mean VMAF 97.274152;
the capacity ledger matched the output size. Artifacts are in
`/tmp/ozma-vmaf.sFsHjG`. This is synthetic retention evidence, not household
content or receiver qualification.
The published candidate also passed
[`qualify_optimized_media_playback.sh`](../scripts/qualify_optimized_media_playback.sh)
through mpv 0.37.0, Xvfb, and the virtual audio sink. Its 640×360 frame had
luma standard deviation 98.2; the audio monitor measured RMS 2,432.1 and
captured a three-second run of the 440 Hz tone. Fifty-nine mpv sync samples had
12.2 ms p95 and 15.0 ms maximum. Seek, pause, and resume read back at 2.20,
2.21, and 2.71 seconds. Artifacts are in
`/tmp/ozma-optimized-playback.d6lru9`. This qualifies local software decoding
of the synthetic AV1 rendition only; browser, hardware decoder, Jellyfin,
LAN, and household receiver compatibility remain open.
A fresh 2026-12-13 rerun used the same published candidate. mpv again decoded
640×360 video (luma standard deviation 98.2), captured a 440 Hz tone with RMS
2,426.9 over a three-second run, and reported 58 timing samples at 12.2 ms p95
and 15.0 ms maximum. IPC verified start at 1.21 seconds, seek to 2.20, pause
at 2.21, and resume to 2.71 seconds. Chromium 159.0.8154.6 independently
loaded the 1920×1080 AV1/AAC candidate, decoded 73 frames, and sought to
2.02 seconds. Artifacts: `/tmp/ozma-optimized-playback.gIw4yO`. These remain
local synthetic software-decoder results; hardware, Jellyfin, LAN, and
household receiver compatibility remain open.
The durable optimization qualification was then rerun end to end on
2026-12-13 after building VMAF 3.0.0 commit
`17a67b238ce0539bdeafdc95961abac64fa16ea8` in `/tmp` with Meson 1.12.1 and
Ninja 1.13.2. The pinned model SHA-256 remained
`5950d61fa1f861bd45d8149d80539ed9f3376cfc2495b8f0fa8e9f57cb131ee3`. Durable
job `b62d10fd98b7cf659a528ecf7d048cc4` published in one attempt. The
3,774,644-byte H.264 source produced a 2,474,891-byte AV1 candidate (34.43%
smaller, mean VMAF 97.274152); AAC hash matched, the English subtitle and two
chapters survived, and committed capacity matched the output bytes. The newly
published candidate then passed mpv virtual-output playback (640×360 luma
standard deviation 98.2; 440 Hz audio, RMS 2,432.1; 59 sync samples at 10.9 ms
p95 and 13.5 ms maximum; seek/pause/resume passed) and Chromium 159.0.8154.6
decode/seek (1920×1080, 73 decoded frames, seek to 2.02 seconds). Artifacts:
`/tmp/ozma-vmaf.Or5f74` and `/tmp/ozma-optimized-playback.wmM2LV`. This joins
durable publication, pinned quality assessment, virtual-output playback, and
browser decode for one synthetic profile. It does not establish household
content quality, Jellyfin client behavior, hardware decode, LAN targets, or a
physical receiver.
On 2026-12-14, a fresh `scripts/qualify_media_optimization.sh` run published
durable job `b6a9b3012c27f1dd5d71921a6b2c645b` in one attempt. The 3,774,644-byte
H.264 source produced a 2,474,891-byte AV1 candidate (34.43% smaller) at mean
VMAF 97.274152 using FFmpeg 6.1.1-3ubuntu5, VMAF revision `17a67b2`, and the
pinned model SHA-256 `5950d61fa1f861bd45d8149d80539ed9f3376cfc2495b8f0fa8e9f57cb131ee3`.
The AAC packet hash matched, the English subtitle and two chapters were
preserved, and the capacity ledger committed exactly 2,474,891 bytes. That
published candidate then passed mpv/Xvfb virtual-output playback (440 Hz audio
at RMS 2,437.2; 59 A/V samples at 12.2 ms p95 and 15.0 ms maximum; seek,
pause, and resume passed) and Chromium 159.0.8154.6 decode/seek (1920×1080,
73 frames, seek to 2.02 seconds). Artifacts are in `/tmp/ozma-vmaf.RVA6Lz`
and `/tmp/ozma-optimized-playback.5ZV4jE`. This refreshes synthetic local
worker, quality, and software-decoder evidence; household media, hardware,
Jellyfin, LAN, and physical receiver qualification remain open.

A fresh 2026-12-15 client rerun used the retained published candidate at
`/tmp/ozma-vmaf.RVA6Lz/published/work/candidate-av1.mp4`. mpv/Xvfb decoded a
640×360 frame (luma standard deviation 98.2) and captured the 440 Hz fixture
tone at RMS 2,426.9; 59 A/V samples measured 12.2 ms p95 and 15.0 ms maximum.
Seek/pause/resume read back at 2.20/2.21/2.71 seconds. Chromium 159.0.8154.6
independently decoded the 1920×1080 AV1/AAC candidate, presented 73 frames, and
sought to 2.02 seconds. Playback artifacts are in
`/tmp/ozma-optimized-playback.tpE9Ol`. This refreshes software client evidence
for the synthetic profile; hardware decode, Jellyfin Media Player, household
content, LAN startup/seek targets, and physical receiver qualification remain
open.

On 2026-12-15, the durable optimization worker also published AV1 from Blender
Foundation's real Sintel 1080p trailer. The pinned 14,621,544-byte source
matched SHA-256 `34bbd52a4b89fdf63c8ace50b268da26653a59508288100cd3c23de276db7931`.
A stream-copy remux added explicit BT.709 SDR tags, then job
`41147cae0e895347f20b5d9541a0d398` encoded the 14,618,363-byte profile source
to a 6,893,976-byte AV1 candidate (52.84% smaller) at mean VMAF 95.469926.
The AAC packet hash matched, the job published in one attempt, and the
capacity ledger committed exactly the output size. The run used FFmpeg and
ffprobe 6.1.1-3ubuntu5, libvmaf revision `17a67b2`, the pinned
`vmaf_v0.6.1` model SHA-256
`5950d61fa1f861bd45d8149d80539ed9f3376cfc2495b8f0fa8e9f57cb131ee3`, native
1920×1080 yuv420p comparison without scaling, and four threads. Chromium
159.0.8154.6 decoded 73 frames at 1920×1080 and sought to 2.02 seconds. The
repeatable qualifier is
[`qualify_real_media_optimization.py`](../scripts/qualify_real_media_optimization.py);
the protected report is
`/home/matt/.config/ozma/media-qualification/evidence/real-media-optimization-2026-12-15/sintel-av1-065747.json`,
and the source/candidate artifacts are under
`/tmp/ozma-real-sintel-optimization-2026-12-15/`. This closes real-source
optimization and Chromium decode/seek for one short open trailer. It does not
qualify household-content quality, the pinned JMP/Jellyfin profile, hardware
decode, LAN startup targets, or a physical receiver. The fixture has no
subtitle or chapter tracks; track retention remains covered by the separate
synthetic qualification.

The same real AV1 candidate then passed the pinned Jellyfin Media Player gate
on 2026-12-15. The repeatable
[`qualify_real_av1_jellyfin_media_player.py`](../scripts/qualify_real_av1_jellyfin_media_player.py)
staged the 6,893,976-byte candidate in the isolated Jellyfin library and
confirmed JMP 1.12.0 was authenticated as the linked qualification viewer.
Jellyfin returned one direct-play AV1/AAC source; JMP used its native MPV
player, advanced, sought to 8.67 seconds, paused, resumed to 9.71 seconds, and
stopped with zero active sessions. Cleanup removed the exact item (HTTP 204),
media file and NFO, refreshed the library (HTTP 204), and verified zero viewer
matches and an empty qualification root. Protected evidence is at
`/home/matt/.config/ozma/media-qualification/evidence/real-media-optimization-2026-12-15/jellyfin-media-player-native-av1.json`.
This closes direct AV1 playback through the pinned native JMP player for this
real candidate on Ubuntu 24.04.2 LTS. The run used a local-host Jellyfin stream
and Xvfb, so LAN timing, decoded-frame/audio capture, hardware decode, and
physical output remain open.

A separate 2026-12-15 run verified the client's transcode-selection path for
the same AV1 candidate. With the test device profile's video direct-play
entry suppressed, Jellyfin Media Player 1.12.0 selected its native MPV player;
Jellyfin reported `SupportsTranscoding=true`, direct play/stream false, and an
H.264/AAC HLS transcode URL. Playback advanced, seek to 8.46 seconds, pause,
and resume to 9.46 seconds succeeded. The session closed and cleanup deleted
the exact item, refreshed the library, and verified zero viewer matches and an
empty qualification root. Protected report:
`/home/matt/.config/ozma/media-qualification/evidence/real-media-optimization-2026-12-15/jellyfin-media-player-native-av1.json`.
The simultaneous virtual-sink PCM capture was silent, so this run does not
qualify decoded audio or virtual audio output; it establishes client transcode
selection and playback controls only. LAN timing, audio/video sync, and
physical output remain open.

The same SHA-pinned AV1 candidate was also opened directly by the configured
physical lounge Kodi 21.3 receiver on 2026-12-15. Kodi acknowledged
`Player.Open`, fetched 7,156,120 bytes from the one-file qualification server,
and advanced the video position to 5.00 seconds at normal speed. The source
server was restricted to that receiver and stopped afterward; Kodi returned
to idle with zero active players. The receiver reported its 3840×2160 30 Hz
display mode. Protected evidence is
`/home/matt/.config/ozma/media-qualification/evidence/real-media-optimization-2026-12-15/kodi-physical-av1-playback.json`.
This demonstrates playback of the optimized real AV1 file on the physical
receiver. The one-run observation does not measure the plan's p95 startup or
seek targets, confirm receiver codec details, or prove decoded hardware output;
those optimization acceptance checks remain open.

`MediaIndex.reconcile_placement_capacity` now inventories regular files under
a configured destination root, counts pre-existing/unmanaged bytes, and
excludes managed outputs only when their current content still matches the
committed job hash. New reservations account for that observed unmanaged
baseline. The inventory is an explicit snapshot and can become stale after
external file changes. The placement worker supports periodic scans with
`--watch --reconcile-capacity-root <configured-root>` and a configurable
`--inventory-interval-seconds`; no deployed service or timer is configured.
The worker has bounded serial batch and polling modes that discover pending
jobs, retry failed jobs after a delay, and recover stale running jobs. Long-
running encoder and quality processes renew the running timestamp so a healthy
job is not reclaimed as stale. `MediaIndex.publish_optimization_offer` now
joins a published optimization to a viewer-scoped ready offer and playback
grant in one transaction, but only after Jellyfin destination-readback
evidence matches the job's revision, output hash, canonical path, and declared
rendition. `verify_and_publish_optimization_offer` in
`controller/media_catalog_runtime.py` now connects the adapter's readback probe
to this transaction using the persisted job path and hash; it requires the
caller to supply an unpublished offer template and a viewer grant. It does not
request a Jellyfin library scan, so the item must already be indexed.
Repeating the same publication is idempotent; a mismatched readback or
conflicting offer/grant leaves the offer unavailable. Unit tests exercise the
runtime-to-index path with controlled readback evidence. Durable
`OptimizationPolicy` records now have viewer scope and compare-and-swap
revisions. The authenticated optimization-policy API hides operator storage
paths and takes storage roots and capacity from the configured placement storage.
`plan_enabled_optimizations` refreshes the bound viewer catalog, requires a
complete stable snapshot, and selects only current, fresh, ready, grant-backed
H.264 1920×1080 offers. It resolves sources under configured roots, plans a
bounded deterministic MP4 destination, and reserves shared destination
capacity. Policy revision is checked again when each durable job is created.
`controller.media_optimization_worker --batch --plan-policies` plans and
processes one bounded pass; `--watch --plan-policies` repeats at the configured
poll interval. A bounded background discovery pass now walks complete fresh
Jellyfin catalog generations with a durable keyset cursor. It inspects at most
20 items per pass using viewer-scoped `PlaybackInfo`, checks the exact local
path, item identity, media-source ID and one-byte authorized range, then
publishes five-minute grants. Refresh revokes previous item grants before
inspection, so malformed, unavailable, or no-longer-playable sources fail
closed. Unit qualification covers cursor continuation, grant replacement, and
exact media-source binding; provider credentials and live Jellyfin playback
are not configured here. A Jellyfin-offer optimization planner accepts a scoped source
offer and exact grant,
resolves the item beneath configured local roots, and persists both IDs with
the source revision and hash. The index rechecks readiness evidence, path,
revision, and the same active grant at creation, claim, worker heartbeat,
assessment, output publication, and offer publication. Revocation/expiry
denial at claim permanently rejects the job and releases its unused reservation;
denial during work stops the worker and prevents an offer from being published.
Policy-to-client rendition replacement remains unwired. Live readback and
provider playback remain unqualified. Prioritizing
interactive playback, schedule windows, coordinating resources across worker
processes, deploying a reconciliation cadence for capacity inventories, and
source retirement remain open.

Run one batch with:

```sh
python3 -m controller.media_optimization_worker \
  --database "$OZMA_MEDIA_INDEX_PATH" --batch --plan-policies \
  --vmaf "$VMAF_BIN" --model "$VMAF_MODEL"
```

Create or update a viewer-bound policy through
`PUT /api/v1/media/optimization-policies/{policy_id}` with `minimum_savings_fraction`,
`minimum_mean_vmaf`, `max_jobs_per_run`, and `enabled`; the storage roots and
capacity come from the operator's placement-storage configuration. Add
`--watch` to plan and poll continuously; batch size, stale-job cutoff, failed-job
retry delay, and poll interval are configurable. Use `--cancel-job-id ID` to
cancel planned work or request cancellation of a running encode; the worker
stops the active tool at its next heartbeat, removes staged files, and releases
capacity after confirming no published output exists.
The batch decision test uses controlled tool outputs for an accepted candidate,
low savings, a missing audio track, low VMAF, and an already-AV1 source. It also
confirms a second batch does not repeat completed encodes. These stubs qualify
queue and admission behavior; they do not qualify FFmpeg behavior for each
rejection case.
With FFmpeg 6.1.1-3ubuntu5, SVT-AV1 1.7.0, libvmaf 3.0.0 commit
`17a67b238ce0539bdeafdc95961abac64fa16ea8`, and model `vmaf_v0.6.1.json`
(SHA-256 `5950d61fa1f861bd45d8149d80539ed9f3376cfc2495b8f0fa8e9f57cb131ee3`),
a four-second 1920×1080/24 BT.709 `testsrc2` source encoded with H.264 medium
CRF 18 produced an AV1 preset 7 CRF 30 rendition 34.36% smaller at mean VMAF
97.381715. The AAC elementary-stream hash matched after stream copy, and the
capacity ledger committed the published 2,817,368 bytes. That first fixture
had no subtitle tracks or chapters and established the base command path and
candidate profile. The later fixture below adds synthetic subtitle and chapter
retention checks. Household media, browser/Jellyfin direct play, real encoded
batch rejection, recovery of an interrupted encode, and capacity reconciliation
against pre-existing library inventory remain open. Recovery after
qualification is covered separately by the staged-candidate checkpoint.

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

The runtime now has an exact-format converter planner and FFmpeg executor. The
current root checkout pins the SDK submodule at `549db9b`; its upstream
`origin/main` is now `cb78be1` and includes
[`Media IR`](https://github.com/ozmalabs/ozma-sdk/blob/cb78be13565a06178239a2aeb1fd95b9e2354758/spec/prose/profiles/media-ir.md), a draft covering native
media identity, tracks/time, metadata provenance, previews, and visual
bindings. Its prose calls out codec/container, color/HDR, and caption metadata,
but the fetched upstream revision has no media-format or executable-transform
schema, provider adapters, or conformance vectors. This worktree now drafts
those schemas and fixtures in the SDK submodule. Root adapters project probed
formats and transform capabilities to the draft contracts, with SDK
conformance tests validating both shapes. `TransformPlan.to_dict()` now embeds
the SDK capability projection for operations covered by the draft profile and
converts runtime MiB resource values to SDK bytes. Route/API consumers still
need a stable versioned output contract for the complete plan and media format.
The SDK edits remain uncommitted at the old pin. Before claiming portable media
negotiation, review and release the SDK change, advance the root pin, and
qualify the runtime against that revision. Keep the runtime adapter as the
projection layer rather than maintaining a second schema in the runtime
repository.

Reviewing fetched SDK `origin/main` at `86be6a6` against the pinned checkout at
`549db9b` confirms that the draft Media IR and local format/transform schemas
have separate responsibilities. Media IR models source revisions, tracks and
timelines, metadata provenance, previews and icons, and access-bound display
bindings. The local `media-format/1` profile adds revision-bound typed track
facts with known, unknown and conflicting evidence; `media-transform-capability/1`
binds operations to an execution instance, predicates, effects, resources,
latency and verification; `media-transform-plan/1` validates ordered steps
against a target. The root adapter projects probed runtime formats and
capabilities into these drafts. A focused review run on 2026-12-14 passed all
8 SDK media conformance cases and 103 root adapter, format and transform tests.
The format contract now also requires unique track IDs within a source
revision; the schema description, profile prose, and conformance case capture
this semantic rule. The root adapter now also rejects duplicate track IDs
before emitting the profile. A fresh rerun passes all 9 SDK media conformance
cases and 9 root SDK media adapter tests (18 total). The latest SDK Python
media, core, and device conformance rerun passed on 2026-12-14: 9, 158, and 13
tests respectively (180 total; core suite 79.19 seconds).
An additional 2026-12-14 rerun of the same three SDK conformance commands
passed 9 media, 158 core, and 13 device tests (180 total); the core suite took
79.35 seconds. This confirms the current pinned worktree's draft contract
checks; it does not release the schemas or qualify consumers outside this
checkout.
The fetched upstream branch still has no format or executable
transform schema, and Media IR itself describes adapters and analysis
providers as planned. Ozma's current native library also has no general
timebase/timeline, active-capture, or revision-bound preview binding. Keep the
existing pin and describe these contracts as local drafts until the SDK
schemas, conformance vectors, and runtime adapter are reviewed and released
together; do not claim a general Media IR implementation from the current
movie/series catalog and VOD paths.

On 2026-12-13, the media-focused root regression run passed 823 tests across
routing, API governance, media contracts, catalog, index, identity, delivery,
HLS, placement, optimization, and Jellyfin catalog, including durable HLS
session reuse after index reopen and scheduled workflow execution. The slice
also includes standalone subtitle format negotiation, SRT-to-ASS cue
preservation, embedded text selection/burn-in, SDK transform projection, and
the versioned transform-plan output. The SDK media conformance suite now has an explicit
cross-document check that ordered step predicates connect the source through
each transform to the exact target, including direct-path and rejected-chain
cases. SDK qualification on 2026-12-13 passes media conformance (8 tests), core
conformance (157 tests), and device conformance (13 tests); root adapter, graph,
and router tests pass 71 cases.
These validate the draft schema and fixture semantics, not portability across
released SDK consumers. A fresh fetch confirms SDK `origin/main` remains
`86be6a6` while this worktree is pinned at `549db9b`; the SDK changes remain a
draft and the root pin has not moved.
On 2026-12-13, a fresh focused run passed 661 routing, media-contract,
catalog-runtime, and Jellyfin-adapter tests. The run caught and fixed a
time-sensitive SDK projection fixture that stamped its probed color evidence
at a fixed 2026-12-12 timestamp; the runtime correctly rejected that evidence
as stale after its freshness interval. The fixture now uses the current UTC
time. `git diff --check` passes. Hardware and receiver qualification remain
open; a fresh 2026-12-13 check found only 739 MiB and 253 MiB free on the two
NVIDIA devices, so no
hardware encode was attempted.
After expanding the Jellyfin metadata projection, a fresh media/routing
regression run passed 834 tests across the media unit modules, Jellyfin
catalog adapter, API governance, media contracts, and routing suite. This
checks local contracts only; it does not qualify provider credentials,
multi-viewer migration mapping, or deployed receiver behavior.

A fresh 2026-12-13 run of
`python3 -m pytest -q tests/unit/controller/test_media_*.py
tests/unit/controller/test_delivery_offers.py
tests/unit/controller/test_jellyfin_compat.py
tests/unit/controller/test_jellyfin_catalog.py
tests/unit/controller/test_media_contracts.py tests/unit/test_routing`
passed 870 tests. This broader rerun covers the current media controller,
delivery, compatibility facade, catalog, and routing contracts. It remains
local software evidence and does not close live-provider, household-network,
or physical-receiver gates.
After adding the household migration preflight and root audit, the same
media/routing regression slice passed 858 tests on 2026-12-13. This includes
the migration runtime and path-audit fixtures; it remains local evidence and
does not qualify the deployed Jellyfin account, file-system, or receiver
configuration.
The local virtual-output playback sample above confirms H.264 decode and Xvfb
rendering. These checks qualify local software and draft-contract behavior;
provider-backed playback, actual deployed placement, and the full
transform/receiver matrix remain release gates.

After refreshing `origin` on 2026-12-13, `origin/main` still matched the
checkout at `d6e7d653728b6174a34d6c07e556f8682bbe3425`; there was no upstream
delta to merge. A fresh run of
[`qualify_virtual_media_output.sh`](../scripts/qualify_virtual_media_output.sh)
played a generated 640×360 H.264/AAC clip through mpv, Xvfb, and a temporary
PipeWire/PulseAudio virtual sink. The captured frame contained the expected
white region (mean 255/255), and the audio monitor captured a 439.67 Hz tone
(RMS 14,188.2). mpv sought to 8.00 seconds, paused, and resumed to 8.50
seconds; software A/V timing reported p95 6.4 ms and max 10.8 ms. Artifacts:
`/tmp/ozma-av-virtual.zGNuZE`. This confirms local synthetic playback and
controls only; it does not satisfy provider-backed playback or physical
receiver acceptance. The approach remains to preserve local work on the
current upstream baseline, record each boundary of evidence, then close the
deployed Jellyfin and Seerr gates with scoped credentials and observed
provider outcomes.

A fresh run of
[`qualify_native_media_controller_browser.py`](../scripts/qualify_native_media_controller_browser.py)
on 2026-12-13 passed against the controller's real HTTP handlers and Chromium
159.0.8154.6. It exercised authenticated catalog/offer selection, byte-range
MP4 delivery, virtual-output decode through mpv/Xvfb/PipeWire, HLS playback,
track switching, progress, controller restart/resume, and grant revocation.
The MP4 path decoded 640×360 video and 446.03 Hz audio, sought to 30.00 seconds
and resumed at 30.54 seconds; reported software A/V offset was 8.9 ms p95 and
13.5 ms maximum. The HLS path resumed at 2.02 seconds after restart and, after
grant revocation, stopped after 9.41 seconds of buffered continuation. The
script reported 55 successful media API responses out of 66, with expected
authorization denials for revoked access. This uses synthetic catalog, offer,
and media fixtures with production controller handlers; it advances local
native-delivery evidence but does not qualify deployed Jellyfin/Seerr, LAN
performance, or the pinned Jellyfin Media Player client.

The controller/browser qualification was repeated on 2026-12-13. The shipped
Media page again completed authenticated Seerr search and watchlist behavior,
scoped catalog and offer selection, byte-range direct MP4, MP4 playback through
mpv/Xvfb/PipeWire, HLS track changes and restart/resume, progress persistence,
and grant revocation. It sought the MP4 to 30.00 seconds and resumed at 30.50;
the 640×360 decode captured a 446.03 Hz tone with software A/V timing p95
8.9 ms and maximum 13.5 ms. HLS resumed at 2.02 seconds and stopped after
9.41 seconds of buffered continuation when revoked. The run reported 57
successful media API responses out of 68, with expected authorization denials
after revocation. This remains synthetic/local qualification.

A fresh current-worktree run of
[`qualify_native_media_controller_browser.py`](../scripts/qualify_native_media_controller_browser.py)
passed on 2026-12-15 with Chromium 159.0.8154.6. Recovery restored and
rebound the adopted media and artwork roots after hash verification; scoped
metadata edits survived provider rescan. The shipped UI browsed 51 catalog
items, played authenticated direct MP4 ranges, and persisted progress. mpv
captured 640×360 video and 446.03 Hz audio with 9.8 ms p95 / 15.0 ms maximum
software A/V offset. HLS recovered from HTTP 503, connection reset, timeout,
and a 12-second segment stall; it changed audio/subtitle tracks, resumed at
12.15 seconds, and downshifted to 240p under a 32 KiB/s emulated link. The UI
persisted progress, survived controller restart and resumed native playback;
grant revocation stopped later segment reads, and malformed manifests and
corrupted segments closed durable sessions. The run reported 113 successful
media API responses out of 126, with expected denials after revocation. This
freshens synthetic local delivery and browser evidence only; it does not close
provider, real-network throughput, deployed-restart, or physical-receiver
gates.

The standalone virtual-output check was repeated on 2026-12-13 with
[`qualify_virtual_media_output.sh`](../scripts/qualify_virtual_media_output.sh).
mpv rendered the generated 640×360 H.264/AAC clip through Xvfb and a temporary
PipeWire/PulseAudio sink; capture measured a 439.67 Hz audio tone, and seek,
pause, and resume reached 8.00, 8.00, and 8.50 seconds. Software A/V timing
was p95 6.4 ms and max 10.8 ms. Artifacts: `/tmp/ozma-av-virtual.o7ZQO6`.
This reconfirms only synthetic local output and control behavior.

The latest refresh on 2026-12-13 again fetched `origin` and confirmed
`HEAD`=`origin/main` at `d6e7d653728b6174a34d6c07e556f8682bbe3425`;
there is no root commit to merge. The SDK refs are still intentionally
unaltered: checkout `549db9beb5949d2d99e502ddca838de88d7c43fd`, upstream
`86be6a6230b714756cad06b2cd337ea3f339c535`. I reran
[`qualify_virtual_media_output.sh`](../scripts/qualify_virtual_media_output.sh)
and played the generated A/V sample through mpv to Xvfb and the virtual
PipeWire/PulseAudio sink. The output captured a 640×360 frame with the white
test region at mean 255/255 and a 439.67 Hz tone (RMS 14,188.2); seek, pause,
and resume reached 8.00, 8.00, and 8.50 seconds. Software A/V timing across
59 samples was p95 6.4 ms and max 10.8 ms. Artifacts:
`/tmp/ozma-av-virtual.hZJ5er`. This refreshes the local virtual-output
evidence only; provider-backed playback, the full pinned-client operation
matrix, and physical receiver acceptance remain open. Continue from the
current upstream baseline, preserve the local worktree, and prioritize scoped
provider credentials and an observed end-to-end provider playback before
claiming the delegated fulfilment gate.

A fresh fetch on 2026-12-15 again confirms root `HEAD` and `origin/main` at
`d6e7d653728b6174a34d6c07e556f8682bbe3425`, with no root commit to merge. The
SDK worktree remains pinned at `549db9beb5949d2d99e502ddca838de88d7c43fd`,
while fetched `sdk` `origin/main` is now `cb78be13565a06178239a2aeb1fd95b9e2354758`.
That upstream adds the proposed Ozma Data Services contract and roadmap. Its
scoped `ResourceRef`, provider `Binding`, consistency `Point`, subject-bound
`Relationship`, and lease/renew/close model reinforce the existing media
approach: keep media work, source revision, provider binding, grants, and
playback session as distinct identities and authorities, and require explicit
evidence at each transition. The proposal does not define media codecs,
container/color negotiation, or executable transforms and is not a released
compatibility contract. Keep the pin unchanged until a crosswalk and consumer
qualification exist. The root worktree remains modified and is preserved.

For the requested real-media virtual-output check, I played the bundled
`controller/static/demo_tracks/classical_grieg_morning.flac` track through
mpv into the existing PipeWire/PulseAudio `media_virtual` null sink. The sink
monitor captured 10.24 seconds of stereo PCM at 48 kHz with RMS 878.8 and
689,284 samples above the activity threshold. The raw monitor capture is at
`/tmp/ozma-media-playback.o25vqk/audio.raw`. This confirms real bundled audio
reached a virtual output in this run; it does not qualify controller delivery,
video output, A/V synchronization, or a physical receiver. The latest
credential probe still found the Jellyfin/Seerr keys and viewer/principal
mappings unset, and `/dev/dvb` remains unavailable. The focused Seerr and
pending-watch suites now pass 32 tests after adding malformed request-list,
media-status, and request-status cases for an ambiguous POST readback;
compilation and `git diff --check` also pass. Keep the provider-backed and
physical receiver gates open until their named external environments can be
exercised.

A read-only provider recheck on 2026-12-14 returned HTTP 200 from Jellyfin's
public system-info route, HTTP 401 from `/Users/Me`, and HTTP 200 from Seerr's
public status route. At that earlier point, this probe did not load the later
mode-600 qualification fixture or send Jellyfin's MediaBrowser authorization
header; it therefore did not establish invalid credentials or missing
principal mappings. The subsequent scoped checks and named-client playback
are recorded later in this document. The local Jellyfin/Seerr ports are
listening; Ozma's configured compatibility backend at `127.0.0.1:18765` is
closed while the Jellyfin Media Player proxy at `127.0.0.1:18767` is
listening. GPU free memory is 739 MiB on the GTX 1660 SUPER and 245 MiB on the
RTX 3090, and `/dev/dvb` is absent. Keep the provider, GPU, and client backend
gates open. Live TV comes from the existing streamed service, so tuner, EPG,
and DVR qualification are outside this release gate. Do not infer readiness
from public endpoint health.

The following one-frame probe and package attempt used FFmpeg's default CUDA
ordering, which selected the RTX 3090 instead of the 1660 SUPER. They explain
the earlier failure reports and are superseded for the synthetic HLS profile
by the successful qualification at the top of this plan.

A fresh 2026-12-14 one-frame `h264_nvenc -gpu 0` probe failed during CUDA
context creation with `CUDA_ERROR_OUT_OF_MEMORY`; the 1660 SUPER reported
737 MiB free. No output frame was produced.

After the operator authorized stopping NeMo Speech and `wyoming-faster-whisper`
on the 1660 SUPER, the NeMo systemd service was stopped and the Whisper
container exited after its 20-second graceful-stop timeout. Free memory rose to
5,183 MiB, while the Frigate and FFmpeg workloads remained running. The first
real HLS VOD package attempt then failed segment-duration validation; its
NVENC encode had succeeded, but the GOP was not bounded. The follow-up
qualification fixed the GOP and is recorded above.

On 2026-12-14, the shipped Media UI was updated to stop HLS playback and
close its durable HLS session after a fatal HLS error or an explicit HTTP
401/403/404 response. It retains retries for transient transport failures and
reports when server-side session cleanup fails. The production UI build and
`qualify_native_media_controller_browser.py` passed. Chromium 159 reproduced
grant revocation with 9.49 seconds buffered, stopped after 7.61 seconds of
observed continuation, and verified that the failed session was removed from
the durable index. The run also passed direct MP4 seek/resume, virtual-output
A/V capture (446.03 Hz, p95 A/V offset 11.0 ms, maximum 15.0 ms), HLS track
switching, native subtitle rendering, controller restart/resume, and segment
denial after revocation; it recorded 92 successful media API responses out of
103, with the expected authorization denials. This closes local session
cleanup evidence for the explicit denied-response case. The observed buffered
continuation remains client/profile-specific and does not qualify live
provider playback, household LAN performance, or a physical receiver.

The 2026-12-14 follow-up set Hls.js buffering to a two-second target,
three-second maximum, 256 KiB byte cap, and zero back-buffer. The production
UI build and integrated controller/browser qualifier passed. An early
revocation run reported 9.49 seconds buffered and 7.33 seconds of continuation
before the next segment was denied and the durable session was removed. That
measurement used the furthest buffered range and was later superseded by the
playhead-contiguous measurement described above. After adding a second native
asset's identity review, the integrated run recorded 100 successful media API
responses out of 112. A follow-up full run with 100,000 synthetic catalog rows
also passed; the tail search took 45.1 ms at the API and 49.6 ms to appear, and
the run recorded 98 successful media API responses out of 111. Direct MP4
seek/resume, HLS track changes, restart/resume, native subtitle rendering,
virtual-output playback, and both native identity reviews passed. This
qualifies the exercised synthetic HLS profile and catalog size on Chromium 159
only; it does not establish representative database load, household network,
provider, or physical receiver behavior.

The 2026-12-14 browser failure follow-up injected one HTTP 503, aborted the
next 360p segment with a connection reset, then simulated a timeout on the next
240p segment. Hls.js retried the 503 segment and received HTTP 200; it recovered
the reset segment at 240p and retried the timed-out segment successfully.
Playback advanced past 5.5 seconds with the durable session active. The
integrated run passed with one 503, two aborted requests, and 101 successful
media API responses out of 114, including the expected grant-revocation
denial. That run exercised immediate transient network errors; longer stalls
and demux failures are covered by the follow-up run below. Other hardware
decoder profiles remain open.

The 2026-12-14 integrated browser rerun passed after making malformed-manifest
interception race-safe, adding a 12-second segment stall, and corrupting
transport-stream segments. Hls.js received the delayed 240p segment after
12.11 seconds, resumed playback past 7.5 seconds, and kept the durable session
active; the following track switch resumed at 12.15 seconds. The same run
recovered from injected HTTP 503, connection reset, and request timeout on
adjacent segments, switched down to 240p under an emulated 32 KiB/s link, and
rendered the embedded `mov_text` subtitle. Three invalid 200-response MPEG-TS
segments triggered fatal `fragParsingError`; the UI stopped playback and
removed the durable session. A malformed replacement HLS master raised
`manifestParsingError` and cleanup removed both the failed replacement session
and prior session awaiting track handoff. Revocation stopped HLS delivery after
3.34 seconds of playhead-contiguous buffered continuation (5.51 seconds
initially buffered). Direct MP4 playback sought to 30.00 seconds and resumed
at 30.50 seconds; virtual-output capture measured a 446.03 Hz tone and software
A/V offset p95 8.9 ms, maximum 13.5 ms. The run recorded 114 successful media
API responses out of 127, including expected denials after grant revocation.
It exercised 51 synthetic catalog items and local production controller
handlers in Chromium 159; it does not qualify other hardware decoder
profiles, real codec incompatibility, stalls longer than 12 seconds, real
network impairment, representative large-library load, live provider delivery,
household LAN performance, or physical receivers. The qualifier arms the
manifest route before requesting the track change and identifies the new
session from its master path, avoiding a race with the browser's immediate
playlist fetch.

A fresh 2026-12-14 integrated rerun passed after the track-discovery route was
changed to recheck its exact grant after probing. The deterministic
revoke-during-probe API regression returned HTTP 404; the browser qualification
also passed direct MP4 seek/byte-range playback, HLS adaptive downshift and
recovery from HTTP 503, connection reset, timeout, and a 12-second segment
stall, subtitle rendering, controller restart/resume at 17.36 seconds,
malformed-manifest and demux-error cleanup, and later segment denial after
grant revocation. Chromium decoded the HLS rendition at 426×240; subtitle
rendering changed 3,441 caption-region pixels and persisted 3,017 ms. mpv
played authenticated controller content through Xvfb and the virtual sink
(446.03 Hz; A/V p95 8.9 ms, maximum 13.5 ms). The run recorded 114 successful
media API responses out of 127, including expected authorization failures.
This remains synthetic local integration evidence, not live-provider,
household-network, or physical-receiver qualification.

A separate 2026-12-14 full integrated run set
`OZMA_BROWSER_CATALOG_ITEMS=100000`. Chromium browsed the 100,000-row scope,
loaded the next cursor page, and found the last item with a 44.9 ms API search
and 49.6 ms visible result. The identity-review scenario deliberately gave
`Browse Item 050000` the same TMDB ID being reviewed; the UI showed three exact
candidates, opened that catalog row for inspection, then corrected the native
asset to a different ID. Readback verified the remaining provider and browse
candidates, the native work identity, and the rekeyed offer. Direct playback,
the 12-second segment stall, transient HLS recovery, malformed-manifest and
demux-failure cleanup, controller restart/resume, and grant revocation also
passed; 114 media API responses succeeded out of 128. This single synthetic
run qualifies identity review alongside browse/search at 100,000 rows, not
representative provider data, sustained concurrent load, a latency
distribution, household LAN behavior, or receiver compatibility.

On 2026-12-14, [`qualify_nvdec_virtual_output.sh`](../scripts/qualify_nvdec_virtual_output.sh)
played a generated 640×360 H.264 Constrained Baseline/AAC clip through mpv
0.37.0, NVDEC on the GTX 1660 SUPER, and an Xvfb GPU output. The log confirmed
hardware decoding with `cuda[nv12]` frames and the NVIDIA renderer. An mpv IPC
screenshot verified the 640×360 test frame and its white region (mean 255/255);
the virtual audio monitor measured 439.67 Hz (RMS 8,479.1). Playback sought
to 8.00 seconds, paused at 8.00, and resumed at 8.53; 51 A/V sync samples
measured p95 5.7 ms and maximum 9.7 ms. Artifacts:
`/tmp/ozma-nvdec-output.kIeB7x`. This qualifies one synthetic H.264 decoder
profile and virtual output only. An X11 `nvdec-copy` attempt fell back after
CUDA context allocation failed with `CUDA_ERROR_OUT_OF_MEMORY`; NVENC, other
decoder profiles, capacity, and a physical receiver remain open.

A second run of the same qualifier with
`OZMA_NVDEC_PROFILE=hevc-main10` verified the generated input as HEVC Main 10,
`yuv420p10le`, then logged NVDEC frames as `cuda[p010]` on the GTX 1660 SUPER.
The virtual display captured the 640×360 test region (mean 255/255); audio
measured 439.67 Hz (RMS 8,479.1). Seek/pause/resume reached 8.00/8.00/8.50
seconds and 51 A/V sync samples measured p95 6.4 ms, maximum 10.8 ms. Artifacts:
`/tmp/ozma-nvdec-output.NGGmbo`. This adds one 10-bit decode profile; it does
not verify HDR color accuracy, FFmpeg transform execution, encoder support,
real media coverage, capacity, or receiver compatibility.
A third profile extended the same repeatable qualifier with
`OZMA_NVDEC_PROFILE=vp9-profile0`. FFprobe confirmed VP9 Profile 0 and
`yuv420p`; mpv logged NVDEC hardware decode to `cuda[nv12]` on the GTX 1660
SUPER. The virtual 640×360 test region measured 255.0/255 and audio measured
439.67 Hz at RMS 8,479.1. Seek/pause/resume reached 8.00/8.00/8.50 seconds;
51 A/V samples measured 6.4 ms p95 and 10.8 ms maximum. Artifact:
`/tmp/ozma-nvdec-output.clmOlZ`. The qualifier now checks the decoder surface
format while accepting mpv's reported CUDA device ordinal. This expands only
the synthetic decoder profile matrix; real-media coverage, decode capacity,
HDR accuracy, and receiver compatibility remain open.

A fourth run added 10-bit VP9 Profile 2 with
`OZMA_NVDEC_PROFILE=vp9-profile2`. FFprobe confirmed Profile 2 and
`yuv420p10le`; mpv logged NVDEC surfaces as `cuda[p010]`, with the GTX 1660
SUPER renderer. The test region measured 255.0/255, virtual audio measured
439.67 Hz at RMS 8,479.1, and seek/pause/resume reached 8.00/8.00/8.50
seconds. Fifty-one A/V samples measured 7.1 ms p95 and 12.0 ms maximum.
Artifact: `/tmp/ozma-nvdec-output.cfcDFw`. This expands the synthetic 10-bit
decode matrix; it does not qualify HDR color accuracy, real media, capacity,
or a receiver.

A five-minute concurrent NVENC measurement used a hash-recorded 1280×720
H.264 Constrained Baseline source. Two simultaneous H.264 NVENC processes
encoded 1280×720 and 854×480 renditions with FFmpeg GPU 0 under
`CUDA_DEVICE_ORDER=PCI_BUS_ID`. `nvidia-smi` observed both PIDs on the GTX
1660 SUPER UUID in 42 samples while NeMo stayed active. FFmpeg reported 8.76×
and 12.0× real time; both completed in 34.68 seconds. GPU temperature peaked
at 58 °C. The source was removed after capture, and the mode-600 report is at
`/home/matt/.config/ozma/media-qualification/evidence/nvenc-concurrency-2026-12-14/five-minute-concurrent-report.json`.
This bounded synthetic workload does not establish long-duration thermal
stability, production source decode load, or service-level capacity under
concurrent playback.

The real-source decode path also passed on the same GPU. A fresh W3C Sintel
trailer download matched the previously recorded 4,372,373-byte SHA-256 and
probed as H.264 High 8-bit at 854×480 with 48 kHz stereo AAC. mpv logged NVDEC
`cuda[nv12]` surfaces and the GTX 1660 SUPER renderer. It advanced, sought to
8.00 seconds, paused, and resumed to 8.50 seconds; virtual audio RMS was
3,427.3, and 51 A/V samples measured 22.5 ms p95 / 34.2 ms maximum. The
protected report, frame, log, and audio capture are under
`/home/matt/.config/ozma/media-qualification/evidence/real-media-nvdec-2026-12-14/`.
The downloaded media and temporary playback directory were removed. This
qualifies one real H.264/AAC local decode path; it does not qualify a provider,
broader source coverage, sustained decode capacity, LAN, or a physical
receiver.

A fresh 2026-12-15 real-source transcode used the same verified Sintel trailer
as a 22-second H.264/AAC encode. FFmpeg diagnostics confirmed CUDA H.264
decode and `h264_nvenc` encode on CUDA device 0; while that PID ran,
`nvidia-smi` attributed it to the GTX 1660 SUPER UUID
`GPU-e88e2536-789f-8b56-b2c0-db9e1197497b`. The code's
`CUDA_DEVICE_ORDER=PCI_BUS_ID` setting matched index 0 to `nvidia-smi` GPU 0.
FFprobe verified the output streams, and mpv played the transcoded result to
Xvfb and a temporary virtual audio sink. Seek, pause, resume, active audio
(RMS 3,235.04), and unchanged system default sink passed. Source and output
were deleted after playback. This qualifies one real-source CUDA decode/NVENC
transcode and virtual-output path; it does not establish other source profiles,
concurrent service capacity, provider delivery, or a physical receiver. The
reproducible check is
[`qualify_real_source_nvenc_virtual_output.py`](../scripts/qualify_real_source_nvenc_virtual_output.py);
protected report, FFmpeg log, and decoded frame are under
`/home/matt/.config/ozma/media-qualification/evidence/real-source-nvenc-virtual-output-2026-12-15/`.

A final 2026-12-15 repeat refreshed the protected report and frame. FFprobe
verified the 22.016-second, 6,070,593-byte H.264/AAC output. mpv played it
through Xvfb and a temporary virtual sink; 58 A/V samples measured 8.9 ms p95
and 13.5 ms maximum, and seek/pause/resume read back 5.00/5.00/5.50 seconds.
Virtual audio RMS was 3,235.04. `nvidia-smi` attributed FFmpeg to the GTX
1660 SUPER UUID, NeMo remained active on that GPU, Whisper remained off, and
the system default audio sink was unchanged. The mode-600 report and decoded
frame are in the evidence directory above. This confirms explicit GPU mapping
on one real source with NeMo running; it remains a single short-source
qualification, not capacity or provider-delivery evidence.

A further repeat completed after hardening the qualifier's CLI and mpv startup
checks. The script now handles `--help` without starting hardware work and
reports mpv's captured stderr if its IPC socket fails to appear. The repeat
again verified the 4,372,373-byte pinned Sintel source, CUDA decode and
`h264_nvenc` output on GPU 0; `nvidia-smi` attributed FFmpeg to the GTX 1660
SUPER UUID. FFprobe read the 22.016-second, 6,070,593-byte H.264/AAC output.
mpv decoded a frame and played through the temporary virtual sink, captured
1,769,472 audio bytes at RMS 3,206.35, and reported 59 A/V samples with 9.9 ms
p95 and 15.0 ms maximum. Playback readback showed start at 4.83 seconds, seek
and pause at 5.00 seconds, then resume at 5.50 seconds. The default sink was
unchanged; NeMo remained on the 1660 SUPER and no Whisper process was running.
Temporary source/output files and the virtual sink were removed. Updated
protected evidence is in the same evidence directory above. This repeat
confirms the one-source GPU mapping and virtual playback path while NeMo is
active; it does not establish transcode capacity or provider delivery.

A further 2026-12-15 run now stores mpv's control and A/V-sync results in the
protected JSON report rather than only printing them. It again matched the
pinned Sintel SHA-256, used CUDA decode and `h264_nvenc` on the GTX 1660 SUPER
UUID, and probed a 22.016-second H.264/AAC output. mpv advanced from 4.62 s,
sought and paused at 5.00 s, resumed at 5.50 s, and measured 56 A/V samples
with 8.9 ms p95 and 13.5 ms maximum. Virtual audio RMS was 3,194.46; the
default sink remained unchanged. NeMo stayed active and Whisper stayed
inactive. The script removed the temporary source, output, and virtual sink;
the mode-600 report now contains the sync/control strings and GPU UUID.

A fresh repeat of the real-source NVDEC/NVENC virtual-output qualifier ran
with NeMo active on the GTX 1660 SUPER and Whisper absent. The 4,372,373-byte
Sintel source matched SHA-256
`b670602fa00934ca27c4351bb0efe7ea7a07fae57284e44226025eeed7c51254`.
FFmpeg used CUDA decode and `h264_nvenc` on PCI-ordered GPU 0; `nvidia-smi`
attributed its PID to GTX 1660 SUPER UUID
`GPU-e88e2536-789f-8b56-b2c0-db9e1197497b`. FFprobe verified a 22.016-second,
6,070,593-byte H.264/AAC output. mpv captured a decoded frame and virtual
audio (RMS 3,219.26), measured 58 A/V samples (8.9 ms p95, 13.5 ms maximum),
and confirmed start/seek/pause/resume at 4.71/5.00/5.00/5.50 seconds. The
system default sink was unchanged; the temporary source, output, and virtual
sink were removed. The mode-600 report and frame were refreshed in the
protected evidence directory above. This remains one real-source local
qualification, not provider delivery, sustained capacity, or physical-receiver
evidence.

The bundled audio collection was also checked with
[`qualify_bundled_audio_virtual_output.sh`](../scripts/qualify_bundled_audio_virtual_output.sh).
FFprobe confirmed four 25-second FLAC files at 48 kHz/24-bit: three stereo
and one 4.0; none carries embedded title tags. mpv played the first four
seconds of each to a PipeWire/PulseAudio virtual sink. The captured stereo
PCM had RMS values 3,465.9, 782.9, 6,446.6, and 6,654.5, all above the
non-silence threshold. A fresh rerun on 2026-12-14 again passed, with RMS
3,465.9, 782.9, 6,446.6, and 6,654.5, peaks 29,175, 3,227, 29,138, and
32,768, and artifacts at `/tmp/ozma-bundled-audio.1Oc04U`. The 4.0 FLAC
produced a stereo sink capture; channel-by-channel routing was not measured.
This is bundled audio and local output evidence, not catalog metadata
enrichment, correct 4.0-to-stereo channel mapping, provider delivery, or
receiver qualification; inspect real movie and series metadata through the
scoped provider library when that source is configured.

Do not treat “aperture” as one interchangeable scope: the media planner may
select a local or end-to-end subgraph, while SDK Control's limiting aperture
governs admitted perception, disclosure, authority, execution and guarantees.
All plans and cached results remain constrained by the latter.

The existing [shared media library fixture](../sdk/conformance/golden/shared-media-library.json)
is a direct acceptance seed for the two-centre scenario. It now records a
readback-verified 720p cache entry and content hash, a declared capacity and
usage snapshot, viewer cache/offline grants, a 780 ms first-frame observation,
a 300-second activation observation, reader-protected eviction, and a 420 ms
same-edition rendition handoff. SDK conformance checks validate the file
readback, capacity arithmetic, grant scope and expiry, timing observations,
and handoff rejection cases for stale seek generation, wrong session, inactive
grants, mismatched position, missing required tracks, wrong edition, and
excessive interruption.

A root controller qualification now consumes the same fixture payload and
exercises the actual placement index, staged copy, SHA/path readback, viewer
grant publication, capacity ledger, first-byte read, and eviction. An open
reader blocks eviction; after handoff, eviction removes the cache file,
withdraws the offer, and releases committed capacity. The SDK shared-playback
conformance suite passes 2 tests, and the root placement fixture test passes.
These remain synthetic local results: the first-byte sample is not a measured
video first frame, and no inter-centre wake, LAN handoff, or receiver result is
claimed. The [object-storage profile](../sdk/spec/prose/profiles/object-storage.md)
defines cache, activation, and rendition-handoff behavior; the
[media-continuity profile](../sdk/spec/prose/profiles/media-continuity.md)
supplies sequence, viewer-progress, and live-TV semantics that this plan must
preserve.

The synthetic same-edition virtual-output qualifier now also passes the
fixture's 500 ms interruption bound. With generated one-second GOP renditions,
mpv loaded and aligned the 2160p target at a 3.0 s presentation position and
resumed advancing playback in 374.89 ms. Both decoded virtual-display captures
contained image detail (luma deviation 74.76 at 720p and 74.79 at 2160p), the
target output reported 2160p, and the virtual audio capture measured 470 Hz
with RMS 2,258.9. This is local synthetic qualification only; it does not
measure an inter-centre wake, deployed transfer, provider activation, or a
physical receiver. The reproducible qualifier is
[`scripts/qualify_shared_media_rendition_handoff.py`](../scripts/qualify_shared_media_rendition_handoff.py).
A fresh 2026-12-14 rerun aligned the same-edition 2160p rendition at the
3.0-second position and resumed advancing playback in 357.83 ms. Startup was
601.85 ms for the 720p rendition; the 2160p frame retained image detail
(luma deviation 74.79), and virtual audio measured 470 Hz at RMS 2,258.9.
Artifacts are in `/tmp/ozma-shared-handoff.2helld73`. The measured
synthetic interruption remains under 500 ms; deployed centre activation and
LAN/physical receiver qualification are still open. A second fresh run passed
with a 610.41 ms 720p startup and 358.60 ms total handoff at the 3.0-second
position; the 2160p rendition loaded and aligned in 203.21/203.92 ms, resumed
advancing after 154.68 ms, and reported 2160p output. Both frame captures
retained image detail (luma deviation 74.76/74.79), and the virtual audio
monitor measured 414 Hz at RMS 1,817.89. Artifacts are in
`/tmp/ozma-shared-handoff.z5vyvmwf`. The qualifier targets its named virtual
sink directly and leaves the system default sink unchanged. This remains
synthetic local playback; deployed activation, network transfer, cache
residency, and physical receiver qualification are open.

On 2026-12-13, `scripts/qualify_virtual_media_output.sh` was run again. It
played a generated 15-second H.264/AAC clip through mpv to an Xvfb video output
and a PipeWire/PulseAudio null sink, captured the expected 640×360 video
region (mean 255/255), and measured 439.67 Hz from the virtual audio monitor
(RMS 14,188.2). Playback controls sought to 8.0 seconds, paused, then resumed
at 8.5 seconds; 60 A/V sync samples measured 5.2 ms p95 and 12.0 ms maximum.
This confirms local synthetic decode, virtual output, seek/resume, and timing
for this run. The capture artifacts are in `/tmp/ozma-av-virtual.STLOwz`;
provider delivery and physical receiver behavior remain unqualified.

On 2026-12-14, `scripts/qualify_bundled_audio_virtual_output.sh` played all
four bundled FLAC tracks through mpv into a temporary PipeWire/PulseAudio
virtual sink. The tracks were 48 kHz, 24-bit FLAC with three stereo files and
one 4.0 file; captured stereo PCM was active for every track (RMS 3,465.9,
782.9, 6,446.6, and 6,654.5 respectively). Probe and capture artifacts are
in `/tmp/ozma-bundled-audio.C9Xu6I`. This demonstrates local audio playback to
a virtual output for these bundled files; it does not qualify a physical
receiver or provider-backed playback.

On 2026-12-14, the scoped Jellyfin compatibility facade gained a negotiated
HLS path for clients that advertise HLS with H.264/AAC. Direct play remains
preferred when the client's profile matches. HLS packaging uses the existing
durable grant-bound session index, private package root, and configured video
encoder; playlist and segment URLs carry a scoped ticket that is checked
against the active playback session and grant, and stopping playback reclaims
the package. A compatibility integration test covers negotiation, scoped
playlist/segment delivery, stop cleanup, and routing the configured
`h264_nvenc` profile to GPU 0. This mocked routing evidence is supplemented
by the actual synthetic encode, package verification, and virtual-output
playback recorded above. Live TV is sourced from the existing streamed service;
tuner, EPG, and DVR qualification are deferred and are not release gates for
this profile.

A second 2026-12-14 request probe used Seerr's admin API to submit Sintel as
the linked test user, explicitly selecting Radarr's HD-720p profile and the
dedicated qualification root. Seerr approved the request and Radarr accepted
the movie into that isolated root; Radarr selected a 720p Usenet release and
queued it in SABnzbd. SABnzbd was globally paused before the probe, with 166
unrelated entries. Its per-item `resume` endpoint unexpectedly cleared the
global pause, so `pause` was immediately applied to restore the original
paused state. The test request, Radarr movie, queue entry, and Radarr root
registration were then deleted; Seerr returned 404, the queue returned to 166
entries, and SABnzbd remained paused at zero transfer speed. The qualification
library directory remains empty for its Jellyfin configuration. This proves
Seerr-to-Radarr acceptance and per-request profile/root selection, but not
download completion or import. The brief global resume started unrelated
queue traffic; its transient partial-transfer effect is not established by
the available before/after evidence, so do not count the acquisition gate as
passed. Keep acquisition qualification isolated from a globally paused
download client unless its per-item resume semantics have been verified.

On 2026-12-14, a dedicated non-admin Jellyfin viewer and linked Seerr test
account were created for live qualification. Jellyfin access was restricted
to the dedicated qualification library, with remote access and content
downloads disabled. The Seerr account authenticated and created a pending
request for the W3C Sintel trailer (TMDB 45745); no approval or Radarr
acquisition was triggered. The viewer-scoped Ozma catalog adapter completed a
full sync with one item after the item's missing title metadata was repaired.
Viewer-scoped `PlaybackInfo` reported direct play, direct stream, and
transcoding support. Jellyfin then delivered the 4,372,373-byte MP4 over its
authenticated video stream endpoint (SHA-256
`b670602fa00934ca27c4351bb0efe7ea7a07fae57284e44226025eeed7c51254`). mpv
played it through a PipeWire virtual audio sink; a 16-second monitor capture
contained active audio (RMS 5,216.4). The Seerr request and Jellyfin item were
deleted after qualification, and both APIs returned 404 on readback; the
download, temporary playback copy, NFO, and attribution file were removed.
The final catalog reconciliation marked the deleted item stale. The named
test accounts and their scoped configuration remain available for repeat
qualification, with secrets kept in a mode-600 local configuration file. This
closes the deployed credential, catalog, request,
Jellyfin stream, and virtual audio-output checks for this sample. It does not
qualify the production client matrix, household network, physical receiver,
or full provider-backed request-to-acquisition workflow.

A later 2026-12-14 qualification superseded the no-acquisition result above.
Using the protected test credentials, an exact Sintel (TMDB 45745) Seerr
request was accepted with Radarr's HD-720p profile and imported into the
dedicated qualification library as a 681,285,280-byte movie. Jellyfin reports
container paths under `/media`, while the host stores this library under
`/bulk/media`; `OZMA_JELLYFIN_PATH_MAPPINGS={"/media":"/bulk/media"}` now
maps that prefix explicitly. The resolver still requires a real file beneath
the separately configured `/bulk/media/ozma-qualification` source root. A
viewer-scoped full sync followed by bounded offer discovery produced one
ready H.264 offer at 1280×544 after exact Jellyfin item/source readback and
authorized byte-range verification. This qualifies the bounded
Seerr-to-Radarr download/import-to-Jellyfin discovery path for this test title;
the full feature was not played as part of this follow-up. The NVENC GPU
selection path was also exercised with a temporary 1280×720 H.264 encode:
`CUDA_DEVICE_ORDER=PCI_BUS_ID` and GPU index 0 produced an ffmpeg process
reported by `nvidia-smi` on the GTX 1660 Super UUID, and `ffprobe` verified the
output. Nemo's service now selects that same GPU by UUID and was restarted;
Whisper remains stopped.

Cleanup then removed the exact active test request, Radarr record and movie
file, and Jellyfin item. A current paginated Seerr audit found only the
qualification user's canceled status-4 history row for Sintel; the adapter
treats it as inactive and there is no active matching request. The host
qualification source root is currently empty. At cleanup time Radarr returned
zero matching movies and Jellyfin returned 404 for the item. The final
viewer-scoped full sync
received zero items and marked the removed catalog item stale; its temporary
playback grant was revoked. At that point the latest credential check appeared
to show that Jellyfin authentication needed repair; the check used the wrong
header and that conclusion was corrected below. The named test accounts and
path mapping remain in the mode-600 local credentials fixture.

A later recheck on 2026-12-14 initially repeated the incorrect raw-token
probe. A corrected check used Jellyfin's MediaBrowser authorization scheme:
the configured admin token read `/Users` (HTTP 200), the configured viewer
token read `/Users/Me` (HTTP 200) and matched the intended account, and Seerr's
API key read its status endpoint (HTTP 200). A password login with the same
scheme returned HTTP 200 and the same viewer ID. The viewer token was refreshed
in the private mode-600 fixture. The production `JellyfinCatalogAdapter` then
completed a full viewer-scoped sync with zero items; the viewer policy confirms
content downloads are disabled. Rootless Podman inspection located the live
Jellyfin container and its `/bulk/media` and private configuration mounts. The
earlier raw-token failures are superseded; Jellyfin admin and viewer access are
currently available to the protected fixture. Do not place credentials in
this document.

With those credentials restored, a fresh deployed playback check downloaded
the 4,372,373-byte W3C Sintel trailer (TMDB 45745), retained attribution, and
placed it only in the viewer's dedicated qualification library. Jellyfin
indexed exactly that source path for the viewer. PlaybackInfo returned one
direct-play/direct-stream source; the authenticated Jellyfin stream endpoint
returned 4,372,373 bytes with a SHA-256 identical to the imported file. mpv
0.37.0 played the stream copy through an Xvfb display and the PipeWire
`media_virtual` sink for 10 seconds. A virtual frame capture had central luma
variance 230.8; 9.22 seconds of captured virtual audio had RMS 3,183.9. Seerr
readback confirmed the qualification account is linked to the Jellyfin viewer;
a paginated request audit found one historical canceled Sintel row and no
active Sintel request. Cleanup removed the media, NFO, attribution file, and
temporary stream copy. Jellyfin rescan readback found the exact item absent,
the qualification root was empty, and the credential fixture remained mode
600. This refreshes scoped live catalog, stream, and virtual-output evidence;
it does not prove playback of the earlier Radarr-imported full feature in
Jellyfin Media Player, LAN receiver selection, continuation authority, or
physical receiver behavior.

The same indexed trailer then passed a visible play/seek/pause/resume/stop
check in Jellyfin Media Player 1.12.0 against the live Jellyfin `queen`
12.0.0 server. The qualifier now accepts both 32-character hexadecimal and
dashed UUID item identities; the deployed server uses the former. PlaybackInfo
selected its direct source, and the client used its `Html Video Player`
backend. It advanced, sought to 8.44 seconds, paused at 8.59, resumed to 9.55,
and stopped with zero active sessions for the item. The client audio stream was
moved to `media_virtual` without changing the system's default sink; a
2.73-second monitor capture measured RMS 1,110.3. The per-client login token
was logged out and readback returned HTTP 401 for that revoked token; the
separate mode-600 viewer credential remains valid. This qualifies the pinned
client's HTML playback route for this direct-play trailer. The live client's
packaged extension URL initially failed to load the MPV plugin. A later
qualification served the installed extension over loopback, then confirmed
native MPV playback, first-frame timing, independent A/V drift, and session
cleanup on a separate scoped-viewer sample. At that point the imported full
feature remained unqualified in JMP; a later native-MPV retry passed under the
loopback extension workaround, as recorded below.

The subsequent full-feature JMP attempt used the staged qualification movie
(Radarr ID 2053; 681,285,280-byte H.264/MKV) and its indexed Jellyfin item.
JMP showed “Unable to find a valid media source to play”; no player started,
the virtual audio capture was silent, and Jellyfin reported zero active
sessions for the item. This is a failed client playback attempt, not a
provider direct-play failure: the viewer's earlier PlaybackInfo and ranged
stream checks for this item had succeeded. Cleanup deleted Radarr movie 2053
and file 1719, then deleted the stale Jellyfin item with file deletion
disabled after confirming its exact path. Radarr returned 404 for both IDs,
Jellyfin returned no item or search result, the qualification root is empty,
and no active playback session remains. SABnzbd was left untouched: it
remains paused with 169 slots, including the existing Sintel queue slot at
138.39 MB remaining. The protected qualification credentials remain in the
mode-600 local fixture. Screenshot: `/tmp/ozma-jmp-sintel-feature-native-frame.png`.
Review of `jellyfinmediaplayer.log` found no MPV `playing url` or stream-open
event for this attempt, so decoding did not begin. The log also contains
duplicate top-level plugin-script declaration errors near the Play attempt;
their relationship to the source rejection is unknown. The next JMP
qualification should capture its PlaybackInfo response and client source
selection state before attributing a failure to the server or decoder.
`qualify_jellyfin_media_player_playback.py` now enables CDP network
observation and reports only the PlaybackInfo status, source count, container,
codec names, and playback-mode flags; it omits stream URLs, tickets, and paths.
If no player starts, it also records whether the visible no-source message was
shown. Fresh trailer and full-feature attempts exercised the diagnostic hook.
A later manual idle-player probe exposed a null-position crash in the
qualifier; it now requires an active media source and playback session before
checking position and clears an idle local-player selection during cleanup.
That guard passed Python compilation, but has not been re-run against a
no-source client state.

The fresh trailer playback attempt then exited without starting a player:
CDP observed no client PlaybackInfo request, the visible no-source message was
present, the virtual audio capture was silent, and cleanup reported zero active
Jellyfin sessions. The protected fixture already held a dedicated Jellyfin
viewer and Seerr API credentials. Seerr status returned HTTP 200; Jellyfin
viewer identity and the exact indexed Sintel trailer returned HTTP 200 using
the MediaBrowser authorization scheme. The single 4,372,373-byte trailer was
staged under the isolated qualification root. After the failed play attempt,
the exact Jellyfin item was deleted with the admin credential and the media,
NFO, and attribution sidecars were removed. Final readback found zero Sintel
items, zero active sessions, and an empty qualification root. The private
credentials fixture remains mode 600. This confirms test-account access and
staging/cleanup. It did not diagnose the JMP no-source failure.

A fresh repeat then staged the same hash-verified trailer, fully navigated JMP
to its exact indexed item, and passed the visible HTML-player play, seek,
pause, resume, and stop sequence. JMP issued PlaybackInfo (HTTP 200) and
received one direct-play H.264/AAC source in MOV. Position advanced, seek
reached 8.44 seconds, pause held at 8.59, resume advanced to 9.55, and the
item had zero sessions after stop. A 26.5-second capture from
`media_virtual.monitor` measured RMS 1,233.4; the system default remained the
HDMI sink. Cleanup deleted the exact Jellyfin item (HTTP 204), rescanned the
library, and verified no matching item, no session for the item, and an empty
qualification root. The mode-600 credentials fixture remains intact. This
closes the fresh trailer's named-client HTML route and virtual-output check;
it does not qualify JMP's native MPV route or the Radarr-imported full feature.
Protected run details are in
`/home/matt/.config/ozma/media-qualification/evidence/jmp-native-mpv-avsync-2026-12-14/sintel-html-rerun-2026-12-14.json`.

The post-run GPU readback also confirmed NeMo remained active with
`CUDA_VISIBLE_DEVICES` set to the GTX 1660 SUPER UUID; `nvidia-smi` attributed
2,162 MiB to that process on GPU 0. Whisper had no running process. FFmpeg
children retain the in-code `CUDA_DEVICE_ORDER=PCI_BUS_ID` selection so the
configured GPU index agrees with `nvidia-smi` on this host.

The full Sintel feature was then requalified in JMP's native MPV player. Its
681,285,280-byte H.264/MKV file was downloaded from Blender's public
distributor; the extracted file matched published MD5
`1f5de6a3822dc9ba4f1e273df9d23c2d`. The exact viewer item returned one
direct-play source (PlaybackInfo HTTP 200). Native MPV advanced, sought to
60.67 seconds, paused, resumed to 61.71 seconds, and stopped with zero active
sessions. A 44.1 kHz capture from `media_virtual.monitor` contained active
audio, and the HDMI system default remained unchanged. This retry loaded JMP's
installed extension from loopback by overriding `scriptPath` with a CDP
preload before reloading the page; that made both MPV extensions register
before Play. The prior no-source attempt had no MPV player registered and
issued no PlaybackInfo request, so extension initialization is the supported
cause of that failure. The packaged `file://` startup still fails and remains
an open client issue. The retry staged the exact file directly in the
qualification library rather than running a new Radarr import or Seerr
request. Cleanup deleted the Jellyfin item and media; readback returned HTTP
404, zero viewer search matches, zero item sessions, and an empty root. The
protected run report and audio capture are under
`/home/matt/.config/ozma/media-qualification/evidence/jmp-native-mpv-avsync-2026-12-14/`.

A final 2026-12-14 repeat used the protected mode-600 Jellyfin/Seerr
qualification credentials and staged the same 4,372,373-byte Sintel trailer
under the isolated library. With the loopback extension bootstrap enabled,
Jellyfin Media Player 1.12.0 registered its native MPV player, requested
PlaybackInfo (HTTP 200) from the beginning, and received one direct-play
H.264/AAC MOV source. Playback advanced, sought to 8.62 seconds, paused, and
resumed to 9.67 seconds; cleanup read back zero active sessions. This run's
44.1 kHz WAV capture was silent, so it supplies no additional virtual-audio
evidence. Cleanup deleted the exact indexed item (HTTP 204) and its media;
Jellyfin then returned 404 for the item and zero viewer Sintel search results,
and the qualification root was empty. The private test credentials remain
available with mode 600. The packaged `file://` extension startup remains
unqualified; this pass used the local bootstrap workaround.

A fresh idle-page startup probe on 2026-12-15 reproduced the packaged JMP
1.12.0 extension failure and verified the loopback recovery. Through the
client's local CDP endpoint, the test set the extension loader to the installed
`file://` directory and called its normal MPV plugin loaders; both rejected
with `[object Event]`. The test then served the same installed extensions over
a temporary loopback HTTP server, reloaded the page with the path set before
native-shell initialization, and both MPV plugin loaders returned their
classes. No media player was active before the reload. The protected report
is `/home/matt/.config/ozma/media-qualification/evidence/jmp-file-extension-startup-2026-12-15/report.json`
(mode 600). This isolates extension URL loading as the startup failure and
confirms the existing workaround; the packaged client still needs an upstream
release or client-side patch before ordinary `file://` startup can be counted
as passed.

The recovery is now available as
[`jmp_media_extension_bridge.py`](../scripts/jmp_media_extension_bridge.py).
Run it with `python3 scripts/jmp_media_extension_bridge.py --debugging-port
18766` while JMP is open. It binds its static extension server to an ephemeral
`127.0.0.1` port, watches the local CDP endpoint, and repairs only idle JMP web
pages whose extension path is still `file://`. It installs the URL override
before page initialization and verifies both installed MPV plugins load; pages
with an active player are left untouched. A repeated page reload was observed
and repaired automatically. This makes the previously manual loopback
workaround repeatable during the ongoing client qualification, while retaining
the packaged startup failure as an upstream/client issue. The running bridge
is an interactive qualification process, not a managed service or release
gate.

A fresh credential and cleanup check on 2026-12-14 reused the existing
dedicated qualification accounts; it did not create or rotate provider users.
The private fixture remained mode 600. Jellyfin MediaBrowser authentication
returned HTTP 200 for both configured admin and viewer credentials, and the
Seerr API key returned HTTP 200 from `/api/v1/status`. I downloaded Blender's
4,372,373-byte Sintel trailer (SHA-256
`b670602fa00934ca27c4351bb0efe7ea7a07fae57284e44226025eeed7c51254`) into the
isolated qualification library, requested a Jellyfin library refresh, and
observed one exact indexed item. Cleanup deleted that item (HTTP 204), removed
the downloaded file and empty staging directory, and confirmed zero Sintel
trailer search results and zero files in the qualification root. This confirms
current test-credential access and sample ingestion/cleanup; it is not a new
Seerr acquisition or playback run.

A repeat of this check authenticated the existing Jellyfin qualification
viewer and confirmed the Seerr qualification user is linked to that same
Jellyfin identity. Both provider checks passed; the private credentials fixture
remains mode 600. The verified Sintel trailer was scanned as one viewer-visible
item in the isolated qualification library, then the exact Jellyfin item and
file were deleted. A second scan returned zero matches and the qualification
root was empty. Protected run evidence is at
`/home/matt/.config/ozma/media-qualification/evidence/jellyfin-seerr-test-media-2026-12-14/credential-and-sample-cleanup.json`.

A repeat qualification on 2026-12-15 revalidated the existing dedicated
credentials without creating duplicate provider accounts. The private fixture
remained mode 600; Jellyfin viewer authentication and `/Users/Me` identity
readback passed, and the Seerr status and linked-user readbacks matched the
same Jellyfin viewer. The verified 4,372,373-byte Sintel trailer was indexed
once in the isolated qualification library and was visible to that viewer.
The latest repeat returned HTTP 200 for Jellyfin viewer authentication and
Seerr status/user readback, then indexed one exact sample. Cleanup deleted that
Jellyfin item (HTTP 204), removed the file, refreshed the library (HTTP 204),
and confirmed zero admin search matches and an empty qualification root. The
repeatable check is
[`qualify_jellyfin_seerr_test_credentials.py`](../scripts/qualify_jellyfin_seerr_test_credentials.py);
protected evidence is at
`/home/matt/.config/ozma/media-qualification/evidence/jellyfin-seerr-test-media-2026-12-15/credential-and-sample-cleanup.json`.

The live migration move qualifier now also imports each observed Jellyfin
edition into a disposable Ozma media index. On Jellyfin 12.0.0, an 8-second
viewer position was saved on the original edition before moving the same
64,657,027-byte Big Buck Bunny file. Jellyfin changed the item's ID and reset
provider progress to zero; TMDB and IMDb identities and the file SHA-256
remained unchanged. The second import reconciled exactly one predecessor, and
Ozma returned the 8-second position
under the replacement edition ID. Changed-byte, changed-work, and ambiguous
predecessor cases remain rejected by the existing migration tests. Cleanup
deleted the exact provider item, both source and destination paths, and the
temporary index; the viewer/admin searches and isolated root were empty. The
live run is captured in
`/home/matt/.config/ozma/media-qualification/evidence/jellyfin-migration-move-2026-12-15/report-progress-reconciliation.json`;
the earlier provider-only observation remains in `report-provider-id.json`.
This qualifies progress carry-forward for one explicitly mapped qualification
viewer and one verified same-file move; it does not qualify household-wide
migration or cutover.

The configured `MediaRouter.play` Kodi path was then exercised against the
live lounge receiver. Kodi was confirmed idle before launch. The adapter
searched its library, selected a 415-second movie without changing its prior
playcount, issued `Player.Open`, and verified the exact selected movie ID and
media type through `Player.GetItem`. Playback advanced to 11 seconds at normal
speed; the qualifier stopped that player and read back zero active players.
The protected report is
`/home/matt/.config/ozma/media-qualification/evidence/kodi-live-playback-2026-12-14/media-router-play.json`
(mode 600). This closes the configured adapter's library-selection, launch,
identity-readback, and stop/idle checks on Kodi. It does not establish an Ozma
playback grant, decoded-frame or audio capture, virtual-output routing, TV HDR
readback, restart recovery, or sustained operation. After confirming Kodi was
idle, the temporary HDR preview and EDID decoder artifacts were removed from
the Pi; readback confirmed both temporary paths absent. The local preview path
was also absent.

On 2026-12-15, a real 4,372,373-byte W3C Sintel trailer (H.264/AAC,
854×480) was staged in a private temporary native-media root, registered through
the production local-library path, and selected through the real controller
offer-selection handler under a viewer-bound JWT. The controller returned
HTTP 206 for an authenticated source-matching byte range and HTTP 403 for an
unbound viewer. mpv streamed the offer through the production content handler;
controller middleware recorded four successful ranged responses, including
the nonzero offset used for seek. Xvfb captured a decoded 854×480 frame and a
temporary PipeWire sink captured audio at RMS 5,184.99. Seek, pause/readback,
resume, unchanged system default output, grant revocation, post-revocation
HTTP 404, and temporary media/index cleanup all passed. The evidence is
`/home/matt/.config/ozma/media-qualification/evidence/native-real-controller-delivery-2026-12-15/report.json`
(mode 600); the repeatable qualifier is
[`qualify_native_media_controller_real_source.py`](../scripts/qualify_native_media_controller_real_source.py).
This closes real-source native grant and virtual-output qualification for this
sample. It does not qualify Jellyfin/Seerr provider playback, LAN throughput,
Jellyfin Media Player, diverse media, or a physical receiver.

To close the temporary-listener deployment gap, Compose now builds this
checkout, persists the controller's user database and media index in its data
volume, mounts Jellyfin's `/bulk/media` source read-only, enables controller
JWT authentication, and passes the explicit receiver origin and provider
settings from the ignored mode-600 `.env` file. The controller also accepts an
explicit `OZMA_USERS_PATH` so the qualification identity stays in persistent
deployment data instead of the source checkout. Its source allowlist is limited
to `/bulk/media/ozma-qualification`. A dedicated member account
authenticated successfully and received only `read` and `write` scopes; its
catalog browse returned HTTP 200 and was bound to the configured media
principal. The persistent API is healthy on the host and LAN address, and
read-only Kodi/Jellyfin provider health checks both returned success. The
Jellyfin catalog sync completed against the dedicated viewer with zero items
after the earlier sample cleanup. This establishes authenticated persistent
service startup and provider connectivity; it does not yet qualify a real
grant-bound Kodi playback through the persistent listener. The configured LAN
origin currently uses HTTP, so ticket confidentiality against other LAN clients
also remains open until a receiver-trusted TLS endpoint is configured. The
repeatable temporary-listener playback remains separate evidence.

A fresh 2026-12-15 browser run authenticated the dedicated member against the
persistent controller's Media page using Chromium 159.0.8154.6. Login,
viewer-scoped browse, prefix search, and provider-detail readback returned
HTTP 200; the page rendered 23 catalog rows, three matching search results,
and provider facts for the selected item. The run had no browser page errors
and Logout returned to the login page. This closes deployed browser catalog
browse/search/details for one qualification account; clicking Play in the
deployed browser UI and LAN browser playback remained open at that point. The
earlier attempt with the older Playwright headless shell crashed before login; using the full
Chromium 159 binary resolved that client-runtime issue. Protected evidence and
captures are at
`/home/matt/.config/ozma/media-qualification/evidence/native-controller-ui-browse-2026-12-15/`.

The deployed Media UI Play path now also passes for one native local offer on
the HTTPS media origin. The qualification account's private principal mapping
was corrected to the ID already present in the persistent user database and
Compose configuration; recreating only the controller applied that configured
identity. Chromium 159 authenticated, found one exact registered Sintel sample,
selected its ready offer, and received a content ticket. The browser decoded an
854×480 frame, advanced past five seconds, and fetched HTTP 206 byte ranges;
audio reached a temporary virtual sink at RMS 660.92. UI stop readback showed
paused playback, progress was restored to zero from its absent baseline, and
one grant was revoked; the same ticket then returned HTTP 404. Logout returned
to the login page with no browser errors. Cleanup removed the file and folder,
rescanned the now-empty native root, and confirmed zero fresh local items and
the exact indexed item stale. The temporary virtual sink was unloaded, and the
system default sink was unchanged. The protected mode-600 report is at
`/home/matt/.config/ozma/media-qualification/evidence/persistent-browser-ui-playback-20261215085157/report.json`;
the repeatable qualifier is
[`qualify_persistent_browser_playback.py`](../scripts/qualify_persistent_browser_playback.py).
This closes deployed HTTPS browser playback for one local sample and the
qualification viewer. A browser on a separate household LAN device, Jellyfin
provider playback in the browser, and broader client/source coverage remain
open.

A fresh 2026-12-15 repeat verified the same persistent native browser path on
the current HTTPS controller. Chromium authenticated as the configured
qualification viewer, selected the ready local Sintel offer, received its
content ticket, decoded 854×480 video and advanced to 5.007 seconds. The
authorized range read returned HTTP 206; 1,507,328 bytes of audio reached the
temporary virtual sink (RMS 586.76). UI stop, grant withdrawal and post-revoke
HTTP 404 passed. Cleanup removed the file, rescanned zero library entries,
left the exact item stale, removed the grant and sink, and left the system
default audio sink unchanged. The mode-600 report is
`/home/matt/.config/ozma/media-qualification/evidence/persistent-browser-ui-playback-20261215142421/report.json`.
This reconfirms deployed HTTPS native browser delivery for one local sample;
provider-backed browser playback, a separate household LAN browser, and wider
client/source coverage remain open.

A 2026-12-15 rerun closed the persistent grant-bound Kodi handoff for one
real-source sample. The repeatable
[`qualify_persistent_kodi_granted_offer.py`](../scripts/qualify_persistent_kodi_granted_offer.py)
logged into the authenticated controller as the dedicated member, validated
the linked Seerr/Jellyfin qualification identities, and imported the sample
through the persistent Jellyfin catalog. Kodi opened the selected ready offer
from the LAN controller origin, read back the exact content URL, and advanced
to 11 seconds. The offer-bound API confirmed pause, resume, and stop; readback
reported paused speed 0, resumed speed 1, and zero active players after stop.
A cookie ticket returned HTTP 200 before cleanup and HTTP 404 after one source
grant was revoked. Cleanup deleted the exact Jellyfin item (HTTP 204), removed
the media and NFO, refreshed the library, confirmed zero admin search matches
and an empty qualification root, and left Kodi idle. Protected evidence is
`/home/matt/.config/ozma/media-qualification/evidence/persistent-kodi-granted-offer-2026-12-15/report.json`
(mode 600). This closes persistent authenticated-controller delivery,
receiver readback, basic controls, grant withdrawal, and cleanup for one
sample. The configured origin still uses HTTP; controller-to-receiver ticket
confidentiality, decoded-frame/audio capture on the persistent route, TV
HDR/display readback, and broader client/source qualification remained open
after this initial run; the TLS and virtual-output follow-ups below supersede
those transport and capture gaps for this sample.

A fresh repeat on 2026-12-15 reconfirmed the persistent HTTPS offer through
Kodi and captured virtual output during the same run. Kodi read back the
grant-bound content URL, played to 11 seconds, and confirmed pause, resume,
and stop. mpv captured an 854×480 decoded frame and 1,769,472 bytes of virtual
audio at RMS 3,230.46; 56 A/V-sync samples reported 20.2 ms p95 and 30.8 ms
maximum. The path-scoped cookie returned HTTP 200 before cleanup and HTTP 404
after grant revocation. Cleanup deleted the indexed item and file, refreshed
the library, confirmed the qualification root empty and Kodi idle, and left no
active grant. The protected report at
`/home/matt/.config/ozma/media-qualification/evidence/persistent-kodi-granted-offer-2026-12-15/report.json`
records this run. It adds repeatability evidence for this one trailer and
receiver; production-wired Seerr continuation with a launch-only receiver,
broader receiver/source coverage, TV HDR signaling, and the remaining
release-gate items were still open at this point. The production-wired
launch-only continuation is qualified later in this plan.

A subsequent 2026-12-15 deployment update closes the controller-to-receiver
HTTP transport gap for this path. Nginx Proxy Manager now routes the receiver
hostname through its existing valid Let's Encrypt wildcard certificate to the
authenticated controller. Split DNS resolves the hostname to the LAN host.
TLS verification from the controller returned success, and Kodi then completed
the full grant-bound playback against the HTTPS origin: exact content URL,
11-second advancement, pause/resume/stop readback, ticket HTTP 200 before
revocation and HTTP 404 afterward, one revoked grant, deleted Jellyfin item and
file, an empty qualification root, and zero active Kodi players. The final
protected evidence at
`/home/matt/.config/ozma/media-qualification/evidence/persistent-kodi-granted-offer-2026-12-15/report.json`
(mode 600) records `receiver_origin_scheme=https` and successful certificate
verification. This supersedes the preceding HTTP-only deployment note. The
NPM-managed certificate is currently valid through 2027-01-23; renewal
operation has not been rehearsed. Direct access to the controller's HTTP
listener at `192.168.40.215:7380` still returns HTTP 200 from the LAN, so the
TLS proxy does not prevent clients from bypassing HTTPS. Restricting direct
ingress while preserving NPM proxy traffic and required Ozma node access is
still open. Persistent-route frame/audio capture, TV HDR/display signaling,
and broader client/source coverage remain open.

The persistent qualification was rerun after correcting catalog snapshot
generation so duplicate provider observations refresh their observation time
without resetting bounded offer discovery. The updated controller published
the offer ready on the first selection attempt. The full HTTPS Kodi and mpv
path again passed, including an 854×480 decoded frame, 1,835,008 bytes of
virtual audio at RMS 3,169.75, 55 player A/V-sync samples (20.2 ms p95,
30.8 ms maximum), pause/resume/stop, grant revocation, and HTTP 404 after
revocation. Cleanup deleted the Jellyfin item and file, refreshed the catalog,
left the qualification root empty and Kodi idle, and recorded one revoked
grant. The mode-600 report and captures are at
`/home/matt/.config/ozma/media-qualification/evidence/persistent-kodi-granted-offer-2026-12-15/`.
The regression test plus API-origin and peer-discovery tests passed (44 total),
and all 44 media-index unit tests passed.

A subsequent repeat of
[`qualify_persistent_kodi_granted_offer.py`](../scripts/qualify_persistent_kodi_granted_offer.py)
also exercised the same persistent offer in mpv through its HTTPS content
route using a fresh path-scoped cookie. mpv captured an 854×480 decoded frame
and 1,703,936 bytes of virtual audio at RMS 3,248.98; its 56 A/V-sync samples
reported 20.2 ms p95 and 30.8 ms maximum. Playback started at 4.54 seconds,
sought and paused at 5.00 seconds, resumed at 5.50 seconds, and completed
without changing the default audio sink. The separate Kodi pass still
confirmed the exact content URL, pause/resume/stop, and an idle receiver.
Cleanup returned HTTP 204 for item deletion and library refresh, confirmed no
file or catalog match, revoked one grant, read HTTP 404 after revocation, and
left Kodi idle. Evidence is in the mode-600 report at
`/home/matt/.config/ozma/media-qualification/evidence/persistent-kodi-granted-offer-2026-12-15/report.json`
and its mode-600 frame/audio captures under `virtual-output/`. This closes
persistent-route decoded-frame and virtual-audio capture for one H.264/AAC
sample; mpv's A/V estimate is player-reported, and TV HDR signaling, direct
HTTP ingress restriction, broader sources, and receiver coverage remain open.

After qualification cleanup, the persistent Jellyfin snapshot still held 23
fresh rows although the linked viewer's live `/Items` inventory returned zero.
The bounded incremental feed cannot infer deletions, so its 24-hour full-scan
interval had not yet reconciled the removed samples; discovery was consequently
retrying missing item IDs and revoking their grants. A production adapter full
scan completed with zero received items and marked all 23 cached rows stale.
The offer discovery cursor was then advanced to the new snapshot revision with
no item position, so the worker no longer retries those old IDs. All nine
historical offer grants remain revoked, and no sample media was recreated.
This confirms fail-closed cleanup and catalog reconciliation for this empty
qualification library; a fresh provider-backed playback offer requires a
viewer-visible item to be present again.

A later 2026-12-15 provider-backed rerun verified controller/Jellyfin/Seerr
health and account linkage, imported the pinned sample, joined live Seerr
discovery to the viewer-scoped Jellyfin catalog, and published a ready,
playback-authorized offer without mutating the provider during discovery. It
did not start playback: the preflight found an active Kodi player and refused
to interrupt it. Cleanup removed the exact Jellyfin item and local sample,
refreshed the library to empty, revoked one offer grant, and verified HTTP 404
after revocation. The mode-600 report is
`/home/matt/.config/ozma/media-qualification/evidence/persistent-kodi-granted-offer-2026-12-15/report.json`.
The qualifier's cleanup now stops only a player ID whose readback matches the
content URL started by that run; it never stops an unrelated player. Provider-
backed Kodi playback remains separately gated on Kodi being idle during a
later receiver run.

The same qualifier then passed with `--virtual-output-only`, which exercises
the persistent provider-backed offer without querying or controlling Kodi.
Controller/Jellyfin/Seerr authentication and account linkage passed; the live
Seerr result joined the exact fresh viewer-scoped Jellyfin item and its ready,
playback-authorized offer. mpv played the HTTPS content URL with its
path-scoped ticket cookie, decoded an 854×480 frame, captured 2,162,688 bytes
of virtual audio at RMS 2,876.29, and completed seek/pause/resume with 20.2 ms
p95 A/V sync. The qualification left the default audio sink unchanged and
reported `kodi_touched=false`. Cleanup deleted the exact provider item and
local sample, emptied the qualification library, revoked one grant, and
verified HTTP 404 after revocation. Protected evidence is the mode-600 report
and captures under
`/home/matt/.config/ozma/media-qualification/evidence/persistent-kodi-granted-offer-2026-12-15/`.
This closes the provider-backed persistent virtual-output path for the pinned
H.264/AAC sample; broader media profiles and sources remain separate coverage.

A final 2026-12-15 rerun used `--browser-only` to qualify the same
provider-backed offer through the deployed Media UI in Chromium, without
querying or controlling Kodi. The UI logged in as the configured viewer,
searched the live Jellyfin catalog, and selected the exact provider item by ID
among six same-title results. It selected the same offer as the provider
preflight, obtained a content ticket, and played to 5.03 seconds at 854×480.
The browser routed audio to its private virtual sink (1,703,936 captured bytes,
RMS 542.26), the UI stop returned the video element to paused state, there
were no browser errors, and playback progress was restored to its baseline of
zero. The system default audio sink was unchanged. Cleanup deleted the
Jellyfin item and local sample, refreshed the library to empty, revoked the
grant, and verified HTTP 404 after revocation. Protected evidence is in the
mode-600 report and captures under
`/home/matt/.config/ozma/media-qualification/evidence/persistent-kodi-granted-offer-2026-12-15/`.
This closes provider-backed persistent browser UI playback for the pinned
H.264/AAC sample; other codecs, media profiles, and source families remain
open coverage.

The live ingress audit reconfirmed that `https://ozma.hrdwrbob.net/health` and
`https://media.hrdwrbob.net/health` return HTTP 200 through NPM, while
`http://192.168.40.215:7380/health` also returns HTTP 200 directly. The
controller now accepts a validated `OZMA_API_PUBLIC_ORIGIN`, advertises it in
its controller mDNS TXT record, and uses an advertised HTTPS origin when
resolving peer controllers. Both discovery implementations retain the HTTP
fallback for older peers without the TXT property and reject malformed or
non-HTTPS advertised origins. The private Compose environment sets
`https://ozma.hrdwrbob.net`; after rebuilding and restarting the persistent
controller, `avahi-browse` read back that exact TXT value, and both loopback
and HTTPS health checks returned HTTP 200. Forty-three focused configuration
and peer-discovery tests passed. The live mesh registry has zero paired nodes,
so a peer-to-peer TLS handshake has not been qualified. Peer discovery now
passes a validated advertised HTTPS origin into persistent peer records;
shared-service proxy requests and WireGuard bootstrap requests use that origin.
Peers without an HTTPS TXT property retain their legacy HTTP host-and-port
fallback. Unit tests cover origin persistence, rejection of HTTP origins, and
both HTTPS request paths; a live peer handshake remains open. From the Pi 5,
HTTPS `GET /api/v1/wg/info` returned HTTP 200, while unauthenticated
`POST /api/v1/wg/peer` returned HTTP 401. The public info route is reachable
over TLS; pairing remains blocked until a trusted authenticated registration
flow is configured. The public-info route's auth exemption now matches its
handler contract, and the peering client leaves local peer state unchanged when
registration is rejected. No peer state was created by this check. Protected
probe evidence is at
`/home/matt/.config/ozma/media-qualification/evidence/persistent-api-ingress-lan-probe-2026-12-15/report.json`.
Compose node
onboarding examples use the verified HTTPS proxy hostname. The persistent
`ozma-api-ingress-guard.service` now installs a dedicated nftables rule allowing
loopback and the NPM proxy subnet while dropping other port-7380 input. Loopback
and HTTPS health checks returned HTTP 200; a request from a non-proxy Docker
bridge timed out, while the host's own request to its LAN address succeeded
because it routes locally. The 2026-12-15 physical-client check then ran from
the Pi 5 over the SFFPC SSH hop: `https://media.hrdwrbob.net/health` returned
HTTP 200, while direct `http://192.168.40.215:7380/health` timed out after
five seconds. SFFPC on the same LAN also returned HTTP 200 over HTTPS and
timed out on direct port 7380. This closes direct-ingress qualification from
two LAN clients (the lounge receiver and SFFPC); the live peer handshake
remains open.
The mode-600 probe summary is at
`/home/matt/.config/ozma/media-qualification/evidence/persistent-api-ingress-lan-probe-2026-12-15/report.json`.

The PGS image-subtitle HLS qualification passed through mpv/Xvfb and the
physical Kodi 21.3 receiver. The pinned source is only 2.002 seconds long, so
the qualifier now loops that exact SHA-pinned input into a 12-second test
stream to allow receiver startup. With Kodi's normal PRIME decoder setting
enabled, the receiver confirmed the same HLS playlist and advancing playback
at 1.523 seconds while fetching six segments. mpv advanced to 1.418 seconds
and captured a 1920×1080 decoded frame. Kodi's screenshot action captured a
3840×2160 frame after explicitly activating and reading back Kodi's
`Fullscreen video` window. The captured frame visibly contains the burned PGS
caption, “was found dead this morning in an apartment in Marbella, Spain.”
Kodi returned to idle and its original screenshot-path setting was restored;
the temporary receiver capture directory was removed. The prior short-source
attempt did not advance; its Kodi log showed DRM PRIME `FilterOpen` errors
followed by demuxer EOF. The qualifier records sanitized failure stages and
package-relative HTTP paths, suppresses expected client disconnect
tracebacks, and never retains the random URL token. Set
`OZMA_KODI_SCREENSHOT_BASTION` to capture a receiver frame through the SSH
hop. Protected evidence is at
`/home/matt/.config/ozma/media-qualification/evidence/pgs-hls-mpv-virtual-output-2026-12-15/report.json`;
the receiver screenshot is
`/home/matt/.config/ozma/media-qualification/evidence/pgs-hls-mpv-virtual-output-2026-12-15/kodi-physical-frame.png`.
The format/transform matrix records the scope and limitation.

**Real-source NVENC playback with physical frame capture (2026-12-16):** A
fresh [`qualify_real_source_nvenc_kodi_receiver.py`](../scripts/qualify_real_source_nvenc_kodi_receiver.py)
run decoded and transcoded the pinned Sintel trailer with CUDA/NVENC on GTX
1660 SUPER GPU 0, then played the exact temporary output through Kodi 21.3.
The FFmpeg PID mapped to UUID
`GPU-e88e2536-789f-8b56-b2c0-db9e1197497b`; diagnostics confirmed CUDA decode
and `h264_nvenc`. The 854×480 H.264/AAC output was 22.016 seconds. Kodi
advanced to 3.079 seconds and fetched 6,201,665 bytes. The configured SFFPC
SSH hop captured the receiver's 3840×2160 fullscreen frame (SHA-256
`0d20047e840cefebe3e44031cca29b59b56ed4b8e981dc51c00dd842543475d3`), which
shows the Sintel image on the physical output. Cleanup stopped the exact item,
returned Kodi to idle, restored the screenshot path, closed the HTTP server,
and removed the source and transcode. The mode-600 report and frame are
`/home/matt/.config/ozma/media-qualification/evidence/real-source-nvenc-kodi-2026-12-16/report-20261216T092455.json`
and
`/home/matt/.config/ozma/media-qualification/evidence/real-source-nvenc-kodi-2026-12-16/kodi-transcoded-frame-20261216T092455.png`.
Kodi still returned empty stream-detail arrays; the screenshot does not
establish audio output, A/V sync, or HDR signaling. Provider-grant delivery,
sustained capacity, and broader source/receiver gates remain open.

The live lounge Kodi 21.3 receiver now reports `System.ScreenWidth=3840`,
`System.ScreenHeight=2160`, and a 3840×2160 30 Hz screen mode through
`XBMC.GetInfoLabels`. Kodi's HDR capability label was empty and its queried HDR
booleans were false. This is receiver-reported display state only; it does not
prove the television's active HDR signaling or image quality, so HDR acceptance
remains open.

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

Extend the existing [Jellyfin and Seerr workflow](archive/plans/home-assistant-mesh-coverage.md#request-a-missing-movie-through-seerr),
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

**Kiro handoff response (2026-12-15):** The media review response is the
route, provider, and method inventory recorded under “K-media contract-method
decision and draft route review” above. Accept the exact 128-route/130-operation
A3 set, including all 87 Jellyfin-compatible handlers, after Kiro refreshes the
inventory hash to `2932c913ff9460e96d1dd2b89c0c07f12aab123d5afd4218c192e8e4d1179395`
and records generated review/sign-off. The method list there is the proposed
typed capability surface for voice; the Jellyfin grant/revoke methods remain
deferred while the plugin is dormant. Provider scope is detailed in
`media-provider-contract-inventory.md`; tuner/recording support is deferred
because live TV is streamed, and Plex/Emby remain unsupported or unintegrated.

The shared-library proposal is accepted with media owning the Rust port as a
standalone `ozma-media-probe` library and video-streams consuming it. Media
does not call video-streams RPC methods. Keep the declared served-dependency
cutover gate until Kiro updates and validates the generated contracts and DAG
to represent this library-only edge.

Kiro reports P1 passed for the grid pilot and rollback: legacy, Python, and Rust
matched through one Rust edge, and the rust → python → legacy rollback under
load kept one owner. This clears P1 as a prerequisite for media cutover only.
The cited P1 report still documents residual Rust JSON object-key-order and
integers-beyond-64-bits differences, and NaN rejection by design; preserve
object order and arbitrary precision in media (`serde_json` features
`preserve_order` and `arbitrary_precision`) and reject NaN at the wire. Treat
those as explicit media parity requirements. Exclusive media storage also
requires a fencing epoch and stop-then-start ownership hand-off. Requalify
against the A4.4 lease-delivery, fencing, implicit HEAD, and CORS contract
before cutover. P1 does not clear B1, K-media, G-core, served dependencies,
media parity, shadow-read, or media-specific rollback gates.

**Kiro migration update (2026-12-15, GEN-5/B1/P1):** P1's result and rollback
evidence are at
`/applications/data/projects/ozma-wt/ozma-p1/ozma-controller/gate/P1-RESULTS.md`;
the pilot is passed, with one owner through the rollback. Kiro reports A4.5
and B1.1/B1.2 host work advancing, including lease delivery and exclusive
grant epochs, and B6's generic capability selector passed. These revisions
are candidate work until Kiro provides the formal B1 handoff and confirms the
crate/SDK revisions and stop-then-start semantics. Media must preserve JSON
key order and arbitrary precision (`serde_json` `preserve_order` and
`arbitrary_precision`); NaN remains rejected on the wire. Exclusive storage
ownership requires epoch fencing and a stop-then-start hand-off. Requalify
lease delivery, fencing, implicit HEAD, and CORS against the accepted
contract before cutover.

The media review input above remains the proposed K-media route, provider,
and typed method inventory. `capabilities/media/manifest.draft.json` is still
not a formal contract or sign-off while it says `reviewed=0`; Kiro must
refresh its inventory hash, generate the formal artifacts, and record the
review. The active checkout's A3 map/report is the route evidence; generator
errors from an artifact snapshot with unresolved handler locations do not
invalidate that evidence. The library decision remains: media owns the Rust
port as standalone `ozma-media-probe`, video-streams may consume it, and the
served-dependency cutover gate stays until Kiro regenerates and validates the
contract graph to reflect the library-only relationship. P1 does not clear
formal B1, K-media sign-off, G-core, media parity, shadow reads, or the
single-owner media rollback gate.

**Kiro K-media generation update (2026-12-15):** Confirmed the library
contract: standalone `ozma-media-probe`, with no dependency on `ozma-media`
or `ozma-encode`; media owns the Rust port and video-streams may consume it.
The migration DAG assigns L-media-probe to media after K-media. Its
qualification gate replaces `video-streams served` only after K-media
validates the library-only edge in generated artifacts. The current generated
draft has not yet provided that validation or the media sign-off checklist.

K-media generation is in progress for the full A3 path set and 87
Jellyfin-compatible handlers, A4.5 credential routes, A4.2 route precedence
ambiguities, voice/plugin provides, methods, resources, secrets, egress
profiles, libraries, and refreshed inventory hash. The agreed typed method
list above accepts splitting `media_router.jellyfin_get` into
`media.jellyfin.playback_info` and `media.jellyfin.list_episodes`; keep
Jellyfin grant/revoke deferred while the plugin is dormant. Review and tick
Kiro's `capabilities/media/SIGNOFF.md` checklist once it exists; until then
this note is review input, not generated sign-off. Keep M0 fixture provenance
in the generated fixture metadata and leave the existing `docs/media-migration`
evidence unchanged.

The current K-media target is A4.9 / ABI 1.6: ordered multi-credential route
context, exact receipt digests, edge-forward policy, egress ranges, and RPC
deadlines. The generated media artifacts still identify A4.7/A4.8 and cannot
represent the ordered direct-stream credential fallback. Python worker
payloads deliver non-integer numbers as `Decimal`; fixtures and parity
assertions must preserve that behavior.

The controller migration DAG records B1 as passed against A4.3 and B1.1 as
passed at ABI 1.1, so B1.1 landing is no longer the outstanding blocker.
Formal B1 handoff is still pending Kiro's revision/gap handoff for `ozma-capability`,
K-core, K-video-streams, and K-media. The current video-streams consumer
candidate also has six behavior tests blocked because the B1.2 host rejects
`routes[].forward.content_types`. K-media remains unsigned and its generated
inventory/contracts are stale. Do not start `R-media.impl` before the signed
K-media contract and formal B1 handoff; continue independent qualification and
M0 fixture work meanwhile.

**K-media generated contract review (2026-12-15):** Kiro's handoff now includes
`contract.md`, `contract.schema.json`, `manifest.json`, `overrides.json`, a
refreshed `inventory.json`, and the 13-file M0 capture with provenance. The
inventory hash in the contract and provenance is the current A3 hash
`2932c913ff9460e96d1dd2b89c0c07f12aab123d5afd4218c192e8e4d1179395`;
`capability_map.py --check` and `docs/media-migration/m0/capture.py --check`
pass. The formal manifest retains all 128 routes/130 operations with exact A3
route equality. It now has the typed consumer RPCs, declared settings/storage/
device/secret/network resources, core 1.3 requirements, and a standalone
`ozma-media-probe` library record; `org.ozma.controller.video-streams` is no
longer a contract requirement. These are material K-media advances.

The current A4 report still has 12 open issues and `reviewed=0`; the generated
`capabilities/media/SIGNOFF.md` checklist now exists but remains unticked.
`manifest_gen.py --verify --cap media --sdk
/applications/data/projects/ozma-wt/sdk-a45` passes schema validation, A4.5
ABI 1.2 admission, signature verification, tamper rejection, and the
single-manifest load check using temporary signed copies. `manifest_gen.py
--check --cap media` also now passes, including the generated index. The README now reflects that M0 fixtures are copied and
K-media awaits sign-off. M0 warnings about `mnemonic`, the unreadable node
token store, and live Jellyfin searches do not fail the fixture replay and add
no live-provider evidence.

The following K-media decisions were recorded for the earlier 12-item report
(2026-12-15); they are not sign-off of the current generated artifacts. The
latest manifest report lists 13 open issues, and the current manifest,
contract and sign-off files have inconsistent revisions. See the current
generator, fixture-copy and artifact-consistency rechecks below.

| Issue | Media review position |
|---|---|
| `MEDIA-SIGNOFF` | The generated checklist exists. Do not sign until the remaining issue dispositions and the direct-stream credential correction below are incorporated; Kiro should regenerate and close this issue after media review. |
| `MEDIA-BYTES` | Accept the media-owned data-plane listener over `ozma-transport` and a short-lived scoped ticket/reference returned by control routes. Media bytes never travel as capability IPC frames. Specify redirects, byte ranges, expiry/revocation, and listener ownership before cutover. |
| `MEDIA-CONTENT-COOKIE` | Accept replacing the controller-signed cookie with a data-plane ticket checked by media and signed with the media-owned `content-ticket-key`. Preserve the Kodi `|Cookie=` delivery only with that new ticket semantics. |
| `MEDIA-JF-STREAM-CRED` | M0 proves that an invalid query `api_key` plus a valid `X-Emby-Token` or `Authorization: MediaBrowser ... Token=...` header returns HTTP 206 on canonical and `/emby` direct-stream routes; an invalid ticket without either header returns HTTP 401 with no media representation on both aliases. Preserve both inputs for ticket-first/header-fallback validation. The current first-present credential contract still cannot represent this case, so Kiro must revise the credential context and regenerate before sign-off. |
| `MEDIA-JF-OZMA-FALLBACK` | Keep explicit and open. M0 classifies all 87 route templates (13 public, 74 MediaBrowser-token protected), probes auth fallback across all protected operations, exercises valid token forms across protected routes, checks canonical and `/emby` aliases, verifies cross-principal denials, PlaybackInfo/session behavior, logout revocation, and session capabilities. Fixture audit confirms response evidence for both valid MediaBrowser header forms on all 74 protected routes. Controller JWT, trusted WireGuard, invalid `X-Emby-Token`, and invalid MediaBrowser `Authorization` each return HTTP 401 across all 74 protected operations. A valid controller JWT paired with invalid `X-Emby-Token`, and trusted WireGuard paired with either invalid MediaBrowser header form, also return 401 on every protected route (222 combined-context probes). On canonical and `/emby` `/Users/Me`, four
valid MediaBrowser-token combinations with controller JWT or trusted WireGuard
retain the MediaBrowser viewer identity. Dynamic-path probes cover 320 invalid path-value variants across all 36 normalized protected dynamic route templates (38 raw route forms including FastAPI's `:path` spelling), under controller JWT, trusted WireGuard, valid X-Emby token, and valid MediaBrowser Authorization (1,280 responses). The capture now enforces this route/context matrix, requires 401/403/404 outcomes, and excludes non-error JSON fields; this closes the Python-reference dynamic-path fallback sweep. The query-shape matrix adds five malformed/unknown user-ID classes on all 22 user-query aliases for both MediaBrowser header forms (220 responses, all 404), and capture enforces all 22 × 5 × 2 route/value/credential combinations. The PlaybackInfo body matrix adds five malformed/unknown `UserId` classes to canonical and `/emby` routes under both MediaBrowser header forms (20 responses, all 404), and capture enforces both aliases × five classes × both credentials. Authorized PlaybackInfo and direct-stream source loss return 404 for both aliases and both header forms (8 cases); failed ffprobe returns 404 without creating a playback session (4 cases); HLS packaging failure returns 503 with reservation/package cleanup (4 cases); session-limit rollback and ticket rollback cover 429/503 cleanup (16 cases). `Sessions/Capabilities/Full` has eight boundary vectors across canonical and `/emby` aliases and both MediaBrowser header forms: 65,536 bytes returns 204 and 65,537 returns 413; fixtures retain only body length/digest. `Playback/BitrateTest` has 24 size-boundary vectors across both aliases and both supported MediaBrowser header forms (size 1 and 5,000,000 return 200 with their expected response lengths; four invalid/over-limit classes return 400). The catalog and user-item routes have 72 query-boundary cases over four aliases and both accepted token headers (64 return 422; unknown parent views return 404). The four public login aliases have 36 invalid-credential/body-shape cases (eight 401 and 28 422) with redacted request data and status-only responses. Other body-shape intersections and route-specific provider/auth fallback remain open; this matrix does not close the full issue. Kiro must refresh generated fixture copies and provenance from the latest M0 sources. |
retain the MediaBrowser viewer identity. Dynamic-path probes cover 320 invalid path-value variants across all 36 normalized protected dynamic route templates (38 raw route forms including FastAPI's `:path` spelling), under controller JWT, trusted WireGuard, valid X-Emby token, and valid MediaBrowser Authorization (1,280 responses). The capture now enforces this route/context matrix, requires 401/403/404 outcomes, and excludes non-error JSON fields; this closes the Python-reference dynamic-path fallback sweep. The query-shape matrix adds five malformed/unknown user-ID classes on all 22 user-query aliases for both MediaBrowser header forms (220 responses, all 404), and capture enforces all 22 × 5 × 2 route/value/credential combinations. The PlaybackInfo body matrix adds five malformed/unknown `UserId` classes to canonical and `/emby` routes under both MediaBrowser header forms (20 responses, all 404), and capture enforces both aliases × five classes × both credentials. Session-event body coverage is now also enforced as Playing/Progress/Stopped × canonical/`/emby` × both MediaBrowser credentials × eight body/identifier classes (96 responses: 72 validation errors and 24 unknown-resource misses). PlaybackInfo top-level body, boolean coercion, and nested profile matrices are enforced across both aliases and credentials: five top-level shape classes, ten boolean-value cases, and ten nested profile classes (40 cases per matrix). These assert validation outcomes, legacy false coercion, and `NoCompatibleStream` with no media sources. Authorized PlaybackInfo and direct-stream source loss return 404 for both aliases and both header forms (8 cases); failed ffprobe returns 404 without creating a playback session (4 cases); HLS packaging failure returns 503 with reservation/package cleanup (4 cases); session-limit rollback and ticket rollback cover 429/503 cleanup (16 cases). `Sessions/Capabilities/Full` has eight boundary vectors across canonical and `/emby` aliases and both MediaBrowser header forms: 65,536 bytes returns 204 and 65,537 returns 413; fixtures retain only body length/digest. `Playback/BitrateTest` has 24 size-boundary vectors across both aliases and both supported MediaBrowser header forms (size 1 and 5,000,000 return 200 with their expected response lengths; four invalid/over-limit classes return 400). The catalog and user-item routes have 72 query-boundary cases over four aliases and both accepted token headers (64 return 422; unknown parent views return 404). The four public login aliases have 36 invalid-credential/body-shape cases (eight 401 and 28 422) with redacted request data and status-only responses. Other body-shape intersections and route-specific provider/auth fallback remain open; this matrix does not close the full issue. Kiro must refresh generated fixture copies and provenance from the latest M0 sources. |
| `MEDIA-HLS-PACKAGING` | Accept a durable asynchronous packaging job for operations that can exceed the 300-second route cap. Specify `preparing`/readback semantics and prove compatibility clients can poll before removing synchronous behavior. |
| `MEDIA-VOICE-PRINCIPAL` | Accept media-owned configured principal binding for background voice polling. Authorize the methods for voice only and never accept the principal scope from an RPC payload. |
| `MEDIA-RADARR-METHOD` | Accept the typed `media.radarr.download_status` already present in the generated RPC table. Keep the Radarr key and bounded normalized queue state in media; remove the contract's “proposed/not in media table” wording and close this issue in the checklist. |
| `MEDIA-SHARE-TOKEN` | Defer with the dormant share plugin. Keep grant/revoke methods explicitly deferred and do not return a raw Jellyfin token. If activated, replace the plugin request filter with media authorization first. |
| `MEDIA-STORAGE-LEASES` | Accept the declared separate fenced exclusive leases, subject to B1 confirming lease delivery, epoch fencing, and stop-then-start hand-off. Compatibility-store reopen and the HLS stable-path restart/expiry rule now have local fixtures; all three changed copied fixtures and provenance are refreshed. B1 runtime lease delivery and single-owner hand-off remain open. |
| `MEDIA-SEERR-CONFIG` | Accept moving Seerr origin, user ID, and request target into media settings beside `seerr-api-key`; voice retains watch timing only. This removes media's read of voice-owned configuration and the dependency cycle. |
| `MEDIA-TIMEOUTS` | Measure each affected route. Set explicit A4.5 `timeout_ms` for bounded calls within 300 seconds and use durable jobs for longer calls. Provider mutations retain ambiguous-outcome reconciliation and are never replayed automatically. |

**MEDIA-HLS-PACKAGING implementation boundary:** The current Python
`PlaybackInfo` handler persists an HLS row in `building`, then awaits
`asyncio.to_thread(package_hls_vod)` before issuing a playback ticket or
returning the HLS URL. A request timeout therefore does not yield a pollable
playback session; the existing 30-minute abandoned-build cleanup is only
orphan cleanup, not durable job recovery. Before changing this behavior, define
and test the contract: a `preparing` session must have a durable job identity,
scoped owner, source revision and grant; the `PlaybackInfo` response must
expose the eventual HLS URL; reads while packaging must return an explicit
retryable readiness result (candidate: HTTP 503 with `Retry-After` and
`Cache-Control: no-store`), and the same URL must return the completed
manifest after publication. Persist terminal failure/cancel/expiry outcomes
without leaking provider paths or encoder details. Startup must recover or
fail stale jobs under one fenced owner, never launch a second packager during
handoff. Keep synchronous behavior until the pinned Jellyfin Web and Jellyfin
Media Player clients demonstrate they retry the pending manifest path and
start playback after it becomes ready; also verify error handling and restart
recovery. This proposal does not close `MEDIA-HLS-PACKAGING`: retry behavior,
the exact response status/schema, durable worker recovery, and the B1 fencing
contract remain to be proven.

K-media review corrections to carry into the generated checklist: accept
Home Assistant as a media receiver provider; accept typed
`media.radarr.download_status` with the Radarr credential retained by media;
accept `requested_movies(after_id: null)` as the bootstrap replacement for the
old separate `newest_request_id`; and defer Jellyfin grant/revoke with the
dormant share plugin. Keep the direct-stream credential issue open: the
generated contract's ordered credential sources still select the first
present `api_key`, so it cannot preserve legacy behavior for an invalid ticket
alongside a valid MediaBrowser header. The sanitized M0 capture now records
the successful fallback on canonical and `/emby` routes. Preserve the header
separately for handler validation or revise the credential contract; the
generated checklist still needs regeneration with semantics that represent
the fixture before sign-off.

The library edge is generated with the accepted owner (`media`), consumer
(`video-streams`), and no dependency on `ozma-media` or `ozma-encode`. The
generated contract graph validates the library-only edge; the DAG owner must
record the updated cutover gate. K-media sign-off remains open until the
corrections above are reflected and reviewed. Do not start `R-media.impl`
before signed K-media and the formal B1 handoff. Cutover remains gated on
G-core, qualified `ozma-media-probe`, parity, shadow reads, and single-owner
rollback.

**K-media sign-off response for Kiro (2026-12-15):** The generated inventory,
route count, A4.2 precedence, auth model, no-event declaration, resource
inventory, fixture provenance, and `ozma-media-probe` API/ownership are
accepted. Home Assistant stays in media as the TV-power receiver adapter.
Accept `media.radarr.download_status`; Radarr credentials and queue reads stay
in media. Accept `requested_movies(after_id: null)` as the bootstrap replacing
the removed `newest_request_id`. Keep Jellyfin grant/revoke deferred with the
dormant share plugin. The stream/library boundary is accepted: media bytes stay
on `ozma-transport`, and media owns the standalone probe crate consumed by
video-streams.

Disposition of the 12 report issues: accept the media-owned ticketed data
plane for byte routes and the media-keyed data-plane ticket replacing the
controller-signed content cookie; make long HLS packaging a durable job with
`preparing` readback and preserve client polling compatibility; bind background
voice calls to the configured movie-watch principal and authorize those RPCs
only for voice; move Seerr origin, user and request target into media settings;
defer share-token integration with the dormant plugin. Keep the Ozma-auth
fallback compatibility case open: M0 covers all 74 protected operations with
JWT, WireGuard, and invalid MediaBrowser-token denial vectors, plus 62
protected GET and 12 protected POST routes tested independently with valid
`X-Emby-Token` and MediaBrowser Authorization headers. Valid PlaybackInfo and
session start/progress/stop operations include readback, and the four named
shape-ambiguous families remain covered. All six protected POST route templates
have valid-credential cases on canonical and `/emby` paths with both header
forms; logout revocation is read back on both aliases. Keep the issue open for
provider-failure intersections and exhaustive dynamic path-value partitions.
Keep storage fencing, lease delivery, and single-owner hand-off open through
the formal B1 handoff. Compatibility-store reopen and the HLS restart/expiry
rule have local fixture evidence with refreshed copied HLS provenance; B1
lease delivery and fenced hand-off remain open.
Measure receiver and
workflow durations before setting A4.5 deadlines; calls over the 300-second
ceiling must become jobs, and ambiguous provider mutations must not be replayed.

**Blocking contract correction:** do not accept the current direct-stream
credential precedence as parity. For `Videos/{item_id}/stream` (including
`/emby`), preserve both query `api_key` and the MediaBrowser header credential
for handler validation: first accept a valid scoped playback ticket, otherwise
fall back to a valid header token, matching legacy. An invalid `api_key` plus
a valid header token must succeed. The current first-present credential
selection cannot express this behavior; revise A4.5 or its credential-context
semantics, rather than treating `api_key` as a MediaBrowser token. Proposed
A4 correction: provide every present configured source for these routes in an
ordered `context.credentials` list of `{kind, in, name, value}` entries,
removing all credential values from the forwarded request and keeping them
out of logs. The direct-stream handler validates `query/api_key` as a scoped
ticket first; if invalid, it validates `x-emby-token` or MediaBrowser
`authorization`. Single-source routes may retain a first-entry convenience
field. **This requires a new SDK contract revision:** A4.5's ABI 1.2 prose and
schema explicitly put only the first present source in `context.credential`,
so changing only the media manifest cannot implement the proposal. The current
K-media fixture copy already includes canonical and `/emby` 206 vectors for
both `X-Emby-Token` and MediaBrowser `Authorization` headers in
`fixtures/m0/catalog.json`; the generated contract fixture table must be
regenerated to record the updated digest. Carry all four vectors into the new
revision's credential-route conformance suite as well. After Kiro regenerates the
contract/checklist against that revision and the other dispositions above,
review the revised artifacts for sign-off. This plan section records the
contract correction handoff.

**L-media-probe initial port (2026-12-15):** A standalone crate now exists at
`ozma-media-probe/`, with bounded subprocess execution, ffprobe track/HDR
parsing and provenance, AV1 RFC 6381 extraction, FFmpeg encoder/decoder/filter
inventory, and the Python-compatible build fingerprint. The crate opts out of
the root workspace and has no dependency on `ozma-media` or `ozma-encode`.
Its parser matches a sanitized Python reference JSON fixture; unit coverage
includes both FFmpeg trace-header layouts, timeout/output caps, HDR frame
metadata merge, Dolby Vision facts, evidence freshness, inventory ordering and
hyphenated `libaom-av1`. Standard crate tests pass (11 total), and the explicit
local FFmpeg/ffprobe 8-bit/10-bit AV1 qualification passes. This is initial
library evidence. All sanitized M0 probe vectors now pass, including exact
Python-output parity for the generated AVC/AAC/subtitle and 10-bit AV1
presentations, exact 8-bit and 10-bit AV1 RFC 6381 strings, bounded-process
success/failure/timeout/limit behavior, missing/invalid source outcomes, and
the host FFmpeg inventory counts. The standalone public surface matches the
generated consumer list. At this initial-port checkpoint the generated
`VideoFormat.level` annotation still needed correction, and the crate was not
yet linked into the media capability. The K-media artifacts remain unchanged:
the report still has 12 open issues and `reviewed=0`, including the direct
stream credential correction above. The generated API table then typed
`VideoFormat.level` as `str | None`, while `parse_ffprobe_document` applies
`_int()` and the M0 fixture persists a JSON integer. That type mismatch was
corrected in the current contract tables below.

**L-media-probe requalification (2026-12-15):** Rechecked the current worktree
after the K-media review. `cargo test --manifest-path
ozma-media-probe/Cargo.toml` passes (11 passed, 1 ignored), and the ignored
real FFmpeg/ffprobe AV1 qualification passes separately. `cargo tree`
confirms the standalone crate depends only on generic Rust crates, with no
`ozma-media`, `ozma-encode`, SDK, or capability IPC dependency. At that
requalification checkpoint, `capability_map.py --check`, media
`manifest_gen.py --check --cap media`, and
`docs/media-migration/m0/capture.py --check` all passed at inventory hash
`2932c913ff9460e96d1dd2b89c0c07f12aab123d5afd4218c192e8e4d1179395`.
The probe fixtures retain integer `level` values (AV1 0, H.264 10), while the
generated library record then said `str | None`; the current correction is
recorded below. This evidence qualifies the standalone probe
implementation and M0 replay only. K-media remains unsigned, so Rust media
implementation, capability linking, and cutover gates remain pending.

The M0 source fixture `docs/media-migration/m0/fixtures/catalog.json` now
records compatibility-store reopen outcomes: an active opaque token and
server identity survive runtime reconstruction, revocation remains effective,
and the database stays mode 0600. It also proves the invalid-ticket/valid-
header direct-stream fallback on canonical and `/emby` routes, and records
no-useful-result responses for controller JWT and trusted WireGuard callers
on protected `/System/Info` and the four MEDIA-JF-OZMA-FALLBACK shape classes.
The token is not serialized. `hls.json` now
checks ready-session reopen, abandoned-build
cleanup, and expiry cleanup. These close local fixture evidence items only.
The copied catalog, HLS, and coverage fixture hashes have since been refreshed
in `capabilities/media/fixtures/m0/` provenance, as recorded in the current
recheck below. B1 lease delivery, fencing, and stop-then-start ownership remain
open.

**Current M0 and K-media artifact recheck (2026-12-15):** I reran
`python3 docs/media-migration/m0/capture.py --check`; it passes. The source
catalog includes both canonical and `/emby` variants for each shape-ambiguous
case: controller JWT receives 404 for all four; trusted WireGuard receives
403 for non-UUID item IDs, 404 for non-UUID user IDs and unsupported
DisplayPreferences, and 401 for unlisted artwork. It also includes the
invalid-ticket/valid-header direct-stream 206 cases on both aliases. The
catalog, HLS, and coverage copies in `capabilities/media/fixtures/m0/` are
byte-identical to source and their provenance digests verify. Refreshed
provenance records catalog SHA-256 `6cd53a121f7d4b96f7e9694bf27bf0ef677babfe7d724119456f33787b464aa1`
(635,478 bytes), HLS `24916884445b87332bb6ebc90e77d0e7584c7edfa7dccedce894ae2569f908e5`
(2,175 bytes), coverage
`55b2b77a717b24a595107d88536188d8bca5cbd51223c82dc7f88ccce6005ca5`
(84,760 bytes), and capture SHA-256
`6d42ad088f7aafa7a6d68665f9402a8799b6fd1f7cb1d62c419f5f7f27f17931`. The
generated K-media fixture table lists the current catalog digest. The broader
facade-wide auth matrix remains open.

The shared Python `VideoFormat.level` annotation and regenerated media and
video-streams contract tables now say `int | None`, matching the M0 integer
values and Rust probe type. The direct-stream credential route remains
incompatible: A4.5 only carries the first present credential in
`context.credential`. I reviewed the newer SDK A4.6 candidate (revision 6,
ABI 1.3, commit `a7e1155`); its credential-route prose still specifies the
same first-present behavior. Amend A4.6 or add a later SDK revision for ordered
`context.credentials` and credential-route conformance vectors. K-media
remains unsigned and the report still has 12 open issues. The current capability map check passes, but
`manifest_gen.py --check --cap media` reports stale `contract.md` and
`index.json`. The contract header uses the current A3 hash while its M0
provenance note still records `2932c913ff94…`; reconcile those generated
artifacts with the refreshed fixtures before claiming migration checks pass.
B1 handoff, Rust media implementation, and cutover remain gated on the signed
contract and their stated dependencies.

The standalone probe was requalified after that review: `cargo test
--manifest-path ozma-media-probe/Cargo.toml` passed (11 passed, 1 ignored),
and `cargo test --manifest-path ozma-media-probe/Cargo.toml -- --ignored`
passed the real 10-bit AV1/FFmpeg case. `cargo tree` showed only generic Rust
dependencies; the crate still has no media capability, SDK, or IPC dependency.
This qualifies `L-media-probe` against its current unit and local AV1 checks,
but the library is not yet linked into the capability and no media worker
implementation or cutover has started.

The Python reference subset also passes: `pytest -q
tests/unit/controller/test_media*.py tests/unit/controller/test_jellyfin*.py
controller/tests/test_voice_catalog.py controller/tests/test_voice_jellyfin.py
controller/tests/test_voice_pending.py controller/tests/test_voice_seerr.py
controller/tests/test_voice_sequences.py controller/tests/test_media_router.py`
reported 357 passed in 101.23 seconds. This covers the selected media,
Jellyfin compatibility and voice integration modules; it is not the full
controller suite or Rust worker parity evidence. The focused routing format
suite also passes (`pytest -q tests/unit/test_routing/test_formats.py`, 82
passed), covering the updated `VideoFormat.level` Python annotation.
The full existing routing and transform unit suite also passes
(`pytest -q tests/unit/test_routing`, 635 passed in 20.52 seconds). This
supports the Python Phase 0–1 implementation, but the source × transform ×
receiver matrix, automatic planner selection, physical display/HDR evidence,
and Rust worker parity remain separate acceptance requirements.

**B1 media API audit (2026-12-15):** I inspected the current B1.1 host
candidate at `/applications/data/projects/ozma-wt/ozma-b11`, clean at
`b3a568390` on `controller-migration/b1-1-host`. Its Rust `CoreClient::leases()`
exposes the grants from `register`, including exclusive lease epochs; this
advances the earlier lease-delivery gap. The host offers ABI 1.1, however, and
its `HttpContext` contains principal, scopes, session, `auth_method`, and
`client_cert` only. It has no credential context for A4.5's credential routes,
and the requested ordered multi-credential context still requires a new SDK
revision. Media therefore needs the corresponding ABI/SDK revision and
conformance vectors before its Jellyfin routes can be authored or signed.
The candidate also has streamed HTTP/RPC response helpers over capability IPC;
those streams are not the media data plane. Media bytes and HLS assets must be
served through `ozma-transport`, with capability routes carrying only scoped
control results or references. For operations that can exceed 300 seconds,
media must persist a durable packaging job and expose bounded status/readback;
request deadlines remain bounded, with no long-running request exemption.
Finally, lease epoch delivery alone does not qualify exclusive SQLite/HLS
ownership: exercise fencing and stop-then-start hand-off before cutover.

**Earlier migration worktree recheck (2026-12-15; superseded by the current
status at the top of this plan):** The latest M0 capture check passes,
and all 13 fixture copies listed in `capabilities/media/fixtures/PROVENANCE.json`
now match their sources, SHA-256 digests, and byte counts. The provenance record
is pinned to A3 inventory hash
`434842ecd7e31b1377083fffac277ab279d7cead4c13f18cc2cafc60fc6dd1bc`;
`capability_map.py --check` passes. Requalification of `ozma-media-probe`
passes the default Rust suite (11 passed, 1 ignored) and the ignored real
10-bit AV1/FFmpeg case. `manifest_gen.py --check --cap media` still reports
stale `contract.md` and `index.json`; do not treat this as K-media sign-off.
The generated SDK contract still forwards only the first present credential,
so the direct-stream ticket/header fallback remains unrepresentable and the
multi-credential SDK revision plus regenerated K-media conformance vectors are
still required. The broader facade auth matrix, Rust media worker, B1 handoff,
shadow parity, rollback rehearsal, and cutover remain open.

**Earlier M0 and contract dependency audit (2026-12-15; superseded by the
current A4.7 artifact status above):** The source
capture again passes `python3 docs/media-migration/m0/capture.py --check`.
`catalog.json`, `hls.json`, and `coverage.json` in
`capabilities/media/fixtures/m0/` already match their M0 sources; all 13
entries in `capabilities/media/fixtures/PROVENANCE.json` match the source
SHA-256 digests and byte counts. The current catalog includes both canonical
and `/emby` variants for all four shape-ambiguous cases and the invalid-ticket
plus valid-header HTTP 206 direct-stream vectors. Keep the broader facade auth
matrix open; these representative routes do not establish all dynamic
fallback behavior.

The standalone Rust probe qualification was rerun against the current tree:
`cargo test --manifest-path ozma-media-probe/Cargo.toml` passed 11 tests with
1 real-media test intentionally ignored, and the ignored
`probes_a_real_10_bit_av1_file_and_reads_its_rfc6381_header` case passed when
run explicitly. `cargo tree` shows only generic Rust dependencies; there is no
dependency on `ozma-media`, `ozma-encode`, the SDK, or capability IPC. This
qualifies L-media-probe as a standalone library, not its integration into the
blocked Rust media capability.

Strict Rust quality checks also pass after cleanup: `cargo fmt --manifest-path
ozma-media-probe/Cargo.toml -- --check` and
`cargo clippy --manifest-path ozma-media-probe/Cargo.toml --all-targets --
-D warnings`. The cleanup moved the unit-test module after production items,
used eager `Option::or` for the unconditional fallback, and replaced cloned
slice iteration with `to_vec`; the full Rust suite and explicit AV1 case were
rerun afterward and still pass.

The A4.7 SDK candidate (`controller-migration/a47-contract`, revision 7 / ABI
1.4, `2586adaccb712aefdc99db633269e4d4011c9750`) was superseded by A4.8 at
SDK revision 8 / ABI 1.5 (`controller-migration/a48-contract`, worktree
`/applications/data/projects/ozma-wt/sdk-a48`, current commit `7b01b98`). A
current schema and prose inspection confirms that credential routes still
select only the first present source into singular
`context.credential`; it does not encode the M0 stream case. The next additive
target is A4.9 / SDK revision 9 / ABI 1.6: add an ordered, secret-redacted
`context.credentials` list containing all present declared sources, strip
every source from forwarded requests and logs, and retain singular
`context.credential` for single-source routes. Add conformance vectors for
invalid `api_key` plus valid `X-Emby-Token` and MediaBrowser Authorization on
canonical and `/emby` paths, plus invalid ticket without a header (401). The
handler validates the ticket first, then tries the header; it must not treat
an invalid ticket as a MediaBrowser token. The new field must be negotiated
only at ABI 1.6+, so older workers never receive it, and the media manifest
must require minor 6 before its multi-source route can run. Kiro needs to
update the SDK schema and wire schema, edge extraction/redaction, Rust/Python
context APIs and conformance fixtures, then regenerate and verify K-media.
The M0 vector-to-wire mapping is: for invalid `api_key` plus valid
`X-Emby-Token`, or invalid `api_key` plus valid MediaBrowser `Authorization`,
`context.credentials` contains both present entries in route declaration
order (the route's `kind` is `jellyfin_stream`; `in`/`name` distinguish the
ticket from the header), and the handler returns the recorded 206. For an
invalid ticket with no valid header, it contains only the ticket entry and
returns 401. Apply these vectors to both canonical and `/emby` aliases. The
edge strips `api_key`, `x-emby-token`, and `authorization` from the forwarded
request and never serializes any entry value in logs; absent sources have no
entry. Existing fixture ID prefixes are `compat`, `compat.authorization`,
`compat.emby`, and `compat.emby.authorization`, followed by
`.direct-stream-invalid-ticket[-header-fallback]` in
`docs/media-migration/m0/fixtures/catalog.json`.

At the current A4.8 artifact checkpoint, both
`capability_map.py --check` and `manifest_gen.py --check --cap media` pass at
inventory hash `f1c5021806f7c2fcc98ee5a10deddd07df59c7c36042c3ae66db1ac95d483b07`.
The generator's success does not establish sign-off: `SIGNOFF.md` still
records A4.7 and `fixtures/PROVENANCE.json` still records inventory hash
`434842ecd7e31b1377083fffac277ab279d7cead4c13f18cc2cafc60fc6dd1bc`. The
latest source `catalog.json` and `coverage.json` are also not byte-equal to
their generated copies. The A4.8 SDK prose/schema still select only the first
credential into `context.credential`; the proposal is now A4.9 / revision 9 /
ABI 1.6. The library record does not include `gpu_order`, and media still
requires served video-streams for that Python import. Rerunning the B5
candidate against the current manifest set passes both tests, but its 364-row
report classifies the four probe/format imports as `library-edge` and
`gpu_order.nvenc_child_environment` as `rpc-contract` because the library API
does not declare it and the transitional requirement remains. Add the
`gpu_order` API, recopy the M0 fixtures/provenance, update the SIGNOFF checklist
and regenerated artifacts, and complete the ABI 1.6 credential conformance
vectors before sign-off. Do not start `R-media.impl` until K-media and the
formal B1 handoff are complete.

**A4.9 ordered credential context candidate (2026-12-16 06:55 UTC):** Started
the SDK revision in isolated worktree
`/applications/data/projects/ozma-wt/sdk-a49-credential-context`, branch
`controller-migration/a49-credential-context`, based on A4.8 `7b01b98`. The
candidate adds ABI 1.6 `httpContext.credentials`, ordered-source validation,
edge extraction and stripping of every declared credential, legacy
`context.credential` as the first-entry convenience view, and redaction of all
credential values. Golden revision 9 vectors cover invalid `api_key` followed
by valid X-Emby and Authorization values, absent intermediate sources,
stripping, malformed order/duplicates/undeclared sources, and log redaction.
The old top-level ABI 1.5 core remains pinned to revision 8 so prior negotiation
vectors retain their meaning; revision 9 has a separate ABI 1.6 core snapshot.
`python3 -m unittest conformance.suites.core.test_controller_capability` passes
129 tests. Follow-up review preserved ABI 1.2's singular context on
single-source routes; only a multi-source route with a present credential list
requires the ABI 1.6 array. The spec candidate is committed locally at
`1a6d8b17a5648444d4183239435e6ebd10055fe8` on
`controller-migration/a49-credential-context`. It still needs Rust, Python SDK
and host interop before it can serve as a K-media contract handoff. A broader
`python3 -m unittest discover -s conformance/suites/core` ran 301 tests and
found one unrelated existing failure:
`test_native_roundtrip.NativeRoundTrip.test_dropping_adapter_fails_reject`,
where the deliberately faulty round-trip adapter fails its ordinary
`source-recovery` expectation. Re-running that test alone reproduces it; the
focused capability-contract suite still passes.
The source M0 replay also completed with `capture.py --check` reporting
`M0 fixtures up to date`; current source fixture SHA-256 values are
`catalog.json` `ff64c86e671a81228b94a085cf0601d5be279381327dc47737e23be143d6ba84`,
`hls.json` `66e11f80c61883f6dc9f89561b296535a7c5a302bee264eccc6b517fb43e906f`,
and `coverage.json` `b8909cd9dc4de028fd27d0fa645e063e5d9429f1b7d66008925bd4f47af9e0fb`.
K-media copied fixture/provenance refresh and sign-off remain pending; the
video-streams behavior gate remains blocked by the ABI-host mismatch and stale
route fixture recorded above.

**Video-streams behavior-gate reproduction (2026-12-16 07:00 UTC):** In the
consumer worktree `controller-migration/r-video-streams-media-probe` at
`343aa5cc4`, `cargo test --manifest-path ozma-video-streams/Cargo.toml --test
behaviour manifest_is_the_contract_plus_listed_deltas -- --nocapture` fails on
the assertion that the copied `fixtures/contract-manifest.json` equals the
current generated video-streams manifest. The route-set identities match
(51 routes), but `streams.node_id.hls.filename.read` differs: the generated
route declares `forward.content_types` `application/vnd.apple.mpegurl` and
`video/mp2t` and has `forward.headers.keep: []`; the copied fixture has no
`content_types` and keeps `content-type`. In that same worktree,
`ozma-capability/src/client.rs` declares `CLIENT_MINOR = 4`, while the
video-streams manifest declares ABI minor 5. The Rust manifest validator
checks feature gates only through ABI 1.4 in `ozma-capability/src/manifest.rs`.
The fixture correction is localized to the consumer's copied contract; the ABI
1.5 host support needs the B1 host owner. Neither K-media sign-off nor the
video-streams behavior gate is cleared by this reproduction.

The current Python reference parity suites were rerun against this worktree:
`pytest -q tests/unit/controller/test_media*.py
tests/unit/controller/test_jellyfin*.py tests/unit/controller/test_sharing.py
tests/unit/controller/test_wg_peering.py controller/tests/test_voice_catalog.py
controller/tests/test_voice_jellyfin.py controller/tests/test_voice_pending.py
controller/tests/test_voice_seerr.py controller/tests/test_voice_sequences.py
tests/unit/test_routing` passed **1,037 tests** in 147.03 seconds on the latest
recheck. This
refreshes Python unit evidence only; it does not qualify Rust worker parity,
provider/receiver gates, or the stale generated media contract.

**Current media-probe branch recheck (2026-12-16 07:00 UTC):** In
`/applications/data/projects/ozma-wt/ozma-media-probe`, branch
`controller-migration/l-media-probe` is committed at `2be96c6ee`. A fresh
`cargo test --manifest-path ozma-media-probe/Cargo.toml` passed 11 unit tests
and 7 integration tests; one real-file test is ignored by default because it
requires ffmpeg, ffprobe and libaom-av1. GPU-order vectors, including the
environment-independent PCI-order predicate and NVENC matching, passed. The
ignored `probes_a_real_10_bit_av1_file_and_reads_its_rfc6381_header` test was
then run separately and passed on this commit. The SDK ABI 1.6 candidate's
focused conformance suite also passes 129 tests after adding single-source
singular-context compatibility. These local qualifications do not clear the
consumer behavior gate or make K-media artifacts current.

**L-media-probe requalification (2026-12-15):** On the committed
`controller-migration/l-media-probe` branch (`14991a7a0`),
`cargo test --manifest-path ozma-media-probe/Cargo.toml` passed 11 unit tests
and 7 integration tests, with only the real-media test intentionally ignored.
Running `probes_a_real_10_bit_av1_file_and_reads_its_rfc6381_header` separately
with `--ignored` passed. This rechecks the pure `needs_pci_order` predicate,
stable `gpu_order` exports, M0 probe vectors, and the actual 10-bit AV1/RFC 6381
path. It does not close the generated media-library API/provenance mismatch or
qualify Rust media parity; K-media remains unsigned and `R-media.impl` remains
gated on the ABI 1.5 credential context and formal B1 handoff. The same
checkpoint's `python3 docs/media-migration/m0/capture.py --check` replay passed
with `M0 fixtures up to date`, confirming the current sanitized auth, fallback,
reopen, expiry, and provider fixtures still reproduce byte-for-byte.

**M0 compatibility dynamic-path expansion (2026-12-15):** I extended the
sanitized Python-reference capture for `MEDIA-JF-OZMA-FALLBACK` to 34
canonical/`/emby` path variants covering item suffix handlers, user
views/items, artwork index bounds, PlaybackInfo, direct streams, malformed
item/play-session/HLS-session/asset components, and encoded or double-encoded
path separators. Each variant is probed with a controller JWT, trusted
WireGuard source, valid `X-Emby-Token`, and valid MediaBrowser Authorization:
136 total requests, all denied with 401/403/404 and no media data. Statuses are
recorded by principal in `coverage.json`; across all variants, the controller
JWT returned 401/403/404 (10/2/22), WireGuard returned 401/403/404 (14/12/8),
and all 68 valid MediaBrowser header requests returned 401 on the unmatched
path shapes. `capture.py --check` passes. The current source digests are
`catalog.json` `879f46ca8a269a38b2f4c7d1a0cbe1f33d89bf1c4ab0060c0eefd575fc3dfe19`
and `coverage.json`
`bf201f794fa73c05cad2728440fbd5c535cc0a630939f19bba040225c8269ee7`, both at
inventory hash
`f1c5021806f7c2fcc98ee5a10deddd07df59c7c36042c3ae66db1ac95d483b07`.
Kiro should recopy those two files into `capabilities/media/fixtures/m0/`,
refresh their provenance digests and byte counts, and regenerate the coverage
and K-media artifacts. The full provider-failure intersections and arbitrary
path-value space remain open; these 34 cases cover the identified path-shape
partitions.

**Virtual-output harness cleanup and repeat (2026-12-15):** The
`scripts/qualify_virtual_media_output.sh` exit cleanup now removes the generated
media directory as well as stopping the capture and unloading the temporary
audio sink; its success message no longer points to an artifact directory
that has already been removed. A repeat passed: Xvfb captured the expected
640×360 frame region at 255.0/255, the virtual sink measured 439.67 Hz at RMS
14,188.2, and mpv's 59 A/V samples had 7.1 ms p95 and 12.0 ms maximum drift.
After exit, the temporary sink was absent and the `/tmp/ozma-av-virtual.*`
directory count was unchanged, confirming this run left no temporary media or
capture files. This covers a synthetic local virtual output only; it does not
qualify provider playback or a hardware receiver.

**Jellyfin source-loss M0 vectors (2026-12-16):** The catalog capture now
removes the fake provider's local source mapping after issuing a valid scoped
credential, then checks `PlaybackInfo` and direct-stream requests across
canonical and `/emby` paths with both MediaBrowser credential forms. All eight
return HTTP 404 without media bytes. This covers source-resolution failure for
both compatibility handlers; provider HTTP failures and the remaining failure
intersections stay open. `capture.py --check` passes with 919 catalog cases.
The updated `catalog.json` SHA-256 is
`876feba17b73c4193b30c64a75cd8a96cac57ed97482a505fe2b74e65f078694` and
`coverage.json` is
`be4d2e3c1b7ccc1e7bcebdc9621db20b3c2f742a815b1129c6097df53a486e4c`.
Kiro should refresh these copied fixture digests and provenance in the
generated media artifacts.

**Negative artwork-index fallback vectors (2026-12-16):** Added `image_index`
`-1` for the canonical and `/emby` indexed artwork routes. Across controller
JWT, trusted WireGuard, and both valid MediaBrowser header forms, all eight
requests return 401/404 without artwork or other media content. The dynamic
fallback matrix now has 36 variants and 144 probes; `capture.py --check`
passes with 927 catalog cases. Updated SHA-256 values: `catalog.json`
`7fecf0c38fd64edd006519fb4616a944757318443f6e06fdb2050787b09fb850` and
`coverage.json`
`5d52a41dc84e152edfdb34d5e3a90b47d88afe39a5e6e96841be37202e6fb08c`.
These are invalid-value representatives, not exhaustive arbitrary path
values. Kiro must refresh their copied fixture digests and provenance.

**Jellyfin HLS packaging-failure vectors (2026-12-16):** M0 now forces the
compatibility HLS packager to fail after `PlaybackInfo` reserves its session.
Canonical and `/emby` POST routes with both MediaBrowser credential forms all
return HTTP 503; the fixture also verifies the reservation count and package
staging tree return to their pre-request state. This covers a synthetic FFmpeg
failure and cleanup path, not actual hardware encoder failure. The full M0
replay and `--check` pass at 931 catalog cases and 36 dynamic-path variants
(144 fallback probes). Current source digests are `catalog.json`
`94e7708dd8141068b1341dea2743230e9cf763368a4f9f7eb4c9980087625e34` and
`coverage.json`
`a87117fac200ef801d211c256e5f8ee4aade67aa77002c8dd224eecca0da9258`.
Kiro should refresh copied fixture files and provenance. `MEDIA-HLS-PACKAGING`
remains open for durable asynchronous jobs and compatibility polling above the
300-second route limit.

**Jellyfin PlaybackInfo probe-failure vectors (2026-12-16):** M0 now forces
the media probe to fail during `PlaybackInfo`. Both canonical and `/emby`
routes with `X-Emby-Token` and MediaBrowser `Authorization` return HTTP 404,
and the fixture asserts that no playback session is created. This is distinct
from source-resolution failure and the later HLS packaging failure. Full M0
replay and `--check` pass with 935 catalog cases. `catalog.json` remains at
`ce86173a49e35890685297c7e489d4b60c6b0a7e3214c69a272434af8d9a51b8`;
`coverage.json` is now
`6f5395fa99f8fe71a3c1fa3c6af4462e4aedbc0435a59d7cbf6581c17d040dee`.
Kiro should refresh these copied fixtures and provenance.

**PlaybackInfo limit-failure rollback (2026-12-16):** Code review found that
`PlaybackInfo` issued a stream ticket before creating the playback session; a
session-limit response left the unreturned ticket active, and HLS attempts also
left their package and reservation. Added `revoke_stream_ticket` and a shared
rollback path for session-limit and session-store errors. M0 now runs the real
HLS package step, forces a session-limit result on canonical and `/emby`
routes with both MediaBrowser header forms, and verifies HTTP 429, a revoked
ticket, no HLS reservation, and no package tree. Four vectors pass. The focused
compatibility suite passed 5 tests, and `capture.py --check` passes with 939
catalog cases. Latest SHA-256 values: `catalog.json`
`1225dd5e881c2464c48764216dfb18d4932a4b1d3ff884faf875c4ee778544ce` and
`coverage.json`
`be2366e22f9dce8c9fde9882f1253eedc0ef111bbe8a402e474f06b11cec1be1`.
Kiro should refresh fixture copies and provenance. This does not close the
remaining provider-failure matrix or K-media sign-off.

**PlaybackInfo session-store failure rollback (2026-12-16):** Added the
matching SQLite session-store failure case, which exercises the 503 cleanup
branch as well as the 429 limit branch. Both fail after a real HLS package is
published; all eight canonical/`/emby` requests across both credential forms
revoke the unpublished ticket and remove the HLS reservation and package.
`capture.py --check` passes with 943 catalog cases. Current digests:
`catalog.json`
`ac175603394a5b8a7f5d1fd1e747e5422f7586b4c860ec0a9fc7d190e4790415` and
`coverage.json`
`5d076a77912c9fdaa7aa7977f8e723531d220870ca5d6771333a7a66aa8d586d`.
`capture.py` is now SHA-256
`e2cc3114aaeacad4abacf0f617217322235bdbf1b4edaed3e0696ecbeccd9c98` (242,324
bytes), and the unchanged M0 README is
`e3e3ed170dc70d3a63eec2e730621e7dd8b2ef66271cdc855d8c568b78c3de6c` (13,290
bytes). Kiro should recopy the latest catalog/coverage and refresh all four
capture, README, catalog, and coverage provenance entries in the generated
media artifacts.

**PlaybackInfo ticket-creation failure rollback (2026-12-16):** Added HLS
ticket-capacity and ticket-store failures after package publication. Across
canonical and `/emby` `PlaybackInfo` with both credential forms, capacity
returns 429 and store failure returns 503; all eight vectors confirm the HLS
session and package are removed. The 951-case capture passes `--check`. Current
hashes: `catalog.json`
`d0654cb2d19531870bcb40cdeadf897ab8ab5a17af1863e0bfe25905b529df52`,
`coverage.json`
`d6cabc318411a3f471bb4695e4a979281006709d47bbdf2f8bd6fc747d0a1d50`, and
`capture.py`
`b39ebf0fd0f26d788f456e454f1e4ff4035bb70e7b7b61e2fda13767512d9bdd` (246,061
bytes). Kiro needs to refresh fixture copies and all corresponding provenance
entries.

**Kiro library-edge follow-up (2026-12-16):** The requested shared-library
surface is present on `controller-migration/l-media-probe` at
`14991a7a0`. Its public `gpu_order` module exports `uses_nvenc`,
`ffmpeg_command_uses_nvenc`, `needs_pci_order`, and
`nvenc_child_environment`; the crate root also re-exports these helpers. The
pure `needs_pci_order(encoder, command)` predicate decides whether PCI ordering
is needed without copying or inspecting process environment. The README
records that `uses_nvenc`'s ASCII case-insensitive `_nvenc` suffix check
matches Python `str.casefold()` for FFmpeg encoder identifiers. The crate test
suite passes (10 unit, 7 integration; one hardware-dependent test ignored).
Kiro can regenerate the media library record and remove the temporary
whole-capability `video-streams` requirement after the generated API includes
this surface and validates; generated `capabilities/` files remain
Kiro-owned. The main-checkout `controller/stream_router.py` NVENC child
environment hunk is ours (`env=nvenc_child_environment(command=cmd)`); please
preserve it while merging the separate `fix/legacy-security-2` changes.

**Video-streams Rust port update (2026-12-16):** Kiro reports the standalone
video-streams port at `controller-migration/r-video-streams`, commit
`a0790a45d`. That commit does not yet depend on `ozma-media-probe`; the
separate review candidate `controller-migration/r-video-streams-media-probe`
(`343aa5c`) does. The shared library branch already satisfies the requested
stable `gpu_order` API: `uses_nvenc`, `ffmpeg_command_uses_nvenc`,
`needs_pci_order`, and `nvenc_child_environment` are public both through the
module and crate root. `needs_pci_order` decides NVENC use without copying the
process environment, and the README explains that `uses_nvenc`'s ASCII
case-insensitive suffix check matches Python `str.casefold()` for FFmpeg
encoder names. Keep the media/video-streams dependency on this standalone
library. Kiro owns regeneration of the media manifest and blocker snapshot;
after the generated library declaration includes the complete `gpu_order`
surface and exact-symbol validation passes, remove media's whole-capability
`video-streams` requirement. The generated requirement is not confirmed
removed yet. The modified `controller/stream_router.py` hunk in this checkout
is ours and supplies `nvenc_child_environment(command=cmd)` to the FFmpeg
child; preserve it when integrating the legacy security fixes.

**Current generated-artifact recheck (2026-12-16):** The media capability files
in the main checkout have not yet caught up with that library handoff.
`capabilities/media/manifest.json` still declares
`org.ozma.controller.video-streams` and has no `gpu_order` entry in its library
record; its Jellyfin routes still use singular `credential`. The adjacent
`SIGNOFF.md` is A4.7/revision 7/ABI 1.4, while `contract.md` identifies A4.8,
and the README says sign-off is pending. This confirms that the earlier
historical K-media review passage above is not the current generated state.
`capability_map.py --check` fails on changed inventory fields, and
`manifest_gen.py --check --cap media` reports the live controller tree prefix
`a814f95a279d` against A3 prefix `f1c5021806f7`. I did not edit the
Kiro-owned `capabilities/` or generator files. Kiro still needs to regenerate
A3/K-media from the current inventory, add and validate the full `gpu_order`
library API, remove the served video-streams requirement, revise ordered
multi-credential context, and regenerate the fixture provenance before
sign-off. The shared library branch itself is committed and its 11 unit and 7
integration tests pass (one hardware-dependent test ignored).
I fetched `origin`; `main` remains 0 commits ahead/behind. The clean Kiro
artifact worktree is still at `ab161a7c4`, and its `SIGNOFF.md` and manifest
have the same A4.7/A4.8 mismatch, served video-streams requirement, and
singular credentials described above; no newer generated handoff is available.

**Migration check recheck (2026-12-16):** Re-ran the read-only checks against
the live checkout. `python3 docs/media-migration/m0/capture.py --check` passes
with “M0 fixtures up to date.” `capability_map.py --check` still fails because
`controller_inventory_sha256` differs from A3, and
`manifest_gen.py --check --cap media` still reports live tree prefix
`a814f95a279d` versus A3 `f1c5021806f7`. The continuous viewer-sync monitor
remains live (PID 2453448); its report is at 274 observations through
`2026-12-15T20:15:58Z` with no failure,
and the next full-scan target remains `2026-12-16T14:10:29Z`. These checks
confirm that M0 source fixtures are current while A3/K-media regeneration and
the daily viewer full scan remain outstanding.

**M0 route-derived dynamic path matrix (2026-12-16):** Extended the capture
generator to derive malformed UUID, session, artwork index/type, preference,
and asset values from every protected Jellyfin route template that accepts a
dynamic path parameter. It now covers 320 distinct path/value variants and
1280 response probes across controller JWT, trusted WireGuard, and both valid
MediaBrowser header forms. All return only 401/403/404 with no media data.
A separate query-shape pass probes five malformed or unknown user-ID classes
across all 22 user-query aliases under both MediaBrowser header forms: 220
responses, all HTTP 404. The PlaybackInfo body matrix adds the same five
classes across canonical and `/emby` aliases and both MediaBrowser forms: 20
responses, all HTTP 404. Regeneration and `capture.py --check` pass at 2363
catalog cases. Current
source digests are `catalog.json`
`7506fee69cd35e082eb32deec4dabd6367ec5f04b5a519df6d165ef6a91d3e27`,
`coverage.json`
`c63dbbf51a2ec414110c033d2a67ca3a895f240ac82bf1b355f843d7907280c2`, and
`capture.py`
`6175baaee2aa1c355eae81ad89af51b881e3156a1bf8697bb9309da6507d977a`. A new
32-case HLS asset-path matrix supplies valid scoped playback tickets while
probing canonical and `/emby` aliases: encoded traversal and unlisted paths
are denied before serving with 401, a syntactically valid but missing asset
returns 404, and replacing an allowed segment with an outside-root symlink
returns 404 without exposing sentinel content. A second probe replaces the
entire package directory with an outside-root symlink and also returns 404.
After restoration, both segment and package-root probes return the same
59,972 media bytes as before for all four alias/credential combinations.
The Python compatibility regression covers both symlink cases and byte-for-byte
restoration, and tests malformed PlaybackInfo body user IDs under both
MediaBrowser header formats; `python3 -m pytest -q
tests/unit/controller/test_jellyfin_compat.py` passes (5 tests). The K-media
copies and provenance remain stale; Kiro must refresh them. Other body-shape
intersections and provider-specific route fallback remain open, so this
broadens but does not close `MEDIA-JF-OZMA-FALLBACK`.

**L-media-probe verification (2026-12-16):** Re-ran the standalone crate in
its committed `controller-migration/l-media-probe` worktree (`14991a7a0`). The
default suite passes 11 unit tests and 7 integration tests, with the real AV1
integration test skipped by its default `ignored` marker. Running that ignored
qualification separately also passes: the local FFmpeg/ffprobe pipeline
probes a real 10-bit AV1 file and reads its RFC 6381 codec header. This
reconfirms the stable `gpu_order` API and actual media-probe path on the
current worktree; it does not qualify the capability boundary or clear the
unsigned K-media/cutover gates.

**Continuous viewer-sync qualification still running (2026-12-16):** The same
monitor process (PID 2453448) remains active in `hrtimer_nanosleep`. Its report
has 274 complete observations, zero fresh items, and no failure; the latest
observation is `2026-12-15T20:15:58Z`. The daily full-scan target is
`2026-12-16T14:10:29Z`, so the report remains `passed: false` while the next
full scan is pending. Continue polling this same process through the target
and require that scan to complete before closing this qualification. Recheck
the report and process handle before treating any observation timeout as a
terminal result.

**M0 session-event body matrix and Kiro coordination (2026-12-16):** The
deterministic capture now includes 96 strict body-shape and unknown-identifier
probes across `Playing`, `Progress`, and `Stopped`, canonical and `/emby`
aliases, and both MediaBrowser header forms. The malformed/missing cases
return 422 and unknown item/session IDs return 404; these cases do not produce
media bytes. `python3 docs/media-migration/m0/capture.py` followed by
`python3 docs/media-migration/m0/capture.py --check` passes, with 2,471
catalog cases. Current source fixture digests are `catalog.json`
`e06be2f1d367878f4b881e26eb6f794e2f24df8320a5cfa36e8f4bf30442e164`,
`hls.json` `66e11f80c61883f6dc9f89561b296535a7c5a302bee264eccc6b517fb43e906f`,
and `coverage.json`
`e4c99d6a96a17cddd966dee986680b81fb07dbf58cae2eed384dcecd5273cc1b`; the
capture generator digest is
`fd89d035632a1513e7c331c8067aa8ad660c9df476097191720f1842da8bd6d4`.
Kiro should copy these updated fixtures and provenance into generated K-media
artifacts; those files remain Kiro-owned.

**PlaybackInfo body-shape matrix (2026-12-16):** Added and replayed 20 more
canonical and `/emby` PlaybackInfo requests using both MediaBrowser header
forms: missing, list-valued, or string-valued `DeviceProfile`, list-valued
`EnableDirectPlay`, and object-valued `EnableTranscoding`. All returned HTTP
422 and left the active playback-session set unchanged. The focused Jellyfin
compatibility suite passes 5 tests. `capture.py --check` passes at 2479
catalog cases. Current
source SHA-256 values are catalog
`e06be2f1d367878f4b881e26eb6f794e2f24df8320a5cfa36e8f4bf30442e164`, coverage
`e4c99d6a96a17cddd966dee986680b81fb07dbf58cae2eed384dcecd5273cc1b`, and
capture
`fd89d035632a1513e7c331c8067aa8ad660c9df476097191720f1842da8bd6d4`. The
copied capability fixtures remain stale and Kiro should refresh them with the
rest of A3/K-media; no generated capability file was edited.

The latest review of `controller-migration/l-media-probe` confirms the crate
is already committed at `14991a7a0`, exports stable `gpu_order` APIs including
the pure `needs_pci_order` predicate, and documents the ASCII case-insensitive
`uses_nvenc` suffix behavior. The environment predicate takes no environment
map and does not inspect or copy process environment; `nvenc_child_environment`
is a separate helper for runners that construct child environments. The
video-streams integration candidate
`controller-migration/r-video-streams-media-probe` (`343aa5cc4`) consumes
`uses_nvenc` and `needs_pci_order` from that shared crate. Kiro can now declare
the complete `gpu_order` library surface and remove media's whole-capability
video-streams requirement after artifact regeneration and B5 validation.
The local `controller/stream_router.py` GPU-order hunk is ours and should be
preserved when Kiro's `fix/legacy-security-2` changes are integrated; it only
passes the PCI-order child environment when an FFmpeg command selects NVENC.

**Longer synthetic HLS-stall qualification (2026-12-16):** Added
`--prolonged-stall-seconds` to
[`qualify_native_media_controller_browser.py`](../scripts/qualify_native_media_controller_browser.py)
and ran it with a 20-second delayed segment. Chromium 159.0.8154.6 / Hls.js
recovered from that successful-but-delayed segment plus HTTP 503, connection
reset, and timeout; playback advanced beyond 7.5 seconds, the durable session
remained active, and the full integrated run completed. The run also verified
controller restart/resume, track switching, subtitle rendering, fatal manifest
and transport-stream cleanup, and authorization denial after grant revocation
(117 successful media API responses of 130). `python3 -m py_compile` and
`git diff --check` pass for the qualifier and plan. This extends the prior
12-second synthetic delay result; it is not a real network impairment test or
a household-network / physical receiver qualification.

**Isolated packet-level HLS impairment (2026-12-16):** Added the repeatable
[`qualify_hls_netem_recovery.py`](../scripts/qualify_hls_netem_recovery.py)
qualifier. It serves a synthetic 24-second H.264/AAC HLS asset from a rootless
Podman network namespace and uses the shipped Hls.js 1.7.5 bundle with its
production buffer settings in Chromium 159.0.8154.6. Linux `netem` applied
180 ms delay, 50 ms jitter, 1% configured packet loss, and a 160 kbit/s egress
rate for five seconds to the container loopback path. The qdisc counted 96,945
bytes sent during impairment; playback advanced from 2.022 to 8.032 seconds,
with two waiting events and no fatal HLS errors. The mode-600 aggregate report
is
[`report.json`](</home/matt/.config/ozma/media-qualification/evidence/hls-netem-recovery-2026-12-16/report.json>).
This verifies client recovery over a kernel-shaped local TCP path; it does not
simulate the household LAN topology, establish that a packet was dropped in
this short sample, or qualify a physical receiver.

**Deterministic packet-loss recovery (2026-12-16):** Re-ran the same qualifier
with `--loss-percent 100 --impairment-seconds 2`. The loopback qdisc counted
one dropped packet while 62,878 bytes traversed the impaired path. Hls.js
resumed playback from 2.035 to 8.053 seconds with two waiting events and no
fatal error. The mode-600 report is
[`report-blackout.json`](</home/matt/.config/ozma/media-qualification/evidence/hls-netem-recovery-2026-12-16/report-blackout.json>).
The run proves recovery after an observed packet drop on this isolated path; it
does not model a full household outage or a physical receiver. A 5% random-loss
attempt observed no drops during its short window and was rejected by the
qualifier's drop-counter assertion, so that run is not counted as passing
evidence.

**Observed 5% random packet-loss recovery (2026-12-16):** Re-ran the isolated
qualifier for 10 seconds at 5% loss with seed `20261217`. The loopback qdisc
recorded two drops while 199,128 bytes traversed the impaired path. Chromium
159.0.8154.6 with Hls.js 1.7.5 advanced playback from 2.036 to 8.043 seconds,
reported three waiting events, and had no fatal HLS errors. The mode-600 report
is
[`hls-netem-recovery-5pct-2026-12-16-2321.json`](</home/matt/.config/ozma/media-qualification/evidence/hls-netem-recovery-5pct-2026-12-16-2321.json>),
SHA-256 `4ac81d95de9a6e23b4e083d3a8a7d2dd081401a88109c0ddd0aff7058e86bc9a`.
The temporary container was removed after the run. This qualifies the seeded
isolated 5% profile; household network topology and physical receivers remain
open.

**Observed 10% random packet-loss recovery (2026-12-16):** Ran a second seeded
profile for 10 seconds at 10% loss (`20261218`). The isolated qdisc counted
five drops across the container's loopback and host-facing interfaces, with
164,129 bytes sent over loopback during impairment. Chromium 159.0.8154.6 with
Hls.js 1.7.5 advanced from 2.031 to 8.034 seconds, had three waiting events,
and reported no fatal HLS errors. The mode-600 report is
[`hls-netem-recovery-10pct-2026-12-16-2322.json`](</home/matt/.config/ozma/media-qualification/evidence/hls-netem-recovery-10pct-2026-12-16-2322.json>),
SHA-256 `9e0f3b6e0624061d04149dcaa8c75255e71d4fd5291ea3052cc5940e8ae558a3`.
The temporary container was removed. This broadens isolated packet-loss
evidence; household network and physical receiver qualifications remain open.

**Sustained 10% packet-loss recovery (2026-12-16):** Extended the isolated
10% profile to 20 seconds with seed `20261219`. The loopback qdisc recorded
three dropped packets while 320,605 bytes traversed it during impairment.
Playback advanced from 2.029 to 9.984 seconds with four waiting events and no
fatal HLS errors. The mode-600 report is
[`hls-netem-recovery-10pct-20s-2026-12-16-2324.json`](</home/matt/.config/ozma/media-qualification/evidence/hls-netem-recovery-10pct-20s-2026-12-16-2324.json>),
SHA-256 `047bbcdc32257a361e7d67e15f08afa52acf317b05cec09e96303d9e7e1c5666`.
The temporary container was removed. This adds sustained isolated recovery
evidence, not household-topology or physical-receiver acceptance.

**Five-second packet-blackout recovery (2026-12-16):** Extended the isolated
profile to 100% loss for five seconds with seed `20261220`. The loopback qdisc
recorded four dropped packets and 62,878 bytes of traffic during the blackout.
Chromium 159.0.8154.6 with Hls.js 1.7.5 advanced from 2.037 to 8.044 seconds,
reported two waiting events, and had no fatal HLS errors. The mode-600 report is
[`hls-netem-recovery-blackout-5s-2026-12-16-2326.json`](</home/matt/.config/ozma/media-qualification/evidence/hls-netem-recovery-blackout-5s-2026-12-16-2326.json>),
SHA-256 `6df996e7f237b2d34ad5276eb9d46ae3814f69ccf4e6596267436c465e52c318`.
The temporary container was removed. This demonstrates recovery from an
observed five-second packet blackout on the isolated path; it does not qualify
a household network or physical receiver.

**Ten-second packet-blackout recovery (2026-12-16):** Extended the 100% loss
profile to ten seconds with seed `20261221`. The qdisc recorded nine dropped
packets across loopback and the host-facing interface. Hls.js reported two
nonfatal waiting/stall events and playback advanced from 2.033 to 8.040 seconds
after impairment ended, with no fatal errors. The mode-600 report is
[`hls-netem-recovery-blackout-10s-2026-12-16-2329.json`](</home/matt/.config/ozma/media-qualification/evidence/hls-netem-recovery-blackout-10s-2026-12-16-2329.json>),
SHA-256 `b67585dd0dde3d2e64d0534d9ace179d3b63a8510fc7c2ee89984bf8ebd8a983`.
The qualifier now treats observed qdisc drops as sufficient impairment proof
for a 100% blackout, where zero delivered bytes are expected; partial-loss
profiles still require delivered traffic. The playback recovery and drop
requirements remain enforced. The temporary container was removed. This is
isolated-path evidence, not household-network or receiver acceptance.

**Twenty-second packet-blackout recovery (2026-12-16):** Extended the 100%
loss profile to 20 seconds with seed `20261222`. The qdisc recorded 16 dropped
packets across loopback and the host-facing interface. Playback resumed from
2.028 to 8.033 seconds after restoration, with two waiting events and no fatal
HLS errors. The mode-600 report is
[`hls-netem-recovery-blackout-20s-2026-12-16-2331.json`](</home/matt/.config/ozma/media-qualification/evidence/hls-netem-recovery-blackout-20s-2026-12-16-2331.json>),
SHA-256 `6409e508ee68956016b81e5de3bbcf1f876d585c45121cb93837d78021a8c76a`.
The temporary container was removed. This demonstrates recovery from a
20-second packet blackout on the isolated client path; household-network and
physical-receiver acceptance remain separate.

**Thirty-second packet-blackout recovery (2026-12-16):** Ran the maximum
supported 100% loss interval with seed `20261223`. The qdisc recorded 26
dropped packets across loopback and the host-facing interface. Playback
resumed from 2.043 to 8.056 seconds, with two waiting events and no fatal HLS
errors. The mode-600 report is
[`hls-netem-recovery-blackout-30s-2026-12-16-2335.json`](</home/matt/.config/ozma/media-qualification/evidence/hls-netem-recovery-blackout-30s-2026-12-16-2335.json>),
SHA-256 `dba68d33aa018f26c645b8706ef477da0a13f92a83a64d151eaa318196ad9c40`.
The temporary container was removed. This verifies recovery at the qualifier's
maximum blackout interval on an isolated path; it does not represent a
household network or physical receiver.

**Shared video-streams candidate test recheck (2026-12-16):** The probe crate
passes 11 unit and 7 integration tests (one hardware-dependent real AV1 test
is ignored by default). In `controller-migration/r-video-streams-media-probe`
(`343aa5cc4`), the 21 video-streams unit tests pass and 6 of 7 behavior tests
pass. `manifest_is_the_contract_plus_listed_deltas` fails because its checked
fixture is contract minor 3, while the current generated
`capabilities/video-streams/manifest.json` is contract minor 5 and already
contains the `media-http` resource and core minimum minor 4. This is generated
contract fixture drift, not a probe-library API failure; Kiro should refresh
the candidate fixture and deltas from the current K-video-streams contract
before treating the video-streams integration candidate as qualified. The
candidate's local media-probe dependency and all other behavior tests remain
usable for review, but the suite is not fully green.

**Current K-video-streams ABI 1.5 host gap (2026-12-16):** I refreshed only the
isolated Rust candidate's contract fixture and manifest from the current
generated video-streams manifest and made its `media-http` delta idempotent.
The manifest parity test now passes. The full behavior suite then exposed a
host parser/runtime gap: `ozma-capability` rejects
`routes[].forward.content_types` as an unknown field, although the generated
K-video-streams contract labels this ABI 1.5 / A4.8 (`EDGE-FORWARD-CTYPE`)
field for the HLS route. The 21 unit tests pass, but 6 behavior tests now fail
at manifest loading for this reason. Kiro needs the matching Rust manifest
schema and edge-forward runtime support before the Rust video-streams
candidate can qualify against the current generated contract. This is a
controller-host dependency; it does not change media's shared-library
boundary or clear K-media's sign-off gate. Candidate fixture/manifest/test
updates are uncommitted on the isolated review branch pending that host
support.

**Consumer/host retest (2026-12-16):** In the same isolated worktree,
`cargo test --manifest-path ozma-video-streams/Cargo.toml --no-run` compiles
the Rust video-streams consumer against the committed shared probe crate.
The full test command passes all 21 unit tests and the manifest parity test,
then fails the other six behavior tests because the B1.2 host schema still
rejects `forward.content_types`. No video-streams or host files were changed
for this recheck. The candidate is not qualified until the host implements the
accepted ABI field and the behavior suite passes.

**Migration retest after probe handoff (2026-12-16):** Fetched `origin`; this
checkout remains 0 commits ahead/behind `origin/main`. Re-ran the committed
probe crate tests from `controller-migration/l-media-probe` (`14991a7a0`): all
11 unit and 7 integration tests pass, including the pure environment-free
`needs_pci_order` API and Python M0 vectors. The isolated
`controller-migration/r-video-streams-media-probe` candidate now includes
uncommitted updates for the current contract minor 5 manifest and behavior
fixtures. Its manifest parity test passes and all 21 unit tests pass, but six
of seven behavior tests still fail when the B1.2 host rejects
`routes[].forward.content_types` (`expected errors, headers, pass_typed`). This
keeps the Rust video-streams consumer unqualified; the required next change is
in the shared host schema/runtime and belongs to Kiro's host work.

Replayed the current Python baseline with
`python3 docs/media-migration/m0/capture.py --check`; all 2,619 cases remain
current (`M0 fixtures up to date`). The capture emitted only the known
`mnemonic` fallback and live Jellyfin-search warnings; fixture replay passed.

The live viewer-sync monitor remains active (PID 2453448). Its protected
report now contains 278 completed observations through
`2026-12-15T20:19:59Z`, with no failure, zero fresh viewer items, and the
full-scan watermark still `2026-12-15T14:10:29Z`; the next qualifying scan is
not due until `2026-12-16T14:10:29Z`. Keep the 24-hour viewer-scoped gate open
until that scan completes and the monitor passes. The A3 inventory and media
manifest checks remain stale (`capability_map.py --check` reports the changed
`controller_inventory_sha256`; `manifest_gen.py --check --cap media` reports
live tree `a814f95a279d` versus A3 `f1c5021806f7`). K-media is still unsigned;
its generated multi-credential contract, fixture provenance, `gpu_order`
library declaration, and removal of the served video-streams requirement are
Kiro-owned follow-ups. No R-media implementation or cutover gate is cleared.

**A4.8 edge-forward host handoff (2026-12-16):** The current SDK candidate
`/applications/data/projects/ozma-wt/sdk-a48` and generated
`capabilities/video-streams/manifest.json` define the required behavior for
`forward.content_types`; this is broader than accepting a new JSON field. On
the B1.2 Rust host, the concrete gaps are `ozma-capability/src/manifest.rs`
(`Forward`, forward-policy validation, and ABI feature admission),
`ozma-capability/src/edge_rules.rs::edge_forward`, and
`ozma-capability/src/host.rs::Host::edge_forward`. Implement A4.8 revision 8
semantics from the SDK contract: allow 1–16 distinct lowercase `type/subtype`
values without parameters or wildcards; reject collision with added
`content-type` or `x-content-type-options`; for forwarded node bodies require
exactly one content type whose normalized media type is listed, then emit the
listed value without node parameters; otherwise return 502
`node_content_type_rejected` without the body. 204/304 carry no content and
need no type. Every answer on a route using the field, including edge errors,
gets `x-content-type-options: nosniff`. Passed typed JSON errors must use
`application/json` at every ABI, regardless of node headers. Admission must
require ABI 1.5 for the field so an older core cannot pass an unchecked type.
The current video-streams HLS route allows
`application/vnd.apple.mpegurl` and `video/mp2t`, with no kept node headers.
The Rust candidate already updates its manifest and fixture accordingly;
retarget its behavior suite at the host patch and require all seven tests to
pass before calling the consumer qualified. This is a proposed host handoff;
the media branch and Kiro-owned host/artifact files remain untouched.

**Legacy stream-router security merge note (2026-12-16):** Rechecked Kiro's
`fix/legacy-security-2` at `028fe2476`. It contains the route validation,
output confinement, and URL-password redaction changes. The main checkout's
`controller/stream_router.py` delta is only ours: import
`nvenc_child_environment` and pass `env=nvenc_child_environment(command=cmd)`
to FFmpeg subprocess creation. The import/spawn changes touch nearby hunks;
merge the security commit while retaining this child-only PCI-order behavior.
No security-branch changes have been applied to the main checkout here.

**Native delivery and principal-isolation fixtures (2026-12-16):**
Extended M0 for `POST /api/v1/media/offers/{offer_id}/content-ticket` and
`GET /api/v1/media/offers/{offer_id}/content`: viewer Bob's attempts to issue a
ticket for Alice's offer and fetch its bytes both return HTTP 403. For Alice,
the same byte route returns HTTP 404 without media bytes when the provider
source mapping is unavailable or the source file's bytes no longer match its
readiness digest; the source is restored after the changed-file probe. The
acquisition API now lists a real accepted Alice fixture record while the same
work query for Bob returns an empty list, proving the principal-scope filter.
Seven more configured-principal reads (catalog library access, offer
selection/tracks, progress, placement jobs/policies and optimization policies)
return HTTP 403 for Bob. Bob receives empty 200 responses for Alice's
acquisitions, workflow jobs and watchlist, confirming those APIs scope lists
instead of rejecting another named viewer. Bob also gets HTTP 403 when trying
to create or close Alice's HLS session, play Alice's offer, or write playback
progress, with no HLS build, receiver call, or progress mutation. The full
capture now has 2,637 cases, and
`python3 docs/media-migration/m0/capture.py --check` passes. Current source
digests are `catalog.json`
`517fe34a387bbe61401ce48eed945781227b23303b2685cbd47f3adae8bef425`,
`coverage.json`
`2ee4292dc87e0fef89ab2a6e4ed06a9560ce685636dd6dade38dd6a5cba48c5a`, and
`capture.py`
`93f37ec143be1111788f82b890972baef22b611450c8559996154cf004b1bce8`.
Kiro must recopy the changed catalog and coverage fixtures into K-media and
refresh their provenance during artifact regeneration; the generated media
copies remain Kiro-owned and were not edited.

**Provider-failure API fixtures (2026-12-16):** Added two deterministic M0
captures through the real FastAPI routes. A synthetic Seerr `SeerrError` from
`GET /api/v1/media/discovery/seerr` returns sanitized HTTP 503, and a synthetic
provider exception from `GET /api/v1/media/search` returns sanitized HTTP 502;
neither response includes the injected private error detail. The full catalog
fixture now has 2,639 cases, and
`python3 docs/media-migration/m0/capture.py --check` passes. Current SHA-256
values are `catalog.json`
`9b71494d400190586cda5d50fe7ef3401b53aece7bd5659404d73aab920ad08d`,
`coverage.json`
`4f9780b4443b58edf10cbcd9480597a182b11c02d642b2664a608556054fecb8`, and
`capture.py`
`b9a8f5d285f45d1abef6573de01e48fc5bd853f3357161f3ce0cf6209cb7f014`. Kiro
must recopy the updated catalog fixture and refresh its provenance in the
generated K-media artifacts; no Kiro-owned files were changed. The focused
API/provider regression command
`python3 -m pytest -q tests/unit/controller/test_media_router_api.py
controller/tests/test_voice_seerr.py` passes all 43 tests.

**Partial media-search provider failure (2026-12-16):** Extended M0 through
the real `MediaRouter` and `/api/v1/media/search` route. Jellyfin raises a
synthetic transport failure while Kodi returns the matching Solaris item; the
API responds HTTP 200 with that usable result, `complete: false`, and
`unavailable_providers: ["jellyfin"]`. The fixture therefore distinguishes a
partial provider outage from both a complete search failure and a no-match.
The full capture now has 2,640 cases, and `capture.py --check` passes. Current
SHA-256 values are `catalog.json`
`efb0180d45a58d65599cd96bb2da11e1c2dae56b38f2894c31b4561326f7e9c8`,
`coverage.json`
`51023d845c5c624aee9ee6ff1a1eba4a880e9567a491ec7133c94b10b720f055`, and
`capture.py`
`e7bed4739ff58ef4eeb208d48d72c3cfedbc9f95bf3d4098d81aa10a307db10b`. Kiro
must recopy the updated catalog and coverage fixtures and refresh generated
provenance; no Kiro-owned artifacts were changed. Added a focused API
regression for preserving available results and provider status;
`python3 -m pytest -q tests/unit/controller/test_media_router_api.py` passes
all 13 tests.

**Viewer-sync monitor current snapshot (2026-12-16):** Rechecked the same live
monitor at PID `2453448`; it is still running. Its protected report has 340
complete observations through `2026-12-15T21:21:59Z`, no failure, zero fresh
items, and a maximum observed poll gap of 60.349 seconds. The last completed
full scan remains `2026-12-15T14:10:29Z`; the target next scan is
`2026-12-16T14:10:29Z`, so the 24-hour qualification has not passed yet.
Continue observing this process and require the scheduled full scan before
closing the viewer-sync gate.

**HLS cleanup regression recheck (2026-12-16):** The focused HLS package
cleanup/confinement and API startup-wiring suites pass 12 tests:
`python3 -m pytest -q tests/unit/controller/test_media_hls.py
tests/unit/controller/test_media_runtime_wiring.py`. The startup cleanup path
also remains covered by the M0 persisted-index reopen fixture. This verifies
local expired-package cleanup and startup wiring; it does not close the Rust
lease-fencing or single-owner recovery requirements.

**HLS readiness polling client probe (2026-12-16):** Extended
[`qualify_native_media_controller_browser.py`](../scripts/qualify_native_media_controller_browser.py)
to make the first HLS `master.m3u8` request return HTTP 503 with
`Retry-After: 1`, then serve the same URL successfully. Chromium 159.0.8154.6
with the shipped Hls.js bundle retried the master (the recorded statuses were
exactly 503 then 200), loaded the ready package, and played through the
existing transient segment failures and 12-second segment stall. The complete
integrated controller run exited successfully
(114 successful media API responses of 128), including HLS restart/resume,
track switching, grant revocation, and fatal-manifest/segment cleanup. The
qualifier SHA-256 is
`d814577e9eb6256fb43dc6ecdcbb38f86f12e7726cc943b6f7c1e34ceb42c189`; Python
compilation and `git diff --check` pass. This shows the shipped Hls.js client
can retry a pending master URL. It does not prove the pinned Jellyfin Web or
Jellyfin Media Player behavior, nor a durable asynchronous packaging worker or
fenced restart recovery; `MEDIA-HLS-PACKAGING` remains open.

**Full Python reference regression recheck (2026-12-16):** Ran the documented
media, Jellyfin, sharing, WireGuard, voice, media-router, and routing suite:
`python3 -m pytest -q tests/unit/controller/test_media*.py
tests/unit/controller/test_jellyfin*.py tests/unit/controller/test_sharing.py
tests/unit/controller/test_wg_peering.py controller/tests/test_voice_catalog.py
controller/tests/test_voice_jellyfin.py controller/tests/test_voice_pending.py
controller/tests/test_voice_seerr.py controller/tests/test_voice_sequences.py
controller/tests/test_media_router.py tests/unit/test_routing`. All 1,071
tests passed in 116.76 seconds. This requalifies the Python reference; it does
not establish Rust worker parity or clear the generated-contract and B1 gates.

**Earlier gate recheck (2026-12-16; superseded by current status above):** Replayed the deterministic M0 capture;
`python3 docs/media-migration/m0/capture.py --check` passes with all 2,640
cases current. The controller inventory verifier still fails because
`controller_inventory_sha256` differs from the A3 snapshot, and
`manifest_gen.py --check --cap media` still reports live tree prefix
`a814f95a279d` against A3 `f1c5021806f7`; these generated-artifact updates
remain Kiro-owned. The same viewer-sync process (PID `2453448`) is live with
382 observations through `2026-12-15T22:04:11Z`, no recorded failure, and no
full scan since `2026-12-15T14:10:29Z`; the required next scan is due at
`2026-12-16T14:10:29Z`. It currently reports two fresh provider items.

**Video-streams shared-probe candidate recheck (2026-12-16):** The review
worktree `controller-migration/r-video-streams-media-probe` has pending
minor-5 manifest and contract-fixture edits. Its 21 unit tests pass, but
`cargo test --manifest-path ozma-video-streams/Cargo.toml` fails all seven
behavior tests: six cannot admit video-streams contract ABI 1.5 on the B1.2
test core, which serves ABI 1.4; the manifest consistency test also finds
`forward.content_types` and forwarded-header differences between the current
generated manifest and the bundled contract fixture. I left those in-progress
candidate edits untouched. The candidate is not qualified against the current
host; Kiro needs an ABI 1.5 host and synchronized generated fixture before
video-streams consumes the shared probe in a validated contract run. Media's
generated manifest/sign-off is still stale and retains the whole-capability
video-streams requirement, so this does not clear the K-media or R-media
implementation gate.

I launched Jellyfin Media Player 1.12.0 under Xvfb using its saved
qualification viewer session against Jellyfin on loopback. The separate
`--remote-debugging-port 18767` form did not open CDP; the supported
`--remote-debugging-port=18767` form with
`QTWEBENGINE_REMOTE_DEBUGGING=18767` did, and CDP confirmed client version
1.12.0. Subsequent native playback and HLS retry results are recorded below.

The documented full Python reference regression command was rerun against this
checkout; all 1,071 tests passed in 117.84 seconds. This confirms the current
Python baseline and does not clear the Rust parity or migration gates.

**Pinned Jellyfin Media Player HLS transcode replay (2026-12-16):** With the
working CDP launch on port `18766`, replayed
`qualify_real_av1_jellyfin_media_player.py --force-video-transcode` using the
protected qualification credentials and the retained AV1 candidate. Jellyfin
Media Player `1.12.0` selected its native MPV player; PlaybackInfo returned
HTTP 200 and one HLS transcode source with H.264 video, and the client advanced
playback. The qualifier also completed its seek, pause, resume, and stop checks.
Its protected report is
`/home/matt/.config/ozma/media-qualification/evidence/real-media-optimization-2026-12-15/jellyfin-media-player-native-av1.json`
(mode `0600`, SHA-256
`b07c91527232e92b21f627f6af2e0511f884f631d3c9811a05639e8ca1fc069d`). The
temporary indexed item was deleted with HTTP 204, the viewer search returned
zero matches, and the qualification root is empty. This exercises real pinned
client HLS playback against Jellyfin's own transcoder; it does not inject a
pending-manifest response or exercise Ozma's HLS package route, so the retry
and durable-job gates remain open.

**Pinned JMP pending-master response (2026-12-16):** Added the opt-in
`--inject-first-hls-master-503` mode to
[`qualify_real_av1_jellyfin_media_player.py`](../scripts/qualify_real_av1_jellyfin_media_player.py)
and the loopback-only [`jmp_hls_retry_proxy.py`](../scripts/jmp_hls_retry_proxy.py).
The qualifier forces the real AV1 sample through an H.264 HLS source, rewrites
the final native-player URL to the proxy, returns one `503` with
`Retry-After: 1` and `Cache-Control: no-store` for the master, then forwards any
retry to Jellyfin. On Jellyfin Media Player `1.12.0`, the proxy recorded only
`[503]` over a 30-second wait: no manifest retry, no forwarded segment, and no
playback advancement. The protected report is
`/home/matt/.config/ozma/media-qualification/evidence/real-media-optimization-2026-12-16/jellyfin-media-player-native-av1-20261216T090230.json`
(mode `0600`, SHA-256
`049d3d71f02d87b79ac338326578f77507ef6b180e319f37301b105dc39739f7`). Cleanup
deleted the temporary indexed item with HTTP 204, found zero viewer matches,
and left the qualification root empty. However, the deployed controller's
viewer catalog still contains two fresh Jellyfin cache rows whose titles match
the temporary AV1 qualification prefix, while Jellyfin returns no matching
items. I left the live index and continuous sync process untouched; verify the
scheduled full scan reconciles those rows before treating catalog cleanup as
complete. This is a client behavior test against Jellyfin's own HLS transcode
route, not Ozma's HLS route. It demonstrates that
JMP's native MPV path does not recover from the proposed pending-master 503;
do not rely on that status for asynchronous readiness. Preserve synchronous
PlaybackInfo behavior for this client unless a readiness response is qualified
to completion. Durable fenced job recovery remains unimplemented, and
`MEDIA-HLS-PACKAGING` stays open.

**Pinned JMP HTTP 200 event-playlist probe (2026-12-16):** Extended the
loopback proxy with an opt-in event-playlist mode and reran the pinned
Jellyfin Media Player `1.12.0` native MPV qualification against the retained
AV1 sample forced through H.264 HLS. JMP fetched the synthetic master twice
and requested an empty `EXT-X-PLAYLIST-TYPE:EVENT` playlist with no media
segments once; this response does not qualify as a valid readiness playlist.
JMP did not poll it or advance playback within 30 seconds. The
protected report is
`/home/matt/.config/ozma/media-qualification/evidence/real-media-optimization-2026-12-16/jellyfin-media-player-native-av1-20261216T091254.json`
(mode `0600`, SHA-256
`eaa05e95d88b0ad3165e0d99fc1bcacc10e6d7c7feea0fcfc36574d7b04f3111`). The
temporary Jellyfin item was deleted with HTTP 204, the viewer search returned
zero matches, and the qualification root is empty. This rejects the tested
empty EVENT playlist as a readiness signal for this client profile; it does
not qualify an EVENT playlist containing a waiting segment or any Ozma-owned
package route. `MEDIA-HLS-PACKAGING` remains open.

**Pinned JMP nonempty EVENT playlist probe (2026-12-16):** Repeated the
qualification with the proxy serving a nonempty, growing HLS EVENT playlist:
the first response contained one actual segment from Jellyfin's ready HLS
variant, and later responses would contain the completed playlist. JMP
requested the master twice, the EVENT playlist once, and one media segment;
it did not reload the playlist for more segments. Playback advanced only to
2.858 seconds, then the qualifier's seek to 8 seconds failed. The protected
report is
`/home/matt/.config/ozma/media-qualification/evidence/real-media-optimization-2026-12-16/jellyfin-media-player-native-av1-20261216T093013.json`
(mode `0600`, SHA-256
`4916a2dfa7b495be34759a7f32a4ef1ce7e72af316a062d9937c4df0618e9b9b`). The
temporary item was deleted with HTTP 204, the viewer search returned zero
matches, and the qualification root is empty. This shows the client can
consume the first segment but does not establish playlist refresh or
continuation after readiness; asynchronous preparation remains incompatible
with this tested native-player path. Preserve synchronous PlaybackInfo for
JMP and keep `MEDIA-HLS-PACKAGING` open pending a different client-compatible
design and durable fenced recovery.

**Viewer-sync monitor recheck (2026-12-16):** The same deployed monitor
process (PID `2453448`) is still running with no failure. Its protected report
has 409 complete observations through `2026-12-15T22:31:18Z`, a maximum poll
gap of 60.349 seconds, and two fresh catalog rows. The last full scan was
`2026-12-15T14:10:29Z`; the next is due at or after
`2026-12-16T14:10:29Z`. The 24-hour worker gate is still pending. Leave the
monitor and live index alone; wait for its scheduled reconciliation and verify
those rows are removed before closing catalog cleanup.

**Physical Kodi AV1 startup/seek sample (2026-12-16):** Repeated the pinned
1,920×1,080 AV1 Sintel candidate on the lounge Kodi 21.3 receiver, using the
one-file LAN server and its normal playback path. Five `Player.Open` runs
reached advancing position readback in 1,648.7, 1,561.6, 625.5, 681.8, and
593.8 ms (p95 1,648.7 ms); five seeks to 10, 18, 26, 34, and 42 seconds
reached position readback in 82.6–180.3 ms (p95 180.3 ms). Kodi fetched
35,911,672 bytes over 35 requests, and cleanup returned it to idle and stopped
the server. The mode-600 report is
`/home/matt/.config/ozma/media-qualification/evidence/real-media-optimization-2026-12-16/kodi-physical-av1-playback-20261216T091915.json`
(SHA-256
`26c65616b6db6dda6d1d4201cf9756da84c4246192cbe7b3215dae14b04f9ebc`). The
qualifier now writes timestamped reports so repeats preserve earlier evidence.
These readings are receiver position proxies, not first rendered frame or
correctly rendered seek presentation; the plan's startup/seek acceptance
targets therefore remain open. Kodi did not expose stream details or decoded
frame/audio capture in this run.

**Physical Kodi AV1 frame comparison (2026-12-16):** Repeated the same
hash-pinned candidate with the protected SSH screenshot path enabled. Kodi
displayed its fullscreen video window at 3840×2160; the captured frame was
1,362,557 bytes (SHA-256
`cb3e502c4509ce6d4f45978de7a39dd479113dbf57e83838d2af6d297de4b0a3`). A
downscaled screenshot comparison against 16 source frames from 5–9 seconds
found its nearest reference at 5.75 seconds with mean absolute RGB error
1.731/255. This provides evidence that the receiver rendered the expected
source picture. Five opens reached advancing position readback in
1,641.4, 1,574.0, 579.4, 640.1, and 1,532.7 ms (p95 1,641.4 ms); five seeks
to 10–42 seconds returned matching positions in 75.2–167.5 ms (p95 167.5 ms).
Kodi fetched 35,265,870 bytes over 36 requests. Cleanup returned it to idle,
stopped the server, restored the screenshot setting, and removed the remote
frame. Protected mode-600 report:
`/home/matt/.config/ozma/media-qualification/evidence/real-media-optimization-2026-12-16/kodi-physical-av1-playback-20261216T093813.json`
(SHA-256
`1598394825e528442a3c9ae091cd5bff9f37e90fcb16a25799429c87fe45dfda`). The
mode-600 screenshot is stored beside it. This strengthens the rendered-frame
evidence but does not establish decoder selection, audio, HDR signaling,
accurate seek presentation, or the plan's startup latency target; those gates
remain open.

**Viewer-sync monitor progress (2026-12-16 22:39 UTC):** PID `2453448` remains
alive. Its report now contains 433 complete observations through
`2026-12-15T22:55:24Z`, has no failure, and records a maximum poll gap of
60.349 seconds. Two fresh rows remain at snapshot revision 99; the last full
scan was `2026-12-15T14:10:29Z`, and the next is targeted for
`2026-12-16T14:10:29Z`. The required 24-hour viewer-scoped reconciliation has
not happened yet (`passed: false`). Keep the monitor and live index untouched
until that scan runs and removes both rows.

**M0 and generated-copy recheck (2026-12-16 22:40 UTC):**
`python3 docs/media-migration/m0/capture.py --check` passes with “M0 fixtures
up to date.” Current source SHA-256 values are catalog
`efb0180d45a58d65599cd96bb2da11e1c2dae56b38f2894c31b4561326f7e9c8`, HLS
`66e11f80c61883f6dc9f89561b296535a7c5a302bee264eccc6b517fb43e906f`, coverage
`51023d845c5c624aee9ee6ff1a1eba4a880e9567a491ec7133c94b10b720f055`, and
Jellyfin sync
`8e83975b50503bdfa7737fb4d8dedce4d97474d52b9155e8a5a28f1a51c811ad`. The
copies in `capabilities/media/fixtures/m0/` are stale for catalog
(`af468ae531504bf9e1a818ac7d2ca0d8982f28d56aaea8923108fcd26058b069`),
coverage (`5f65c279f93a31a2a5550f149bcc2a01e9fcc126b4d02b9506e30b35cebe5f78`),
and Jellyfin sync
(`ba424abf00439c9be9ba4e5294edbd0d426f6b10b52bd42527ceee5c6497e48a`); HLS
matches. I left these Kiro-owned generated copies untouched.
`capability_map.py --check` still reports changed `controller_inventory_sha256`
and differing outputs; `manifest_gen.py --check --cap media` still requires A3
regeneration (live inventory prefix `a814f95a279d`, A3 prefix
`f1c5021806f7`). Neither K-media sign-off nor Rust implementation is unblocked.

**Physical Kodi visible-frame startup timing (2026-12-16):** Updated
`qualify_real_av1_kodi_receiver.py` to capture screenshots during each startup,
compare them to decoded frames from the pinned AV1 source, and reject the
source's black opening frames as evidence of visible playback. Five runs on
Kodi 21.3 each captured a nonblack fullscreen frame matching source imagery
between 1.25 and 1.5 seconds; mean RGB error was 1.27–1.93/255. The p95 from
`Player.Open` acknowledgement to Kodi's screenshot action capturing a verified
frame was 2,868.6 ms. This capture-action measure is an upper bound because the
screenshot poll itself adds delay; it exceeds the 2-second startup target and
does not prove the actual first-frame time met it. The frame-transfer p95 was
3,807.7 ms and is not used as the playback latency. Position-readback p95 was
1,650.8 ms; seek-position-readback p95 was 105.0 ms, still a proxy for correct
seek presentation. All five screenshots were mode 0600. Kodi returned to idle,
the one-file server stopped, the original screenshot setting was restored, and
the remote capture directory was removed. Protected report:
`/home/matt/.config/ozma/media-qualification/evidence/real-media-optimization-2026-12-16/kodi-physical-av1-playback-20261216T094828.json`
(SHA-256
`c645e09930da7a6ae2e3dff9a136bc62659cf3f608399a995ec46e342ad86808`, mode
0600). The 2-second direct-play startup gate remains unresolved pending a
measurement of first correct presentation with lower observer overhead.

**Physical Kodi AV1 startup sample expansion (2026-12-16):** Extended the
qualifier to 20 opens, separated screenshot request start from response, and
used the nearest-rank p95 calculation. All 20 screenshots were nonblack
fullscreen frames that matched the pinned source at 1.25–1.5 seconds (mean RGB
error 0.71–1.93/255); black opening frames are rejected. The p95 from
`Player.Open` acknowledgement to screenshot-request start was 2,522.1 ms and
to request completion was 2,537.5 ms; 5 of 20 requests started after 2 seconds.
The position-readback p95 was 1,632.3 ms and seek-position-readback p95 was
168.8 ms. Kodi returned to idle and all screenshot/server cleanup checks
passed. Report:
`/home/matt/.config/ozma/media-qualification/evidence/real-media-optimization-2026-12-16/kodi-physical-av1-playback-20261216T095331.json`
(SHA-256
`58f9480f1258940dedefbb7c2cd87563dfdb0569c8ed57d212c4c610bbfd454d`, mode
0600). The screenshot request interval closely brackets the physical capture;
its p95 exceeds 2 seconds, leaving the direct-play startup gate open.

**Kodi AV1 decoder trace (2026-12-16):** Read the receiver's Kodi log for the
same 20-startup run and retained only sanitized decoder-selection and filter
error lines. All 20 starts logged `dav1d AV1 decoder by VideoLAN`; Kodi's
`CDVDVideoCodecDRMPRIME::FilterOpen` also logged 40 setup errors (`Function
not implemented (-38)` and `Invalid argument (-22)`). The physical AV1 images
therefore demonstrate software dav1d playback on this receiver, not hardware
AV1 decoding. Protected mode-600 trace:
`/home/matt/.config/ozma/media-qualification/evidence/real-media-optimization-2026-12-16/kodi-av1-decoder-trace-20261216T095331.txt`
(SHA-256
`b08bd19e2d53a83d8d8d0c7c0319318c1706e2d62ca4a8d7770cbc4f7212a4e1`); the
summary report is
`/home/matt/.config/ozma/media-qualification/evidence/real-media-optimization-2026-12-16/kodi-av1-decoder-trace-20261216T095331.json`
(SHA-256
`d67163a796f715881408b38c170246e8217785b889d9d7f2055ed69cd5c10c05`). This
does not change the separate successful GTX 1660 SUPER NVENC transcode
qualification, but it limits this Kodi AV1 result to software decode.

**Video-streams shared-library candidate recheck (2026-12-15 22:57 UTC):**
Ran `cargo test --manifest-path ozma-video-streams/Cargo.toml` in the existing
`controller-migration/r-video-streams-media-probe` worktree. All 21 unit tests
passed; all 7 behavior tests failed. The edited manifest and fixture declare
contract minor 5 / ABI 1.5, but the candidate's local B1.2 test host serves ABI
1.4, which rejects admission. `manifest_is_the_contract_plus_listed_deltas`
also fails its bundled-manifest comparison. The candidate already has
uncommitted Kiro changes to its manifest, fixture, and behavior test; I left
them untouched. This candidate remains unqualified for video-streams' own
release. It does not gate media cutover through a served video-streams
capability: the later completed `ozma-media-probe` API replaces that contract
edge once Kiro validates the generated media library record and removes the
whole-capability requirement.

**Shared media-probe API for video-streams (2026-12-16):** The standalone
`ozma-media-probe` library is committed on
`controller-migration/l-media-probe` at `14991a7a01dbf8af366c757a956ba9bc82f01527`
(`feat(media): add standalone media probe library`). Its crate root exposes
`pub mod gpu_order` and re-exports `uses_nvenc`,
`ffmpeg_command_uses_nvenc`, `needs_pci_order`, and
`nvenc_child_environment`; these paths are the stable public surface for the
video-streams consumer. `needs_pci_order` is the environment-free predicate
for callers that construct child environments themselves. The
`uses_nvenc` docs specify that its ASCII case-insensitive suffix check matches
Python `casefold().endswith("_nvenc")` for FFmpeg's ASCII encoder names. The
library commit is already present and clean in its dedicated worktree; the
untracked copy in the main checkout is not the commit source. Kiro can now
remove media's whole-capability video-streams requirement in the generated
manifest and record the library dependency, after validating the consumer
against this crate. The main checkout's `controller/stream_router.py` change
is ours: it only supplies child PCI ordering to FFmpeg and is unrelated to
Kiro's security fix; retain both sets of edits when merging that fix.

**Kiro video-streams follow-up (2026-12-16):** Kiro reports the independent
Rust video-streams port complete on `controller-migration/r-video-streams`
(`a0790a45d`), but it does not yet consume `ozma-media-probe`. Keep the
existing stable `gpu_order` exports and environment-free NVENC predicate in
the probe crate; the `uses_nvenc` ASCII casefold note is already documented.
The probe crate is committed on `controller-migration/l-media-probe`
(`14991a7a0`). Kiro should integrate that library, then remove media's
whole-capability `video-streams` requirement only after regenerated media
artifacts declare the complete library API and validate successfully. The
modified `controller/stream_router.py` hunk in this checkout is ours: it only
sets the FFmpeg child PCI ordering environment. It is separate from Kiro's
pending local-file/output-path and password-redaction security fix; preserve
both when merging that fix.

**Shared video-streams consumer recheck (2026-12-16):** In
`controller-migration/r-video-streams-media-probe` at `343aa5cc4`,
`cargo test --manifest-path ozma-video-streams/Cargo.toml` compiles both crates
against the committed probe library. All 21 Rust unit tests pass; all 7
behavior tests fail. Six cannot admit the contract because it requires ABI
1.5 while the current B1.2 host at `ab753a4e5` serves 1.4. The remaining
`manifest_is_the_contract_plus_listed_deltas` test reports bundled manifest
parity failure. Kiro's fixture, manifest, and behavior-test edits remain
uncommitted in that worktree and were not changed. The consumer is not yet
qualified, but this does not invalidate the standalone media-probe crate.

**Generated K-media recheck (2026-12-16):** Read-only inspection of the
current `capabilities/media/SIGNOFF.md` and `manifest.json` contradicts the
expected library-edge refresh: sign-off is still blank and explicitly records
A4.7 / ABI 1.4 with singular `context.credential`; the manifest still
requires `org.ozma.controller.video-streams` and has no library declarations.
The generated M0 catalog and coverage copies remain stale at
`af468ae531504bf9e1a818ac7d2ca0d8982f28d56aaea8923108fcd26058b069` and
`5f65c279f93a31a2a5550f149bcc2a01e9fcc126b4d02b9506e30b35cebe5f78`,
respectively; HLS still matches at
`66e11f80c61883f6dc9f89561b296535a7c5a302bee264eccc6b517fb43e906f`.
Therefore the new video-streams port report does not clear K-media, the
multi-credential SDK/host contract, or the Rust media cutover gate. Kiro must
regenerate and validate these artifacts, include the complete `gpu_order`
library API and direct-stream fallback vectors, and remove the served
video-streams requirement before sign-off. These generated files are
Kiro-owned and were not edited.

**K-media generator check recheck (2026-12-16):** In the Kiro-owned
`controller-migration/artifacts` worktree at `e797dcafd`,
`python3 tools/controller_migration/capability_map.py --check` fails because
the generated inventory fields `controller_files`,
`controller_inventory_sha256`, and `ozma_head` are stale. The read-only
`manifest_gen.py --check --cap media` also fails because the live controller
tree hash differs from its A3 snapshot (`df0b107838e5` vs `f1c5021806f7`)
and it says `routing.probe.probe_av1_rfc6381_codec` is not a top-level
definition. Inspection showed the artifacts worktree's tracked
`controller/routing/probe.py` has no such top-level definition, while the
modified main checkout does (`controller/routing/probe.py:31`) and the
committed Rust crate re-exports it from `ozma_media_probe`. The check is
correct for the stale source tree it reads; the A3 source snapshot must be
refreshed to include the current controller implementation before this API can
be declared. Do not sign off or remove the served video-streams requirement
until Kiro regenerates the A3 inventory from the intended controller tree,
aligns the library API with that tree, includes the full `gpu_order` API,
refreshes M0 fixture provenance, and passes both checks. These files remain
Kiro-owned and unedited.

**Current-tree generator comparison (2026-12-16):** Repeated the same
read-only checks in the main working tree, which has the current uncommitted
media sources. There, `capability_map.py --check` reports only the stale
`controller_inventory_sha256` field; `manifest_gen.py --check --cap media`
reports only that the live tree hash `a814f95a279d` differs from its A3 hash
`f1c5021806f7`. It does not report the `probe_av1_rfc6381_codec` symbol as
missing, confirming that failure belongs to the older artifacts worktree's
source snapshot. The next Kiro action is to regenerate the A3 inventory from
the current source tree (or sync that tree into the artifacts worktree), then
regenerate and validate K-media there. I did not run a generator that writes
Kiro-owned files.

**Routing regression and video-streams handoff recheck (2026-12-16):** The
focused `pytest -q tests/unit/test_routing` run completed with 635 passed in
19.61 seconds. The committed probe crate remains clean at
`controller-migration/l-media-probe` (`14991a7a0`) and already supplies the
stable `gpu_order` exports, environment-free `needs_pci_order` predicate, and
ASCII `casefold()` compatibility note for `uses_nvenc`. Kiro's completed
video-streams port is on `controller-migration/r-video-streams` (`a0790a45d`);
its README still documents an internal GPU-order implementation, so consuming
the committed probe and validating the generated media library edge remain
follow-up work. Kiro-owned manifests and capability requirements were not
edited. Viewer-sync PID `1167325` remains active with 77 polls, no reported
failure and a 60.233-second maximum gap, but its watermark is still
`2026-12-15T14:10:29Z`; the scheduled full scan and the minimum 24-hour
observation have not completed. Keep both the generated K-media sign-off and
the viewer-scoped sync gate open.

**Video-streams Rust port qualification (2026-12-16):** Ran
`cargo test --manifest-path ozma-video-streams/Cargo.toml` in the completed
`controller-migration/r-video-streams` worktree at `a0790a45d`. Compilation
and all 22 unit tests pass; six of seven behavior tests pass. The remaining
`manifest_is_the_contract_plus_listed_deltas` fails because the bundled
`fixtures/contract-manifest.json` is not the current contract. This port still
uses its internal `src/media_probe.rs` implementation and does not depend on
`ozma-media-probe`. It therefore does not qualify the shared library edge or
permit Kiro to drop media's generated `video-streams` requirement before the
manifest is regenerated and validated. Kiro-owned port files were not edited.

**M0 source-fixture recheck (2026-12-16):** Re-ran
`python3 docs/media-migration/m0/capture.py --check`; it completed with
“M0 fixtures up to date.” The runner emitted the expected missing-`mnemonic`
fallback and Jellyfin search-failure warnings before replay completed. This
confirms the current source fixtures remain deterministic; the copied K-media
fixtures and provenance are still stale and Kiro-owned.

**Video-streams lint/format qualification (2026-12-16):**
`cargo clippy --manifest-path ozma-video-streams/Cargo.toml --all-targets --
-D warnings` passes on `controller-migration/r-video-streams`. The corresponding
manifest-scoped `cargo fmt -- --check` fails with formatting diffs across
video-streams source and tests. The whole-repository formatter also reports
diffs in linked SDK and other workspace crates, so I did not apply formatting
or modify Kiro's port. Rust formatting remains outstanding for the video-
streams release candidate.

**Independent M0 and probe-library qualification recheck (2026-12-16):**
`python3 docs/media-migration/m0/capture.py --check` completed successfully
with “M0 fixtures up to date.” It emitted the expected missing-`mnemonic`
fallback and two intentional Jellyfin provider-failure warnings. In the
committed `controller-migration/l-media-probe` worktree, `cargo test
--manifest-path ozma-media-probe/Cargo.toml` passed all 18 active tests (11
unit and 7 integration); one real-media test remains ignored because it
requires a local FFmpeg/libaom build. These checks qualify source fixture
replay and the current library API; they do not refresh copied K-media
fixtures, close the SDK credential gap, or pass media cutover. The same
viewer-sync monitor remains live at PID `1167325`: 40 complete polls, no
failure, maximum gap 60.225 seconds, and the last observation still sees the
previous full-scan watermark. Its scheduled next full scan and 24-hour
minimum observation remain outstanding.

**HLS package and runtime-wiring regression recheck (2026-12-16):** Ran
`pytest -q tests/unit/controller/test_media_hls.py
tests/unit/controller/test_media_runtime_wiring.py`; all 12 tests passed in
6.36 seconds. This rechecks package/session behavior and runtime startup/cleanup
wiring after the HLS recovery changes. It does not close the contract's
long-running HLS job timeout mismatch or fenced lease recovery.

**Reference workflow/delivery regression recheck (2026-12-16):** Ran
`pytest -q tests/unit/controller/test_delivery_offers.py
tests/unit/controller/test_media_delivery.py
tests/unit/controller/test_media_workflow.py`; all 46 tests passed in 5.09
seconds. This rechecks the Python reference offer grants, delivery decisions,
workflow/job transitions, and their failure handling for future Rust parity.
It is unit evidence and does not qualify live provider mutations or receiver
playback. The continuous viewer-sync monitor remains active with 53 polls,
no failure, and its previous full-scan watermark.

**Reference migration/recovery regression recheck (2026-12-16):** Ran
`pytest -q tests/unit/controller/test_media_migration.py
tests/unit/controller/test_media_migration_runtime.py`; all 22 tests passed
in 2.74 seconds. This rechecks migration planning, durable progress, restore,
and runtime recovery behavior in the Python reference. It does not replace
deployed two-centre migration evidence or B1 fenced-owner hand-off and rollback
qualification.

**Optimization and placement reference regression recheck (2026-12-16):** Ran
`pytest -q tests/unit/controller/test_media_optimization.py
tests/unit/controller/test_media_optimization_worker.py
tests/unit/controller/test_media_placement.py
tests/unit/controller/test_media_placement_worker.py`; all 70 tests passed
in 11.43 seconds. These cover optimization admission/execution and placement
budgeting/recovery in the Python reference. They do not establish sustained
capacity or broader source × transform × receiver acceptance. The continuous
viewer-sync monitor remains active at PID `1167325` with 57 polls, no failure,
and the prior full-scan watermark.

**Broad Python media/Jellyfin regression recheck (2026-12-16):** Ran
`pytest -q tests/unit/controller/test_media_*.py
tests/unit/controller/test_jellyfin_*.py
tests/unit/controller/test_delivery_offers.py`; all 296 tests passed in
79.22 seconds. This sweeps the current Python reference media, Jellyfin
compatibility/catalog, workflow, recovery, delivery, optimization, and
placement modules as a parity baseline. Unit tests do not satisfy the separate
live provider/receiver gates or the blocked Rust capability migration.

**Real-source NVENC virtual-output requalification (2026-12-16):** Added
`--evidence-dir` to `scripts/qualify_real_source_nvenc_virtual_output.py` so a
new run can preserve earlier protected artifacts instead of overwriting its
legacy fixed directory. `py_compile` passed. The rerun pinned the GTX 1660
SUPER as index 0 by UUID `GPU-e88e2536-789f-8b56-b2c0-db9e1197497b`, used
NVDEC plus `h264_nvenc`, and observed FFmpeg on that UUID. FFprobe confirmed
854×480 H.264/AAC output; mpv played it to Xvfb and a temporary virtual audio
sink, captured 1,769,472 bytes of audio (RMS 3,205.49), measured A/V sync
max 15 ms, and completed seek/pause/resume. The system default sink stayed
unchanged, and NeMo remained running on the 1660 SUPER. Mode-600 evidence:
[`report.json`](</home/matt/.config/ozma/media-qualification/evidence/real-source-nvenc-virtual-output-2026-12-16-run-2/report.json>).
This qualifies one pinned real source on this build; it does not establish
sustained capacity or broader source/receiver coverage. The continuous
viewer-sync monitor remained healthy at 62 polls with a 60.229-second maximum
gap and its previous full-scan watermark.

**Catalog/index regression and upstream check (2026-12-16):** The current
Jellyfin adapter and index suites pass: `pytest -q
tests/unit/controller/test_jellyfin_catalog.py
tests/unit/controller/test_media_index.py` reports 85 passed. `git fetch
origin` completed; `origin/main` remains `d6e7d6537`, identical to this
checkout's base. The Kiro-owned artifacts worktree also remains unchanged at
`e797dcafd`; its K-media SIGNOFF is blank and its manifest still requires
served video-streams without an `ozma-media-probe` library entry. No
Kiro-owned migration artifacts were edited.

**Jellyfin compatibility route coverage check (2026-12-16):** The focused
reference suites `pytest -q tests/unit/controller/test_jellyfin_compat.py
tests/unit/controller/test_jellyfin_auth.py` pass (10 passed). An AST
inventory of the 87 route decorators in `controller/jellyfin_compat.py`
matches all 87 distinct compatibility route identities captured in the M0
catalog fixture. The fixture also has two extra HLS path-template variants
(`{asset_path}` and `{asset_path:path}`) for each alias, so all 89 captured
compatibility identities are accounted for. This confirms handler inventory
coverage; it does not close handler-specific response parity or K-media
sign-off. The continuous viewer-sync process remains active at PID `1167325`
with 51 polls, no failure, and the previous full-scan watermark. The
Kiro-owned artifacts worktree is still at `e797dcafd`; its media manifest
still requires `org.ozma.controller.video-streams` and declares no library
edge.

**M0 compatibility credential-matrix audit (2026-12-16):** Replayed
`python3 docs/media-migration/m0/capture.py --check` successfully (`M0
fixtures up to date`). Parsed the fixture to validate auth-source coverage:
each of the 74 protected routes has two valid MediaBrowser credential-form
cases (148 total), one invalid-token denial (401), a controller-JWT-without-
MediaBrowser denial (401), and three trusted-WireGuard cases (no token,
invalid `X-Emby-Token`, invalid MediaBrowser Authorization), all 401. The
other 148 invalid-token header cases also return 401 across those 74 routes.
The 13 public routes have controller-JWT, WireGuard, and invalid-token cases
that all remain public (200). The four HLS asset aliases deliberately reject
MediaBrowser-only authorization and require a scoped playback ticket. Thus
credential-source denial/fallback coverage spans the full captured route
inventory; handler-specific authorization and response parity, K-media
contract corrections, and generated-fixture freshness remain open.

**Live controller Seerr discovery join (2026-12-16):** Ran
`scripts/qualify_live_seerr_discovery_api.py` with the private qualification
credentials. A temporary index completed viewer-scoped Jellyfin sync (zero
visible items); the authenticated controller route returned HTTP 200 with a
joined projection and exactly one Seerr match for `movie:tmdb:10378` (Big Buck
Bunny), with `availability=not_checked` and zero viewer-catalog matches. The
report confirms `provider_modified: false`; the temporary index was removed.
Mode-600 evidence:
[`live-seerr-discovery-api-2026-12-16.json`](</home/matt/.config/ozma/media-qualification/evidence/live-seerr-discovery-api-2026-12-16.json>).
AppState logged that it could not read the protected node-token store; this
route did not depend on that store. This qualifies the live discovery join,
not request fulfilment or receiver playback.

**Live Seerr scoped discovery recheck (2026-12-16 23:41 AEDT):** The read-only
`scripts/qualify_live_seerr_scoped_discovery.py` run found exactly one Seerr
search result for Big Buck Bunny (TMDB 10378), verified the Seerr user is
linked to the configured Jellyfin viewer, and received HTTP 200 from the
viewer-scoped catalog search with zero matches. Seerr reported no existing
request or available media (`status: null`), so catalog availability is
`unavailable`. No request was submitted or provider state changed. Mode-600
evidence:
[`live-seerr-scoped-discovery-2026-12-16.json`](</home/matt/.config/ozma/media-qualification/evidence/live-seerr-scoped-discovery-2026-12-16.json>).
SHA-256 `38bccd7a7cb02d6297d72ca107621bd1f94b72e94412c01318b26f0406053e8f`.
This verifies identity linking and discovery scope only, not the request and
acquisition path.

**Live Seerr request-feed bootstrap and continuation (2026-12-16):** Ran the
read-only `scripts/qualify_live_seerr_request_feed.py`. The bootstrap used the
Seerr `/request?skip=0&sort=added&take=1` query and returned a cursor with no
historical requests; continuation used `take=50`, kept the cursor monotonic,
and returned zero eligible viewer items. The provider was not modified.
Mode-600 evidence:
[`live-seerr-request-feed-2026-12-16.json`](</home/matt/.config/ozma/media-qualification/evidence/live-seerr-request-feed-2026-12-16.json>).
This qualifies live feed polling for the current empty viewer scope; it does
not replace the previously recorded nonempty-request continuation and playback
evidence.

**Live Radarr bounded queue read (2026-12-16):** Exercised the Python
`voice_seerr.download_status` adapter through Seerr's configured default
Radarr HTTPS endpoint, obtaining the key in memory without printing or saving
it. The configured instance is marked inactive, but its API key was usable and
the adapter completed a queue read for TMDB 10378, returning `not_found` from a
complete bounded scan; no request, queue, or other provider state was changed.
Only the sanitized result is saved in the mode-600 report:
[`live-radarr-queue-2026-12-16.json`](</home/matt/.config/ozma/media-qualification/evidence/live-radarr-queue-2026-12-16.json>).
This qualifies one live complete-absence read, not a matching queue item,
pagination bound, failure, or changing-queue behavior. The viewer-sync monitor
remains live with 68 polls and its prior full-scan watermark.

**Live Jellyfin full-scan reconciliation (2026-12-16):** Ran
`scripts/qualify_jellyfin_full_scan_reconciliation.py` using the administrator
catalog and a disposable index. The expired watermark selected and completed a
full scan of 19,449 items in 155.308 seconds; all 19,449 items were fresh in
the index, the absent sentinel was marked stale, and the temporary index was
removed without saving item records. The mode-600 report is
[`jellyfin-full-scan-reconciliation-current.json`](</home/matt/.config/ozma/media-qualification/evidence/jellyfin-full-scan-reconciliation-current.json>).
This verifies administrator-scope expired-watermark reconciliation; it does
not replace the separate viewer-scoped full-scan/24-hour continuous-sync
gate.

**Live Jellyfin outage and recovery (2026-12-16):** Ran
`scripts/qualify_jellyfin_outage_recovery.py` against the same administrator
catalog with a disposable index and a transport that injects one 503. The
failed delta poll set sync state to `unavailable` while preserving the cached
sentinel as `unknown`. Recovery then correctly omitted the incremental filter,
completed a full scan across 98 pages, indexed all 19,449 catalog items,
marked the absent sentinel stale, and removed the temporary index. No item
records were saved. The mode-600 evidence is
[`jellyfin-outage-recovery-current.json`](</home/matt/.config/ozma/media-qualification/evidence/jellyfin-outage-recovery-current.json>).
This closes the administrator-scope outage-recovery case, while the separate
viewer-scoped continuous-sync gate remains open.

**Kodi seek-frame verifier follow-up (2026-12-15 UTC):** The qualifier now
retries physical screenshots after absolute seeks until Kodi's transient
`Seeking` overlay clears, checking each retained frame against the pinned
source and recording failed-attempt hashes and seek-relative timings. This
avoids treating an OSD-darkened frame as a decode mismatch while preserving an
upper-bound measurement from the seek request. `py_compile` passes. The next
20-open physical run did not start: its preflight found Kodi already playing
`The SpongeBob Movie: Search for SquarePants`, and the qualifier correctly
refused to interrupt that unrelated playback. No player, media or screenshot
setting was changed by that attempt. Rerun only after Kodi is idle.

The viewer-sync observation also needs fresh process evidence: PID `2453448`
and any matching host monitor process are absent now, while the
`ozma-controller` container is healthy. Its latest protected report is from
`2026-12-15T13:59:30Z` with 684 incremental polls and zero full scans; the
scheduled full scan is due `2026-12-16T14:10:29Z`. The 24-hour gate therefore
remains unproven; do not infer it from container health or restart the prior
monitor without reconciling its stopped state and the scheduled scan evidence.

**Shared-library consumer qualification recheck (2026-12-15 UTC):** Re-ran
`cargo test --manifest-path ozma-video-streams/Cargo.toml` in
`controller-migration/r-video-streams-media-probe` at `343aa5cc4`. The Rust
consumer resolves and compiles against the committed `ozma-media-probe`
crate; all 21 video-streams unit tests pass. All seven behavior tests fail:
six reject the candidate's ABI 1.5 manifest because the B1.2 test host serves
ABI 1.4, and the remaining bundled-manifest parity test reports differences.
The generated video-streams manifest, fixture and behavior test are Kiro's
uncommitted edits and remain untouched. The library edge is integrated at
compile time but not behavior-qualified, so it does not yet permit removing
the generated whole-capability requirement or clearing R-media.cut.

**Standalone media-probe requalification (2026-12-15 UTC):** Rechecked the
clean `controller-migration/l-media-probe` worktree at
`14991a7a01dbf8af366c757a956ba9bc82f01527`. `cargo test` passes 11 unit
tests and 7 integration tests (one real-media case ignored); `cargo clippy
--all-targets -- -D warnings` and `cargo fmt -- --check` pass. Running the
ignored real-media test separately also passes its 10-bit AV1/RFC 6381 probe.
This qualifies the standalone library in isolation, including the stable
`gpu_order` API, but does not resolve the video-streams ABI admission failures
or generated K-media sign-off.

**Protected Jellyfin invalid-token route matrix (2026-12-15 UTC):** Extended
the M0 capture to send both an invalid `X-Emby-Token` and an invalid
MediaBrowser `Authorization` token to every protected Jellyfin-compatible
handler using its representative valid path and method. All 148 requests
(74 handlers × 2 credential forms) return HTTP 401; the capture stores only
the redacted credential and sanitized response. The matrix is explicit in
`coverage.json` as `jellyfin_protected_invalid_token_fallbacks`. A route-key-
checked aggregate covers six auth dimensions on all 74 protected operations;
controller JWT, WireGuard, and both invalid forms return 401 on every route.
Generation and `python3 docs/media-migration/m0/capture.py --check` pass; the fixture now has
2,828 catalog cases. The focused compatibility regression passes 5 tests.
Updated source digests: `catalog.json`
`281c1050760e74ead5bfdfa029573a9b155e0ea8eaa0af78302c987ec56d537e`,
`coverage.json`
`82d876270e8b9e4b86dff51f8d80564ca52770e4bfee579937799a172cbe648b`, and
`capture.py`
`205532ccc93ed066ec0d014fb74b599b91bec19f97cb7d4ffd35786499ac2569`. This
adds invalid-token evidence to the route matrix but does not close
`MEDIA-JF-OZMA-FALLBACK`: complete body-shape intersections and
provider-specific auth fallback remain open. Valid MediaBrowser-token response
cases exist for both header forms on all 74 protected operations, but they do
not cover those remaining cross-products. Kiro must recopy the updated source
fixtures and regenerate K-media provenance; no generated media artifacts were
edited.

**PlaybackInfo boolean body compatibility (2026-12-15 UTC):** Added M0
vectors for both `EnableDirectPlay` and `EnableTranscoding` across canonical
and `/emby` PlaybackInfo routes and both MediaBrowser credential forms. Numeric
zero and string `"false"` follow Pydantic's Python-reference coercion and return
`NoCompatibleStream` without creating a session (16 cases); null, list and
object values return 422 without session mutation (24 cases). The capture
asserts the response and session state for every vector; `capture.py --check`
passes and the focused compatibility suite passes 5 tests. The catalog now has
2,828 cases. `catalog.json` SHA-256 is
`281c1050760e74ead5bfdfa029573a9b155e0ea8eaa0af78302c987ec56d537e`,
`coverage.json` is
`82d876270e8b9e4b86dff51f8d80564ca52770e4bfee579937799a172cbe648b`, and
`capture.py` is
`205532ccc93ed066ec0d014fb74b599b91bec19f97cb7d4ffd35786499ac2569`. Kiro
must recopy the source fixtures and regenerate provenance before K-media
sign-off.

**Current shared-probe and migration-gate recheck (2026-12-16):** After
`git fetch origin --prune`, main remains aligned with `origin/main` (0 ahead,
0 behind). K-media in the artifacts worktree remains at `e797dcafd`, unsigned
on A4.7 with singular `context.credential`; the current inventory check and
media manifest check still report stale A3 inputs. Re-ran
`cargo test --manifest-path ozma-video-streams/Cargo.toml` in the shared-probe
consumer worktree at `343aa5cc4`: the crate compiles against committed
`ozma-media-probe` and all 21 unit tests pass, but all 7 behavior tests fail.
Six reject manifest ABI 1.5 because the B1.2 test host serves ABI 1.4; the
remaining failure is bundled manifest parity. Kiro's manifest and behavior
fixture edits remain uncommitted and untouched. Viewer-sync PID `1167325` is
still alive with 97 polls and no failure; its latest sample is
`2026-12-16T01:28:27Z`, and the full-scan watermark remains
`2026-12-15T14:10:29Z`, so its 24-hour gate is still running.

The current `docs/media-migration/m0/fixtures/coverage.json` provides a more
specific M0 handoff audit: 37 domain scenarios are captured, including the new
Seerr `find` and `status` vectors and Jellyfin provider read-method vectors, while six
contract-handoff areas remain open (remaining route/fault vectors, provider
adapter matrix, remaining RPC method-level request/response vectors (the new
`provider-rpc.json` adds executable Jellyfin search, PlaybackInfo, episode-list,
and sanitized provider-failure vectors; Seerr also has direct vectors, dormant
grant/revoke methods are deferred, and media declares no events),
granted-resource lease lifecycle, remaining
receiver outcomes, and A4.9/ABI 1.6 ordered-credential forwarding/redaction).
`rust-wire-parity.json` also still marks two suites pending Rust execution:
the P1 JSON key-order/large-integer/NaN vectors through worker and edge, and
the 12 direct-stream ordered-credential vectors through ABI 1.6 and the media
worker. These remain separate acceptance evidence from the shared-library
compile result.

**Jellyfin provider RPC fixture refresh (2026-12-16):** Added a deterministic
fake-transport capture for the Jellyfin search, PlaybackInfo, and episode-list
reads used by media's voice RPC surface, plus a sanitized provider failure.
`python3 docs/media-migration/m0/capture.py` regenerated
`provider-rpc.json` and `coverage.json`; `python3
docs/media-migration/m0/capture.py --check` passes. The source fixture SHA-256
is `3d317e907bacd8d16872a9712cebfe43b03281e0e26bd5cf7d0e1968aada9669`.
These source fixtures are not copied into Kiro-owned `capabilities/media/` and
their provenance remains stale there; Kiro needs to recopy them during K-media
artifact regeneration. The fixture closes only these Jellyfin read-method
vectors, not the broader provider matrix, contract sign-off, or Rust parity.

**Kiro handoff update (2026-12-16):** The committed
`controller-migration/l-media-probe` revision `14991a7a0` now contains the
stable `gpu_order` module and crate-root exports, the pure
`needs_pci_order(encoder, command)` predicate (no process-environment copy),
and the documented ASCII casefold equivalence in `uses_nvenc`. The focused
crate qualification and M0 GPU-order fixture replay are recorded above. The
completed video-streams port at `controller-migration/r-video-streams`
`a0790a45d` has not yet consumed this library; after its library imports and
contract are reconciled, Kiro should remove media's whole-capability
`video-streams` requirement and validate the generated library edge and B5
classification. B5 should not be claimed until it recognizes these exact
declared library imports. Kiro-owned artifacts remain unmodified. The only
`controller/stream_router.py` change in this checkout is ours: it supplies
`nvenc_child_environment(command=cmd)` to FFmpeg subprocess creation. It is
separate from Kiro's local-read/output-path/password-redaction security fixes
and should be preserved when those changes merge.

- [Media routing draft](routing/media.md)
- [Format system](routing/formats.md)
- [Transform plugin contracts](routing/plugins.md)
- [Graph primitives](routing/graph-primitives.md)
- [System architecture](architecture.md)
- [Jellyfin and Seerr workflow evidence](archive/plans/home-assistant-mesh-coverage.md#jellyfin-playback-on-an-ozma-virtual-display)
- [Media provider contract inventory](media-provider-contract-inventory.md)
- [Media migration and recovery runbook](media-migration-operations.md)
- [SDK media continuity profile](../sdk/spec/prose/profiles/media-continuity.md)
- [SDK Media IR draft](https://github.com/ozmalabs/ozma-sdk/blob/cb78be13565a06178239a2aeb1fd95b9e2354758/spec/prose/profiles/media-ir.md)
- [SDK object storage and indexed search profile](../sdk/spec/prose/profiles/object-storage.md)
- [SDK shared media library fixture](../sdk/conformance/golden/shared-media-library.json)

**K-media handoff re-audit (2026-12-16):** Rechecked Kiro's clean
`controller-migration/artifacts` worktree at `e797dcafd`. The sign-off remains
unsigned and still identifies A4.7/ABI 1.4 with singular `context.credential`;
the direct-stream fallback vectors are therefore unresolved. The artifact
contract text claims the video-streams edge was removed, but the generated
media manifest still has `org.ozma.controller.video-streams` in `requires`,
and `capabilities/BLOCKERS.md` still lists `gpu_order.nvenc_child_environment`
as outside the library. In this worktree,
`python3 tools/controller_migration/capability_map.py --check` reports stale
`controller_files`, inventory hash, and `ozma_head`; the manifest check reports
live controller hash `df0b107838e5` versus A3 `f1c5021806f7`, and rejects the
recorded `probe_av1_rfc6381_codec` library symbol because it is not a
top-level definition in that snapshot. Kiro should regenerate A3 from the
intended source tree, record the committed crate's full stable `gpu_order`
surface in the library override, reconcile the stale contract text, then
regenerate and validate the manifest and B5 library-edge classification
before removing media's whole-capability requirement.

The latest source M0 bundle has 3,094 catalog cases and 39 domain scenarios;
`capture.py --check` passes. Current source digests include `catalog.json`
`c0e6b88b760fac388bf43027991c678337af931942b1a24aa426477ddbf3c002`,
`acquisition.json`
`7948b67d593e739e77c2fcde411e7ab99ccade508981bde8ae62dbe5e2de7474`,
`coverage.json`
`43851df653c7d597f129385d10be7a7b25984de518acd16a1fff13787b7a2be1`,
`provider-rpc.json`
`ff597c4f0be07c2b7c3fbe2cc26f8e46810c2c77d2f5e7976ccaae2bd8f43cfe`,
`capture.py`
`c9ab26602cbda5e14a700a8f0c95d7e44e7632f21757cf5424239b40884c03fa`, and
README `9e88d7a192587d2b6a018d2ccdf1d877ed63cd28f89feb73dcfc2ab0bc691968`.
Compared to `capabilities/media/fixtures/m0/`, `acquisition.json`, `catalog.json`, `coverage.json`, `decisions.json`,
`jellyfin-sync.json`, `radarr.json`, `rust-wire-parity.json` and `seerr-feed.json` differ;
`provider-rpc.json` is missing. All other current fixture files match. Kiro
needs to recopy these eight changed files plus the missing provider fixture and refresh
`PROVENANCE.json`; I left the artifacts worktree untouched.

Viewer-sync attempt 2 remains an active qualification: PID `1167325` is live,
its report records 137 observations, no failure, a maximum observed poll gap of
60.246 seconds and `passed: false`. Its scheduled full scan target is
`2026-12-16T14:10:29Z`, and the minimum 24-hour observation ends
`2026-12-16T23:52:06Z`; leave this gate open until the process records both
conditions and exits successfully.

**Home Assistant media-provider fixture (2026-12-16):** Extended M0's
`provider-rpc.json` with fake-transport coverage of the media router's TV
power adapter. The off-state path reads the configured entity, issues one
`media_player.turn_on`, and confirms `on`; the already-on path reads state and
issues no write. The fixture records only method, path, query, and the
nonsecret entity body; its bearer token is absent. This reduces the
provider-adapter gap but does not close the remaining provider/RPC matrix.
The capture and `--check` both pass. Kiro's copied `coverage.json` remains
stale and `provider-rpc.json` is missing from its fixture bundle; refresh both
copies and provenance during K-media regeneration.

**Kodi provider-adapter M0 vectors (2026-12-16):** Extended the same fixture
with the production `_kodi` HTTP adapter: a successful
`Player.GetActivePlayers` JSON-RPC request/response and a sanitized HTTP 401
credential rejection. The fixture stores the JSON-RPC envelope, method and
path but omits HTTP Basic credentials and provider error text. M0 now has
eight provider method cases across Jellyfin, Home Assistant, and Kodi; the
coverage inventory records 39 domain scenarios. Regeneration and
`capture.py --check` both pass. The provider fixture and coverage copy still
need Kiro's provenance refresh before K-media sign-off; broader provider and
RPC method matrices remain open.

**M0 handoff coverage specificity (2026-12-16):** Tightened the generated
`contract_handoff_open` entries to name the current vectors by provider and
the still-missing dimensions. The provider matrix now explicitly lists
Jellyfin read/failure, Seerr find/status/request recovery, Radarr queue,
Home Assistant wake/readback, and Kodi active-player/auth failure coverage;
other provider methods and fault cross-products remain open. The RPC vectors now cover `media.radarr.download_status` plus
`media.acquisitions.begin`, `.list`, and `.transition`; the Radarr `{tmdb_id}`
request maps to its typed `{state, message}` object or `null`, while raw Python
results remain for reference parity. All 20 Radarr and acquisition
request/response pairs validate against the current generated
`contract.schema.json` schemas. Worker conformance still awaits `R-media.impl`.
Coverage SHA-256 is
`43851df653c7d597f129385d10be7a7b25984de518acd16a1fff13787b7a2be1`;
Acquisition SHA-256 is
`7948b67d593e739e77c2fcde411e7ab99ccade508981bde8ae62dbe5e2de7474`; Radarr
SHA-256 is `22d7b0e60b2668dbccfd2f5523de723b79b045b48994556e06e91fca74a9b54a`;
capture SHA-256 is
`c9ab26602cbda5e14a700a8f0c95d7e44e7632f21757cf5424239b40884c03fa`.
`capture.py --check` passes. Kiro must refresh the copied coverage fixture and
its provenance; the RPC gap remains explicit rather than marked complete.

**Probe-library handoff for video-streams (2026-12-16):** The standalone
`ozma-media-probe` crate is committed on
`controller-migration/l-media-probe` at `14991a7a0`. Its public
`ozma_media_probe::gpu_order` module and crate-root re-exports retain
`uses_nvenc`, `ffmpeg_command_uses_nvenc`, and `nvenc_child_environment`, and
add the pure `needs_pci_order` predicate so a caller constructing its own
child environment need not copy process environment state. `uses_nvenc` uses
an ASCII case-insensitive `_nvenc` suffix check, matching Python's
`casefold().endswith("_nvenc")` for FFmpeg's ASCII encoder identifiers. The
crate test suite passes (18 passed, 1 ignored; the ignored test requires local
FFmpeg/AV1 tooling). Kiro can now record `routing.gpu_order` in the shared
library API and regenerate media artifacts without the whole-capability
`video-streams` requirement; do not edit generated `capabilities/` files from
this checkout. The `controller/stream_router.py` working-tree change is ours:
it passes the NVENC child environment to FFmpeg and contains no Kiro security
patch edits.

**M0 replay and Seerr projection recheck (2026-12-16):** Re-ran
`python3 docs/media-migration/m0/capture.py --check`; it passes. The active
source fixtures now include typed Seerr request projections and recovery
outcomes (`now_exists`, `outcome_unknown`, `rejected`), retained beside raw
Python adapter observations. The verified current hashes are catalog
`c0e6b88b760fac388bf43027991c678337af931942b1a24aa426477ddbf3c002`, HLS
`66e11f80c61883f6dc9f89561b296535a7c5a302bee264eccc6b517fb43e906f`, coverage
`1c2e6c538dcb787a7767980875d848ebd0f008f73800f4a549adb9cff9a37c1c`, provider
RPC `ff597c4f0be07c2b7c3fbe2cc26f8e46810c2c77d2f5e7976ccaae2bd8f43cfe`, and
Seerr feed `4cacd87adfac4d20524afbf96b01f04667fe1105aff37307d09ecdb5f60f57b5`.
Coverage still marks six contract-handoff dimensions and two Rust-parity
dimensions open. Kiro's artifacts worktree remains at
`e797dcafd2e6e9312a872d024244999061050697`: its catalog and coverage copies
are stale, `provider-rpc.json` and fixture provenance are absent, and its
manifest still requires video-streams. I did not alter Kiro-owned artifacts.

The continuous viewer-sync qualification is confirmed live at PID `1167325`.
At `2026-12-16T02:19:38Z` it had 148 observations, no recorded failure, a
60.253-second maximum poll gap, and the previous full-scan watermark. The next
full scan is due `2026-12-16T14:10:29Z`; the 24-hour observation ends
`2026-12-16T23:52:06Z`. Keep this production-cycle gate open until both events
are observed and the process exits with `passed: true`.

**Environment-independent GPU-order parity vectors (2026-12-16):** Added the
Python reference helper `controller.gpu_order.needs_pci_order(encoder,
command=...)`, which makes the PCI-order decision solely from supplied encoder
and argv data, and refactored the child-environment helper to use it. The unit
suite passes (13 tests), including an environment-independent predicate check.
M0 now serializes that predicate for all three encoder/argv vectors;
`capture.py --check` passes. Probe fixture SHA-256 is
`15689f6cbabe1a6c1ee69d33873e098ca05cbefcfc147d52b1fdb4af54bc93d0`, and the
updated capture source is `26642cf912214d814e662ed27bc53e93659be2927f4c44bc46f00339c15ac3f7`.
The committed Rust crate now asserts `needs_pci_order` against those exact
Python vectors at commit `2be96c6ee` on
`controller-migration/l-media-probe`; `cargo test --manifest-path
ozma-media-probe/Cargo.toml` passes 18 tests with one real-media test ignored.
This closes the shared predicate's direct M0 parity check; K-media must still
record the library surface and regenerate its owned artifacts before sign-off.

**K-media generated-copy audit after A4.8 draft appeared (2026-12-16):** The
main checkout's untracked `capabilities/media/contract.md` now labels itself
A4.8 and its generated Python inventory has `VideoFormat.level: int | None`,
matching the Python reference and Rust `Option<i64>`. The artifact set is still
internally inconsistent and not signable: `SIGNOFF.md` remains A4.7 / ABI 1.4
and says singular `context.credential` blocks ticket/header fallback; the
contract still describes forwarding only one `context.credential`; and
`manifest.json` still requires `org.ozma.controller.video-streams`. The copied
`fixtures/m0/probe.json` predates the pure `needs_pci_order` vectors, and
`provider-rpc.json` is absent. `fixtures/PROVENANCE.json` still records the old
A3 hash `434842ec…`, old capture digest `1b65988b…`, and old copied catalog
`af468ae5…`; the source now passes `capture.py --check` at capture digest
`26642cf9…` and probe digest `15689f6c…`. Rechecked
`capability_map.py --check` and `manifest_gen.py --check --cap media`; they
both fail because A3 inventory `f1c50218…` is stale against live controller
inventory `a814f95a279d`. I left K-media artifacts and generators untouched.
Regenerate A3/K-media as one consistent set, encode ordered `context.credentials`
for the stream fallback, refresh all fixture copies/provenance, add the full
`gpu_order` API, remove the video-streams capability requirement, and rerun B5
before sign-off.


**Provider adapter failure vectors and fake-transport correction (2026-12-16):**
Extended M0's `provider-rpc.json` through the production Home Assistant and
Kodi adapters. Home Assistant's initial state read now has an HTTP 503 vector
that confirms `turn_on` is not sent; Kodi active-player reads have sanitized HTTP 401 and 503 vectors plus a
JSON-RPC `-32601` error whose provider text is omitted. The same replay review
found the Home Assistant already-on case had been executed after restoring the
fake transport; I moved all Home Assistant cases inside that transport scope.
The corrected vectors record one GET for the already-on no-write path and one
GET with no POST on the failed state read. The provider fixture now has 11
cases; it records no bearer/Basic credentials or provider error bodies. Source
hashes are `provider-rpc.json`
`478188a547eb9cffff4fcafdafc95774794b1758a719b8ebbe5c67e2bb875f81`,
`coverage.json`
`1c6aba2bfbe2f454a01804873eba4d0f467b7bcea253f9f65eec4c8e230a5a5d`,
`capture.py` `11dba5ad63386e47b88a66fe4017ff8abfc3365d1571f24d8a721fcfa7b96707`,
and M0 README `b311347f173cbe1b37d03d147656073abb89acce93f82721d5a9176444b5b00f`.
Generation and `capture.py --check` pass. The provider contract inventory now
records Home Assistant's limited wake behavior and the new Kodi failure
vectors. This remains synthetic adapter evidence; live Home Assistant
authorization/egress and Kodi provider-error behavior remain unqualified.
The K-media copies and provenance still need regeneration.

**Shared probe crate committed for video-streams (2026-12-16):** Committed
`ozma-media-probe` on local branch `media/ozma-media-probe` at `73c5f9a45`
(`Add shared media probe library`). The stable API includes the public
`ozma_media_probe::gpu_order` module and crate-root re-exports for
`uses_nvenc`, `ffmpeg_command_uses_nvenc`, `needs_pci_order`, and
`nvenc_child_environment`. `needs_pci_order` is the environment-independent
predicate for callers that already construct a child environment;
`nvenc_child_environment` remains the convenience that copies the process
environment. The README records that `uses_nvenc` uses an ASCII
case-insensitive `_nvenc` suffix check, matching Python's
`casefold().endswith("_nvenc")` for FFmpeg encoder identifiers. Only crate
files were included in the commit. Kiro can now add the `gpu_order` library
symbols to the generated video-streams and media library records and remove
media's whole-capability video-streams requirement after the manifest and B5
checks pass. I left generated `capabilities/` artifacts untouched. The
`controller/stream_router.py` diff is ours and only supplies the NVENC child
environment; it contains no edits from Kiro's announced security patch.

**Live Kodi provider read (2026-12-16):** Through the healthy deployed
`ozma-controller` container, `MediaRouter._kodi` successfully called
`Player.GetActivePlayers` and observed one active video player. The call was
read-only; the evidence records no credential or provider payload:
`/home/matt/.config/ozma/media-qualification/evidence/kodi-provider-read-2026-12-16/player-get-active-players.json`
(SHA-256 `2e1c7b1c4d94cceb52fe0f420d4f3e2e1751bd5cf9651308e5fbf87ff0ea9c01`). This qualifies one
live Kodi read path only; it does not close the broader provider adapter or
receiver matrix.

**M0 replay check (2026-12-16):** Re-ran
`python3 docs/media-migration/m0/capture.py --check`; it exited 0 with
`M0 fixtures up to date`. Current hashes: `capture.py`
`11dba5ad63386e47b88a66fe4017ff8abfc3365d1571f24d8a721fcfa7b96707`,
`provider-rpc.json`
`478188a547eb9cffff4fcafdafc95774794b1758a719b8ebbe5c67e2bb875f81`, and
`coverage.json`
`1c6aba2bfbe2f454a01804873eba4d0f467b7bcea253f9f65eec4c8e230a5a5d`. The
continuous viewer-sync monitor remains live (PID `1167325`); at
`2026-12-16T02:50:45Z` its report had 179 observations and still recorded the
prior full-scan watermark `2026-12-15T14:10:29Z`. The 24-hour observation and
next-full-scan gate remain open until `2026-12-16T23:52:06Z` and after the
scheduled scan is observed.

**Probe crate and K-media gate recheck (2026-12-16):** On the committed
`media/ozma-media-probe` branch at `73c5f9a45`,
`cargo test --manifest-path ozma-media-probe/Cargo.toml` passes 11 unit and 7
integration tests (one real-media case ignored in the default run); the explicit
`-- --ignored` run passes the real 10-bit AV1/RFC 6381 probe. `cargo clippy
--manifest-path ozma-media-probe/Cargo.toml --all-targets -- -D warnings` and
`cargo fmt --manifest-path ozma-media-probe/Cargo.toml -- --check` pass. The
M0 fixture comparison in the integration tests verifies the GPU-order helper
against Python vectors. These qualify the standalone library, not its generated
capability edge or the media worker.

Rechecked Kiro's clean `controller-migration/artifacts` worktree at
`e797dcafd2e6e9312a872d024244999061050697`: the A4.8 draft now mentions the
multi-credential SDK revision, but the generated `manifest.json` still
requires `org.ozma.controller.video-streams`. The library import table still
classifies `gpu_order.nvenc_child_environment` as outside `ozma-media-probe`,
and the library record omits the stable `gpu_order` API. `capability_map.py
--check` reports stale `controller_files`, inventory hash and `ozma_head`;
`manifest_gen.py --check --cap media` reports live inventory
`df0b107838e5` versus A3 `f1c5021806f7` and rejects
`routing.probe.probe_av1_rfc6381_codec` as not a top-level definition. K-media
remains unsigned and these artifacts remain Kiro-owned; no generated files
were changed.

The live viewer-sync monitor remains PID `1167325`. Its report at
`2026-12-16T02:51:45Z` records 180 complete observations, no failure, and a
maximum poll gap of 60.258 seconds; its last full-scan watermark remains
`2026-12-15T14:10:29Z`. The scheduled next scan (`2026-12-16T14:10:29Z`) and
minimum 24-hour observation end (`2026-12-16T23:52:06Z`) are still ahead, so
this release gate remains open.

**Video-streams shared-library consumer recheck (2026-12-16):** Ran
`cargo test --manifest-path ozma-video-streams/Cargo.toml` in Kiro's
`controller-migration/r-video-streams-media-probe` worktree (`343aa5cc4`, with
three uncommitted Kiro contract/test edits). The current consumer candidate
compiles against `ozma-media-probe`, including its `gpu_order` API, and all 21
unit tests pass. All seven behavior tests still fail: six cannot admit the
candidate because it declares ABI 1.5 while the B1.2 test host serves ABI 1.4;
the generated `fixtures/contract-manifest.json` also differs from the current
manifest. This proves source-level shared-library linkage only; contract
manifest parity and served behavior remain unqualified. I left the worktree
and Kiro's edits untouched.

At `2026-12-16T02:54:46Z`, viewer-sync attempt 2 remains live (PID `1167325`)
with 183 complete observations, no failure and a 60.258-second maximum poll
gap. Its watermark remains `2026-12-15T14:10:29Z`; the scheduled scan is due
`2026-12-16T14:10:29Z`, and the minimum observation ends
`2026-12-16T23:52:06Z`.

**Kodi provider fault vectors (2026-12-16):** Extended M0's production-adapter
`MediaRouter._kodi` capture with HTTP transport failure, malformed JSON, and a
non-object JSON-RPC response. The vectors assert the sanitized outcomes
`Kodi is unreachable`, `Kodi returned invalid JSON`, and
`Kodi returned an invalid JSON-RPC response`; exception text, malformed bodies,
HTTP response bodies, and Kodi Basic credentials are not recorded. Kodi now has
seven direct provider-RPC cases: active-player success, HTTP 401/503, JSON-RPC
`-32601`, transport failure, invalid JSON, and invalid response shape. Source
hashes are `provider-rpc.json`
`afa2814168a43f35b74ad05af7b04aa98409092af01d63677bd389b0eb8ef7ed`,
`coverage.json`
`652ee58f3512321d99e39fe33fad560d5c3d97643e540f90bb07035e52874e8e`, and
`capture.py`
`6f7592486f54285abcc96575de227c02bc1fdc4679b9d20f17a1b62b30afd70d`.
The M0 README description of the new Kodi cases is
`edf7b6b4898566c5ebc505a598d9f24b3a72ab3bb68121a60be5ee72b39fbcdc`.
`python3 docs/media-migration/m0/capture.py --check` exits 0 with “M0 fixtures
up to date.” This narrows the Kodi transport/read failure matrix; other Kodi
methods, launch/control fault cross-products and physical-output outcomes
remain open. Kiro must copy the updated M0 files and provenance when refreshing
the generated media artifacts.

**Kodi playback-command uncertainty vectors (2026-12-16):** Extended M0's
actual `MediaRouter._kodi` adapter capture for effectful `Player.Open` calls.
A lost HTTP transport reply and an HTTP 503 each produce
`outcome_unknown`, preserve only the sanitized method/path/JSON request, and
record exactly one attempted provider request. No automatic replay is made.
The expanded capture regenerates deterministically and
`python3 docs/media-migration/m0/capture.py --check` exits 0 with “M0 fixtures
up to date.” Updated hashes are `provider-rpc.json`
`60901040b7c296722fc0f5cbd6ed22923e8c28c43bcb2e0bd51a0c52b47347a1`,
`coverage.json`
`eb1721896e04703809a8bb3c57f310858192eb37d71d4777b7e790d7c616231f`,
`capture.py`
`ea2de03535f74cd90eaa41b82aea38ee36826b53f0903cb1797fbf5fb2d3e330`, and the
M0 README
`c5099c6cd66735a184f5637cd3beea3112cea8fc95386c3c2fa1ced30bdc899d`. This
qualifies two important ambiguous provider outcomes; successful live playback
and other Kodi launch/control failure intersections remain separate gates.

**Kodi playback-workflow fault vectors (2026-12-16):** Exercised
`MediaRouter._play_kodi_item` with the real Kodi HTTP adapter backed by a fake
transport. For both a lost `Player.Open` transport reply and an HTTP 503, the
workflow reports `outcome_unknown` and the recorded provider sequence contains
exactly one `Player.Open`; no fallback open or other replay occurs. The capture
still validates the provider detail and Basic credential redaction. M0
regeneration and `capture.py --check` both exit 0. Updated hashes are
`provider-rpc.json`
`ee66acbdd4f1a416da68be6ef159f5f96100aab929c19a7253c54166566d750f`,
`coverage.json`
`c121a21f124eaa61e519f94a99ec6afed0e516205aaabbcec150f714a563156a`,
`capture.py`
`01ad417b690f43ea588238209aa320759685a3fd7437bd64fd9a1f4e9c3502e5`, and
README `1839db4d2bc6929633960c8c46a63dd28737fd474abfae839129ab8626fd4e59`.
This closes the workflow's transport-loss and server-error retry cases for
Kodi movie launch; other player-control fault paths remain open.

**Kodi successful playback-workflow fixture (2026-12-16):** Added an M0 fake
transport run through the real `MediaRouter._play_kodi_item` orchestration and
JSON-RPC adapter. It performs movie-detail lookup, one `Player.Open`, active
player enumeration, and `Player.GetItem`; the workflow reports `playing` only
with matching provider item ID `46` and `media_type=movie` readback. It makes
exactly one open request and captures no credential or local path. Regeneration
and `capture.py --check` pass. Current hashes are `provider-rpc.json`
`c3f6437b9385f6454da80a030beaecb8dcb5c92b645fc18ddeb753bd30039920`,
`coverage.json`
`8e36b221858a9be1c616da581088a3c2b68f45f0d9de52145d822d697504eebd`,
`capture.py`
`7509d18b4c7d30e567adf66fd3a7bee7cb6ca88729f13d355097a7c6fa8b9bf6`, and
README `b4b4bd7082932ecfbd5e154b06142ef2cfc871a04913e17a3af3dce5d14444c5`.
This provides deterministic adapter-to-workflow success parity; live physical
playback and broader receiver behavior remain separately qualified.

**Kodi control-workflow fixture (2026-12-16):** Extended M0 through the real
`MediaRouter.control` and Kodi JSON-RPC adapter with confirmed pause, idempotent
pause while already paused, resume, seek, and stop cases. Each reports status
only after provider readback; idempotent pause sends no `Player.PlayPause`.
A lost `Player.PlayPause` reply returns `outcome_unknown` after one effect
attempt, with no retry. `capture.py --check` passes. Updated hashes:
`provider-rpc.json`
`fc0cdcba5302fad1101971d75fe0b83040b7b292f4a2db8ea7bf63560ce92c4a`,
`coverage.json`
`7cf071bc77acb53f1eabd5445b6728f38d12718a8665588bcbc6de752127bf74`,
`capture.py`
`77c5f8d24ce5e28fb0c7eefad4a39b953963802c74cfe1a9748af76c65ca5cae`, and
README `95450a9617b9b18d785777cfdb472debb0f7cdb91b9c5542e8290aa20c8bb592`.
This strengthens local adapter-to-control conformance; physical playback and
broader provider fault cross-products remain open.

**Kodi workflow regression recheck (2026-12-16):** Ran
`python3 -m pytest -q controller/tests/test_media_router.py`; all 27 tests pass
in 1.14 seconds. This checks the Python reference's Kodi resolution, control,
playback readback, and ambiguous-outcome behavior alongside the new direct
provider M0 fixtures. It does not replace live physical-output qualification.

**Kodi control readback-failure vector (2026-12-16):** Extended M0 to simulate
`Player.PlayPause` succeeding followed by a failed second
`Player.GetProperties` call. The actual `MediaRouter.control` workflow returns
`outcome_unknown` and issues only one `Player.PlayPause`; it does not replay the
control action because confirmation was lost. `capture.py --check` passes.
Updated hashes are `provider-rpc.json`
`2ed255517f46c2e399fd1748486f831487aec5d9e9a3faf067739b70a516fb6e`,
`coverage.json`
`045ddef8f9e1c13c22043f40c3e6b5cca157beef58e27f4ac7f8a502c2eaaed9`,
`capture.py`
`0b381cd4c5f403a0cf1627f31d817309933b601e17418a18ce69f1e86c71dd05`, and
README `9193c99d589d91e88fe1d82bd66db35089132bb5f719e53ec5f9806419aad693`.

**Kodi control target-selection guards (2026-12-16):** M0 now exercises the
actual `MediaRouter.control` workflow when Kodi reports no active video player
and when it reports two active video players. It returns `no_active_video` or
`ambiguous_active_video` after the single `Player.GetActivePlayers` request and
sends zero effectful commands in either case. Regeneration and
`capture.py --check` pass. Current hashes are `provider-rpc.json`
`5fbf53bc8b1700bbdb85cdb0cd61670446c9781272db751bacc7f0cbd31e9eab`,
`coverage.json`
`7ddc0fa5538d88c4a2e68ee70645735de46b2546200796338fc6c3a40b6dcbf9`,
`capture.py`
`6eb6202a9aa0fc6e4e33c00061594282684c5f27e8997e51e3a2c32babe23a7e`, and
README `b9abb06f7a561a219c2a445e0811fdf6743a6ae672d644c16d640eca87f4aeb9`.

**Grant-bound Kodi control mismatch fixture (2026-12-16):** Added a M0 case
where the active Kodi item resolves to a different content-offer URL than the
grant being controlled. The real `MediaRouter.control` path rejects it after
`Player.GetActivePlayers` and `Player.GetItem`, with zero pause/seek/stop
commands; the observed local URL is omitted from the fixture. Regeneration and
`capture.py --check` pass. Updated hashes: `provider-rpc.json`
`63a9373f6ada70db764682fa83571fb6116e4f9d4451531f3fcfe01a398b4f8c`,
`coverage.json`
`31668bde26c129d1227d244bda736221d49843a04dc539bafdb86102c834d5cd`,
`capture.py`
`d90e85562330145b54faf953c6e9eb7a8fc82197d9004ecac42555f1379585ad`, and
README `c223bbbe9bfd33c320c91ae82ca9571d1eb4fbd69d0a41886db637de6d1a5d28`.

**Shared probe handoff status (2026-12-16):** The standalone
`ozma-media-probe` crate is committed on branch `media/ozma-media-probe` at
`73c5f9a45` (`Add shared media probe library`). Its public `gpu_order` module
and crate-root re-exports are present, including `uses_nvenc`,
`ffmpeg_command_uses_nvenc`, `needs_pci_order`, and
`nvenc_child_environment`. Consumers that already construct a child
environment should use the environment-independent `needs_pci_order`
predicate; `uses_nvenc` documents ASCII case-insensitive `_nvenc` matching.
Kiro reports the Rust video-streams port at `a0790a45d`; it should consume
this committed library API. Once the generated media library record includes
all imported `gpu_order` symbols and validates that library edge, Kiro should
remove media's whole-capability `video-streams` requirement and regenerate
the artifacts. Those generated files remain Kiro-owned and this checkout has
not altered them.

The current `controller/stream_router.py` diff is our NVENC child-environment
change (`nvenc_child_environment(command=cmd)`). Kiro's separate
`fix/legacy-security-2` local-read, arbitrary-output-path, and password-
redaction edits are not in this checkout's diff; preserve or reconcile the
GPU-order hunk when merging that security fix.

**Home Assistant turn_on failure fixture (2026-12-16):** Extended the M0
Home Assistant fake transport with an HTTP 503 response for
`media_player.turn_on`. The captured real `_ensure_tv_on` workflow records a
single wake attempt, keeps the TV state off, and omits provider error detail;
the existing three bounded state readbacks do not claim a successful wake.
Regeneration and `capture.py --check` both pass (`M0 fixtures up to date`).
Current hashes are `capture.py`
`fc5ed6f7d99287a0a2607805679ef6d46ea49fa310a61c928a71a7ae3b4845c2`,
`provider-rpc.json`
`64ae211c7bec3d6007d89399de83f3beaa1fbc155698dc41bb979e2de180d28e`, and
`coverage.json`
`8059b64f62af82bf5fdb15d5df31e63533cb1c27bdec67f4803e9f027a725942`.

The continuous Jellyfin viewer-sync qualification remains live at PID
`1167325`. Its protected report records 221 complete observations, no failure,
and a latest completion at `2026-12-16T03:32:42Z`; the full-scan watermark is
still `2026-12-15T14:10:29Z`. The minimum 24-hour observation ends at
`2026-12-16T23:52:06Z`, so this gate is still in progress.

**Home Assistant lost-wake-response recovery (2026-12-16):** Changed
`_ensure_tv_on` to check state after a lost `turn_on` response without retrying
the write. M0 simulates both outcomes: one GET confirms the TV turned on if
the effect applied before the reply was lost; three bounded GETs leave it
unconfirmed if it stayed off. Each path has exactly one POST and omits
provider detail. The HTTP 503 response also leaves the captured state off.
Regeneration and `capture.py --check` both pass. Current hashes are `capture.py`
`6253ca9ff5732b2663802bbe686ed3f680d2fa57b0e4ac0a75fa0c5f8c338c9f`,
`provider-rpc.json`
`59996a2292186d394b1cae41ece3934d9d61b3a0bfff4cd63611e14b2695b0e8`,
`coverage.json`
`341a868e5fed8b7199a02cf944faea3d228cf6fec7a664117e9dee89d5c37c3e`, and
M0 README `1eb7dc8adafd1825d26e1762a9c77a40b903f451b76b544410d3d3a9de2b4725`.
The mode-0600 viewer-sync report continues to advance without failure; its
watermark and 24-hour observation remain pending.

**Seerr provider read-failure vectors (2026-12-16):** Added direct HTTP 503
cases for `media.seerr.find` and `media.seerr.status`. Both return the generic
read error with no provider detail; the `find` path does not return an empty
match set and `status` does not report that no request exists. M0 regeneration
and `capture.py --check` pass. Updated hashes are `capture.py`
`624e04a073bb1791195fb65048e5c594dee0f59df1c9362bde48903cb669bce1`,
`seerr-feed.json`
`562ec458f5dceef25d00490268c3974f1b34eab08ef1394aab930b13f015ab2a`,
`coverage.json`
`97d093e52ff8d121644a5b4206fc42df81bf26b7ec8fb55b12e0c34e11f91b5b`, and
M0 README `241e1831b0f9b6fb65545d533dad455491cc27ec7bf637bcb0df35b8f615345c`.

**Jellyfin search provider-failure vector (2026-12-16):** Added a sanitized
HTTP 503 case for `media.jellyfin.search`; the Python provider method raises
failure and the M0 projection does not report an empty match set. The provider
response detail is omitted. Regeneration and `capture.py --check` pass. Current
hashes are `capture.py`
`e8a376134b50da6b57a36e07d52feb08e8ad733ea6d62340cc161d72b56d9fcb`,
`provider-rpc.json`
`6dcf0bd9322781c4b799b5722a4fe52835cabb2dd6281ca5743a96decbef79dd`,
`coverage.json`
`20d96d2faca24e866d769d0ce4fc24239e60b4adedec5a8e2616591d008a88bf`, and
M0 README remains
`241e1831b0f9b6fb65545d533dad455491cc27ec7bf637bcb0df35b8f615345c`.
After the Home Assistant wake recovery change,
`python3 -m pytest -q controller/tests/test_media_router.py` passes all 27
tests in 1.16 seconds.

**K-media artifact worktree recheck (2026-12-16):** The authoritative
`controller-migration/artifacts` worktree is clean at `9dba8c6ed` (C6 resume
checkpoint). Its `SIGNOFF.md` is still A4.7/ABI 1.4, declares the obsolete A3
inventory hash `434842ec…`, and requires the single `context.credential`
field, so the ordered direct-stream fallback cases remain unrepresentable.
Against this current controller tree, `capability_map.py --check` still fails
because inventory fields and outputs differ from A3. Generated K-media files
remain unchanged and unsigned. This preserves the existing implementation
gate: no Rust media worker until K-media is regenerated/accepted and formal
B1 is handed off.

**K-media generator validation recheck (2026-12-16):** In the clean artifact
worktree at `9dba8c6ed`, `python3 tools/controller_migration/manifest_gen.py
--check --cap media` exits 1 with two blockers: the live controller inventory
is `df0b107838e5` versus A3 `f1c5021806f7`, and the media library declaration
names `routing.probe.probe_av1_rfc6381_codec`, which the artifact worktree's
controller source does not define. The main checkout defines it at
`controller/routing/probe.py:31`; the artifact worktree's copy has no such
definition. This confirms the source snapshot itself is behind, rather than
an invalid API name in the main controller. Kiro must sync the controller
snapshot, regenerate A3 and K-media from it, then validate the library edge.
The worktree remains unmodified; K-media remains unsigned and `R-media.impl`
stays gated.

**Kodi seek/stop lost-reply vectors (2026-12-16):** Extended the actual Kodi
control workflow fixture with transport loss during `Player.Seek` and
`Player.Stop`. Both return `outcome_unknown`, issue the effect once, and omit
the synthetic provider detail; they cannot safely replay those commands.
M0 regeneration and `capture.py --check` pass. Current hashes are `capture.py`
`000ae69589a5ba8385fc1b3967cbd8a27b12d4e9f88f5b7bc027405117f7ceb8`,
`provider-rpc.json`
`cfe5aa85e4df56fa5a1a053abf1fd05307f2188cf49ef2af8a9cc7c742c3c06f`,
`coverage.json`
`38882d70560eebc6ead91d974c76e245f1c8ca66995959139a93b06b1e7b9f76`, and
M0 README `0f798aa11de87545e3e2c6830c459d1dff2f67344183f78ac5642e324a13d02e`.

**Kodi lost-control-reply readback recovery (2026-12-16):** Updated
`MediaRouter.control` to make a safe readback after an ambiguous pause, seek,
or stop reply without replaying the effect. The M0 fake transport verifies
applied-then-lost commands resolve to `confirmed`/`stopped` with one effect;
lost replies without the effect remain `outcome_unknown` after one readback.
Regeneration and `capture.py --check` pass, and
`python3 -m pytest -q controller/tests/test_media_router.py` passes all 27
tests in 1.15 seconds. Current hashes are `capture.py`
`e7c2d7b6d67f47c3773d56eb401662f1e7e546145b567d8cd4375618ae0fd8b7`,
`provider-rpc.json`
`ccc0fe92d06103337881c649f78d455cff8019963c3ebd41ad97172712ba2282`,
`coverage.json`
`612ec2364a543ff5b9e228bd3931b49a37ca077853053b536c1b8c2565668922`, and
M0 README `9582df15f41b80d996b30585b5c9743f6d731ca055be93ab545a4f2f9b4422cc`.

**Kodi control ambiguity reconciliation (2026-12-16):** Extended the safe
readback change to verify the exact outcomes for pause, seek, and stop. M0 now
covers applied-then-lost commands confirmed by readback, unapplied lost replies
remaining unknown, and post-command readback failures for all three actions;
every case issues the effect exactly once. `capture.py --check` passes and
`python3 -m pytest -q controller/tests/test_media_router.py` passes 27 tests
in 1.14 seconds. Current hashes are `capture.py`
`4fb647acfdb23a66f914b4b1dedbd640ecb265eeaf16d9918d51cf27d4b89707`,
`provider-rpc.json`
`c0270ed4f9e60a1c93b6ee45bf060f0aaca8faa6c86df74afeddf2732b510755`,
`coverage.json`
`a36e92b599424595d08c590f48511544d52ef1733a901c63f70e60f0f964b4bf`, and
M0 README `2e7664ed88f6b304dfab2f21a449841d378f5da0790cb472c51972a0524675c7`.

**Kodi `Player.Open` lost-reply recovery (2026-12-16):** `_play_kodi_item`
now performs exact-item readback after an ambiguous `Player.Open` reply and
never sends a second open. The production M0 workflow confirms an applied
open with item ID 47; a lost reply without a matching active item remains
`outcome_unknown`. The older decision fixture now exercises the readback path
too. `capture.py --check` passes, and the updated focused test verifies one
open plus one matching active-item readback; all 27 media-router tests pass in
1.39 seconds. Current hashes are `controller/media_router.py`
`b5c19a5c6f291dcbc7d1fba7d9543438065843e6a209f4bd634dbecead376d35`,
`controller/tests/test_media_router.py`
`cf6a06719dd2e8b7989417c4cb97b64c6dd0e0fdf4044bf24ee415455764155e`,
`capture.py`
`7cd934220fb5a368016f5e2cef79e8aaf6630ec6e6db37bb05de09a6bee198fe`,
`provider-rpc.json`
`0aa102848099f65fe57ef121b3cc5f452a1fd553fb58833894e5d7ba69430e3f`,
`coverage.json`
`606d272e2111b619b0c67c8b71522139b235453623b4925ac696615bfad49883`, and
M0 README `ac1ae06c734e3d4689c4b8b29896600efdb511c46f08801e654677b33480a882`.

At `2026-12-16T03:48:18Z`, the viewer-sync process is still live at PID
`1167325`. Its mode-0600 report has 236 complete observations, no failure, and
the prior full-scan watermark `2026-12-15T14:10:29Z`; `passed` remains false
while it waits for the scheduled scan and the full 24-hour observation.

At `2026-12-16T03:52:20Z`, PID `1167325` is still live; the protected report
has 240 observations, no failure, and no new full-scan watermark. The fixture
scan found none of the synthetic provider-detail or credential marker strings
in `provider-rpc.json` or `seerr-feed.json`.

At `2026-12-16T03:58:55Z`, the same viewer-sync process remains live with 246
observations and no failure; the full-scan watermark is still
`2026-12-15T14:10:29Z`, and the qualification has not passed.

At `2026-12-16T04:05:17Z`, viewer-sync PID `1167325` remains live. Its
mode-0600 report has 253 observations and no failure, but retains the prior
watermark `2026-12-15T14:10:29Z`; the 24-hour observation is still running.

**Video-streams shared-probe candidate recheck (2026-12-16):** On
`controller-migration/r-video-streams-media-probe` at `343aa5cc4`,
`cargo test --manifest-path ozma-video-streams/Cargo.toml --locked` compiles
`ozma-media-probe` and passes all 21 Rust unit tests. All 7 behavior tests
fail: six because the candidate declares ABI 1.5 while its core test host
serves 1.4, and `manifest_is_the_contract_plus_listed_deltas` because its
dirty 1.5 contract fixture does not match the older
`capabilities/video-streams/manifest.json` in the main checkout. That
worktree already has uncommitted changes to the video-streams manifest,
contract-manifest fixture and behavior test; I left them untouched. The shared
library consumer therefore remains unqualified until Kiro aligns the contract,
host and generated artifact revisions. This does not change the no-served-edge
decision for media or clear K-media sign-off.

**Media reference regression suite (2026-12-16):** After the Kodi lost-reply
recovery changes, reran the documented media/Jellyfin/voice subset:
`python3 -m pytest -q tests/unit/controller/test_media*.py tests/unit/controller/test_jellyfin*.py controller/tests/test_voice_catalog.py controller/tests/test_voice_jellyfin.py controller/tests/test_voice_pending.py controller/tests/test_voice_seerr.py controller/tests/test_voice_sequences.py controller/tests/test_media_router.py`.
All 365 tests pass in 87.64 seconds. This verifies the updated Python
reference paths; it does not clear Rust parity or K-media/B1 gates.

At `2026-12-16T04:09:15Z`, viewer-sync PID `1167325` remains live with 257
observations and no failure. The full-scan watermark is unchanged at
`2026-12-15T14:10:29Z`, and the 24-hour observation has not passed.

**M0 compatibility route coverage audit (2026-12-16):** Compared all 87
handler/method/path entries in M0 `inventory.json` against captured `catalog`
routes; each has at least one fixture (132 distinct route/method pairs occur
in the catalog). The auth matrix covers every one of the 74 protected
operations for each of nine principal/credential dimensions; the two valid
MediaBrowser dimensions include 284 and 282 response probes. This verifies
fixture presence and the declared auth matrix, not every route's success,
provider behavior, or shape-fallback semantics; the wider route-by-route
compatibility review therefore remains open. Current hashes are
`inventory.json`
`2ebb4ab0825415830f141c675965d1b76dbcc7c68e35e632000292e980fcbecb`,
`catalog.json`
`c0e6b88b760fac388bf43027991c678337af931942b1a24aa426477ddbf3c002`, and
`coverage.json`
`606d272e2111b619b0c67c8b71522139b235453623b4925ac696615bfad49883`.

**Video-streams integration follow-up (2026-12-16):** Rechecked Kiro's
video-streams branches. The completed `r-video-streams` branch is at
`a0790a45d`; it does not yet consume `ozma-media-probe`. The shared-probe
candidate remains at `343aa5cc4` with uncommitted manifest, contract fixture,
and behavior-test edits; I left that worktree untouched. The main checkout
already has `ozma-media-probe` committed on `media/ozma-media-probe` at
`73c5f9a45`, with the stable `gpu_order` exports, environment-free
`needs_pci_order`, and documented ASCII casefold behavior for `uses_nvenc`.
The manifest can drop media's whole-capability `video-streams` requirement
once Kiro regenerates and validates the library record and B5 checks pass;
generated artifacts remain Kiro-owned.

The `controller/stream_router.py` working-tree change is ours: it passes the
NVENC child environment into FFmpeg. Kiro's `fix/legacy-security-2` branch
currently has no change to that file, so this GPU-order change can be carried
into its security patch without overwriting the Kiro security work. This
clarifies ownership only; media's K-media/B1 and library-consumer qualification
gates remain open.

**Real-source GTX 1660 SUPER playback requalification (2026-12-16):** Ran
`qualify_real_source_nvenc_virtual_output.py` into a fresh mode-0700 evidence
directory. The verified 4,372,373-byte Sintel trailer was decoded with CUDA
and encoded as H.264 using `h264_nvenc` on CUDA device 0. `nvidia-smi`
attributed the FFmpeg PID to the expected GTX 1660 SUPER UUID
`GPU-e88e2536-789f-8b56-b2c0-db9e1197497b`; ffprobe confirmed H.264 video and
AAC audio. mpv decoded a virtual-display frame and audible PCM from the
temporary virtual sink, with RMS 3125.72. A/V sync measured 59 samples, 8 ms
p95 and 12.2 ms maximum; seek, pause and resume controls passed, and the
system default sink was unchanged. Protected evidence is at
`/home/matt/.config/ozma/media-qualification/evidence/real-source-nvenc-virtual-output-2026-12-16-run-3/report.json`
(SHA-256 `d0a6630f06659bc13e4bc2b9296dfc495d8723f9ed2d157edb1576d37c9674c6`);
the FFmpeg log digest is
`3b5d4bf114ab244a8eb7bed734c0a0453b8ac59910e73e8580d4e06f4c99d295` and the
decoded frame digest is
`b7b6728e5fbef68b8c0e2e2c883593ba68eada98a65a0823d963f9379e552863`. This
requalifies one real source and virtual output path; diverse content, LAN
clients and physical receivers remain separate acceptance evidence.

At `2026-12-16T04:19:04Z`, viewer-sync attempt 2 (PID `1167325`) remains live.
Its protected report has 267 observations, no failure, and a 60.295-second
maximum poll gap; its last full-scan watermark is still
`2026-12-15T14:10:29Z`, so `passed` remains false pending the scheduled
`2026-12-16T14:10:29Z` scan and the 24-hour observation end at
`2026-12-16T23:52:06Z`. Leave the process running until it records both and
exits successfully.

**K-media artifact recheck (2026-12-16):** The artifacts worktree remains
clean at `9dba8c6ed`. Its `SIGNOFF.md` is still A4.7/ABI 1.4 with unchecked
items and explicitly says the singular `context.credential` cannot represent
the invalid-ticket plus valid-header fallback. Its `manifest.json` still
requires `org.ozma.controller.video-streams`; its `contract.md` now contains
both a proposed no-contract-edge summary and stale A2 imports/requirements for
that capability, so the generated set is internally inconsistent. I did not
edit Kiro-owned artifacts. The media contract cannot be signed and the Rust
media port remains gated until Kiro regenerates one consistent A4.9/ABI 1.6
artifact set with ordered/redacted credentials, the complete
`ozma-media-probe::gpu_order` library edge, and B5 validation.

**Standalone probe parity fixture qualification (2026-12-16):** On branch
`media/ozma-media-probe`, committed `e5e054683` to pin the Python M0 probe
fixture inside the crate and assert the NVENC predicates, then `0bd28a6d4` to
make both fixture-consuming integration cases crate-local and include the
`needs_pci_order` import. The pinned fixture has A3 inventory hash
`f1c5021806f7c2fcc98ee5a10deddd07df59c7c36042c3ae66db1ac95d483b07` and three
GPU-order vectors. It removes the Rust test's path dependency on
`docs/media-migration/m0/fixtures/probe.json`. On the resulting branch head,
`cargo fmt --manifest-path ozma-media-probe/Cargo.toml -- --check`,
`cargo test --manifest-path ozma-media-probe/Cargo.toml --locked`,
`cargo clippy --manifest-path ozma-media-probe/Cargo.toml --all-targets
--locked -- -D warnings`, and the explicit ignored real 10-bit AV1 probe all
pass (11 unit, 7 integration and 1 AV1 integration test). This is standalone
library and parity qualification; the consumer contract and K-media B5
handoff remain open. The branch is based on freshly fetched `origin/main` and
contains the library plus these two probe-test commits; generated migration
artifacts were not modified.

**Standalone crate archive verification (2026-12-16):**
`cargo package --manifest-path ozma-media-probe/Cargo.toml --locked
--allow-dirty` packaged 14 files (121.2 KiB; 26.8 KiB compressed) and compiled
the packaged archive successfully. Its contents include `gpu_order.rs`, the
crate-local M0 probe fixture, and integration tests; no controller docs path
is needed at package time. `cargo tree --manifest-path
ozma-media-probe/Cargo.toml --locked -e normal` confirms no dependency on
`ozma-media` or `ozma-encode`. Cargo emitted only the optional package
metadata warning for missing documentation/homepage/repository URLs. At
`2026-12-16T04:40:08Z`, viewer-sync attempt 2 remains live at PID `1167325`,
with 288 complete observations, no failure, and a 60.295-second maximum poll
gap. The last full-scan watermark remains `2026-12-15T14:10:29Z`; the next
scan and 24-hour observation gates remain pending.

**Video-streams library follow-up (2026-12-16):** The probe library request is
implemented on `media/ozma-media-probe`, currently at `0bd28a6d4` (base crate
`73c5f9a45`, followed by two fixture/parity commits). Its public
`gpu_order` module and root re-exports are stable; `needs_pci_order` detects
NVENC without reading or copying the process environment, and `uses_nvenc`
documents the ASCII case-insensitive `_nvenc` suffix check matching the
Python casefold behavior for this ASCII encoder suffix. Kiro's video-streams
consumer worktree is `controller-migration/r-video-streams-media-probe` at
`343aa5cc4`; it has uncommitted manifest, contract-fixture, and behavior-test
changes that consume the shared crate. I left those Kiro-owned changes
untouched. Once that consumer change is committed and regenerated artifacts
pass B5, media can drop the whole-capability `video-streams` requirement;
until then its generated manifest remains Kiro-owned and the cutover gate is
not satisfied. The six-line `controller/stream_router.py` child-environment
change is ours and can be carried into Kiro's `fix/legacy-security-2` patch;
the security fix worktree has no conflicting change to that file.

**Jellyfin alias authorization coverage audit (2026-12-16):** Replayed the
current M0 capture with `python3 docs/media-migration/m0/capture.py --check`;
it reports `M0 fixtures up to date`. The inventory and generated auth matrix
contain 87 route entries: 37 protected canonical paths, their 37 protected
`/emby` aliases, and 13 public paths (7 canonical, 6 aliases). Each of the
nine protected-route auth dimensions accounts for all 74 protected path
entries; valid `X-Emby-Token` and valid MediaBrowser `Authorization` include
route-specific outcomes, and invalid/controller/WireGuard combinations return
the captured denials. This confirms both alias families are represented in
M0 auth coverage. `MEDIA-JF-OZMA-FALLBACK` remains open for route-specific
handler behavior, provider outcomes, and the remaining body-shape/fallback
cross-products; auth dispatch coverage alone does not close it.

**Live Radarr matching queue qualification (2026-12-16):** Added the
read-only [`qualify_live_radarr_download_status.py`](../scripts/qualify_live_radarr_download_status.py)
qualifier, which selects one existing queue row through the configured Seerr
Radarr instance and calls the production `voice_seerr.download_status`
adapter. It captured a matching `queued` state with no ETA. A separate
preflight observed 48 rows on page 1; the adapter returned as soon as it found
the match. This is positive match evidence, not a complete-absence or
pagination qualification. The probe only read Seerr's Radarr settings and the
Radarr queue; it submitted no request and changed no provider settings. Its
mode-0600 report contains no title, TMDB ID, API key, or raw queue payload:
[`live-radarr-download-status-2026-12-16-154141194166.json`](</home/matt/.config/ozma/media-qualification/evidence/live-radarr-download-status-2026-12-16-154141194166.json>),
SHA-256 `38faad737e4050662656aefb0483f6647498bccfbacedf462fb1cd4329f6ae46`.
This adds one live match state beside the existing live queue-absence read;
active-download ETA, failed-import, pagination-limit, changing-queue, and live
provider-failure states remain unqualified.

**Current inventory and viewer-sync gate recheck (2026-12-16):**
`python3 docs/media-migration/m0/capture.py --check` completed successfully
with `M0 fixtures up to date`. `python3
tools/controller_migration/capability_map.py --check` exits 1 because the
generated inventory has changed `controller_inventory_sha256` and `ozma_head`
fields and its outputs differ. I did not regenerate Kiro-owned migration
artifacts; the current working tree has broad controller-only changes, so the
inventory must be refreshed and checked by the migration owner before B5 or
K-media sign-off. Viewer-sync attempt 2 remains live at PID `1167325`; the
latest protected report at `2026-12-16T04:51:11Z` has 299 observations, no
failure, a maximum poll gap of 60.295 seconds, and the prior full-scan
watermark `2026-12-15T14:10:29Z`. Its daily scan target (`2026-12-16T14:10:29Z`)
and 24-hour observation end (`2026-12-16T23:52:06Z`) are both still pending.

**K-media artifact verification (2026-12-16):** Read-only checks in
`ozma-artifacts` confirm that K-media is still unsigned and stale. Its
`manifest_gen.py --check --cap media` exits 1: the current controller tree
hash is `df0b107838e5`, versus A3 `f1c5021806f7`; its snapshot does not contain
the top-level `probe_av1_rfc6381_codec` definition that exists in current
`controller/routing/probe.py:31`. The generated contract is internally inconsistent: its summary
says media has no video-streams contract edge, while the requirements section
still lists `org.ozma.controller.video-streams`; its library open issue still
says `gpu_order.nvenc_child_environment` is missing. `SIGNOFF.md` remains an
unticked A4.7 / SDK revision 7 checklist with singular `context.credential`.
The `VideoFormat.level` declaration is now `int | None` in that contract,
matching the current Python reference, so the previously identified string
type mismatch is no longer an open correction.
The generated fixture copy also remains stale: catalog, acquisition, coverage,
decisions, Jellyfin sync, probe, Radarr, recovery, Rust wire parity, and Seerr
feed differ from current M0, while `provider-rpc.json` is absent. The copied
catalog records inventory `f1c5021806f7`, but provenance declares
`434842ecd7e3`. I left all Kiro-owned generated files unchanged. Kiro needs to
refresh inventory, API symbol names, contract consistency, credential context,
fixture copies and provenance, then rerun generation checks before sign-off or
the formal B1 handoff.

**Live Radarr queue sample expansion (2026-12-16):** Expanded the read-only
`qualify_live_radarr_download_status.py` probe to sample up to ten distinct
queue movies through the production adapter without writing identifiers or
provider payloads, prioritizing downloading and failed-import rows if present.
A sample of ten distinct records from the 48-row first page returned `queued`
for all ten, with no ETA. It made no provider mutations. The protected
mode-0600 report is
[`live-radarr-download-status-2026-12-16-155802837990.json`](</home/matt/.config/ozma/media-qualification/evidence/live-radarr-download-status-2026-12-16-155802837990.json>),
SHA-256 `dd8334be56b4049755b6a1997aa1455b48b7bd497a6b9a90f1765320bef09138`.
The qualifier passes `py_compile` and `git diff --check`. Ten queued samples
do not establish live downloading/ETA, failed-import, pagination-bound,
changing-queue, or provider-failure behavior; those remain open.

**NVENC GPU-order regression recheck (2026-12-16):** The focused Python
qualification passed 15 tests across `controller/gpu_order.py`, NVENC
`media_hls` launch handling, codec discovery, display capture, and stream
routes. The tests verify that `needs_pci_order` depends only on the selected
encoder/argv, NVENC children receive `CUDA_DEVICE_ORDER=PCI_BUS_ID` without
mutating the parent, software children inherit normally, and the configured
GPU index remains an explicit `-gpu 0`/`-gpu 1` selection. Command:
`python3 -m pytest -q tests/unit/controller/test_gpu_order.py tests/unit/controller/test_media_hls.py::test_nvenc_cuda_allocation_failure_has_a_safe_failure_code tests/unit/controller/test_media_hls.py::test_hls_nvenc_profile_builds_gpu_zero_command_without_starting_encode`.

**Video-streams shared-library consumer recheck (2026-12-16):** Ran
`cargo test --manifest-path ozma-video-streams/Cargo.toml --locked` in
Kiro's `controller-migration/r-video-streams-media-probe` worktree at
`343aa5cc4`. The consumer compiled against the sibling `ozma-media-probe`
crate and passed 21 unit tests, but all seven behavior tests failed. The
manifest-parity test found that the declared manifest differs from the
bundled contract fixture; the other six cannot admit the ABI 1.5 manifest
because the test core serves ABI 1.4. This recheck confirms the shared Rust
API compiles in the consumer, but does not qualify its contract or served
behavior. Kiro's three working-tree files remain untouched.

**Standalone `ozma-media-probe` qualification recheck (2026-12-16):** Refreshed
`origin` and confirmed `origin/main` remains an ancestor of the committed
`media/ozma-media-probe` branch at `0bd28a6d4`. On that branch,
`cargo fmt --manifest-path ozma-media-probe/Cargo.toml -- --check`, locked
unit/integration tests (11 unit and 7 integration passed), Clippy with
`-D warnings`, and the explicit ignored real 10-bit AV1 probe all pass. This
reconfirms the library port and Python M0 parity vectors; the media cutover
gate still requires K-media to validate the library edge in a consistent
generated contract and the video-streams consumer behavior to pass.

**Kiro follow-up: shared probe and security patch coordination (2026-12-16):**
The committed `media/ozma-media-probe` crate provides a public `gpu_order`
module and stable crate-root exports for `uses_nvenc`,
`ffmpeg_command_uses_nvenc`, `needs_pci_order`, and
`nvenc_child_environment`. `needs_pci_order` is an environment-independent
predicate; it does not inspect or copy process environment. The README and
implementation document that `uses_nvenc` uses ASCII case-insensitive
`_nvenc` suffix matching, equivalent to Python `casefold()` for FFmpeg's ASCII
encoder names. Keep these exports stable for the video-streams consumer.

Kiro's `controller-migration/r-video-streams` port (`a0790a45d`) is complete,
but its README still describes a local `media_probe` module. The follow-on
consumer candidate `controller-migration/r-video-streams-media-probe`
(`343aa5cc4`) links the shared crate and uses its NVENC predicates; it compiles
and passes 21 unit tests, but its 7 behavior tests still fail on manifest
fixture parity and ABI 1.5 versus the ABI 1.4 test core. Thus the library API
is present and consumable, while video-streams integration qualification is
not complete.

Kiro's `fix/legacy-security-2` worktree (`028fe2476`) now contains the same
NVENC child-environment hunk as our `controller/stream_router.py` working-tree
change, alongside Kiro's stream-route input/output confinement and ping-host
checks. The GPU-order hunk is ours; it passes `nvenc_child_environment(command=cmd)`
to the FFmpeg child and does not mutate the parent environment. Kiro can retain
that hunk while carrying the security fixes. This supersedes the earlier note
that the security branch did not yet change `stream_router.py`.

The media manifest and generated artifacts remain Kiro-owned and stale in the
artifact snapshot: the generated media requirement still names
`org.ozma.controller.video-streams`, and its library record does not yet
include the complete `gpu_order` API. Once Kiro refreshes and validates the
library record against the shared crate, media's whole-capability
video-streams requirement should be removed. Do not treat the old consumer
candidate's compile-only success as B5 or K-media sign-off; those gates remain
open, as do K-media's credential-context correction, fixture/provenance
refresh, and formal B1 handoff.

**Viewer-sync monitor checkpoint (2026-12-16 05:20 UTC):** Re-read the live
attempt-2 report while PID `1167325` remained running. It contains 328
complete observations from `2026-12-15T23:52:07Z` through
`2026-12-16T05:20:17Z`, two fresh scoped items at start and latest, snapshot
revision 99, and no failure. Recalculation from all observation timestamps
shows a maximum poll gap of 60.295 seconds. `passed` remains false: the next
full scan is due `2026-12-16T14:10:29Z`, and the 24-hour observation does not
end until `2026-12-16T23:52:06Z`. Keep the monitor running; do not restart it.

**Live Radarr queue recheck (2026-12-16 16:21 AEDT):** Re-ran the
read-only production `download_status` qualifier against the configured Seerr
Radarr instance. The first page contained 48 rows; ten distinct matching
movies returned `queued`, with no ETA. It made one settings read, one queue
read, and ten production-adapter reads; it submitted no request or provider
mutation and did not persist titles, IDs, keys, or raw provider payloads.
Protected mode-0600 evidence:
[`live-radarr-download-status-2026-12-16-162131073759.json`](</home/matt/.config/ozma/media-qualification/evidence/live-radarr-download-status-2026-12-16-162131073759.json>), SHA-256
`f37c7b61741a125ae54fe21da90114a66fd691253929d7fbf07a1792044cada4`.
This repeats positive queued-state evidence only; live downloading/ETA,
failed-import, pagination-boundary, changing-queue, and provider-failure
behavior remain unqualified.

**M0 auth precedence cross-context expansion (2026-12-16):** Extended the
source capture to replay every protected GET route with a valid MediaBrowser
`X-Emby-Token` both alone and alongside a valid controller JWT. All 62
route responses matched their valid-token baselines byte-for-byte, including
the HLS denial requiring a scoped playback ticket. The regenerated source
fixtures pass `python3 docs/media-migration/m0/capture.py --check`.
`catalog.json` SHA-256 is
`c48e09f575bf48cdb30ef2a7317b5d1a0079ce32879847db13e293c81301666f`;
`coverage.json` SHA-256 is
`1e6d7475c647d9d971f3a9fd6d8b2fe5924562d30b2203297cae73060b99b439`.
These source fixtures do not refresh Kiro's copied capability fixtures or
their provenance. `MEDIA-JF-OZMA-FALLBACK` remains open for route-specific
fallback behavior and provider outcomes. K-media remains unsigned/stale, and
the video-streams consumer behavior gate remains blocked on its ABI 1.5 test
core and stale HLS route fixture.

**Migration gate recheck after M0 auth expansion (2026-12-16):** Replayed
`cargo test --manifest-path ozma-video-streams/Cargo.toml --locked` in
Kiro's `controller-migration/r-video-streams-media-probe` worktree at
`343aa5cc4`. All 21 unit tests pass; all 7 behavior tests fail. Six fail
because the fixture core serves ABI 1.4 while the candidate declares ABI 1.5.
The seventh finds the same HLS route mismatch in both candidate manifest and
copied contract fixture: they retain `headers.keep: ["content-type"]` and
omit `forward.content_types`, while
`capabilities/video-streams/manifest.json` declares an empty keep list and
MPEGURL/MPEG-TS content types. These files are Kiro-owned and remain
untouched. In the artifacts worktree, `capability_map.py --check` still reports
stale inventory fields/output; `manifest_gen.py --check --cap media` reports
controller inventory `df0b107838e5` vs A3 `f1c5021806f7` and that
`routing.probe.probe_av1_rfc6381_codec` is not top-level. K-media SIGNOFF
still describes A4.7/ABI 1.4 with singular `context.credential`, so it cannot
accept the direct-stream fallback evidence. Source M0 capture now covers 62
protected GET operations with valid MediaBrowser token plus controller JWT
and the same 62 with trusted WireGuard; `capture.py --check` passes, and the
87-handler inventory remains fully represented.

**Source fixture and origin recheck (2026-12-16 05:22 UTC):** After fetching
`origin`, `origin/main` remains `d6e7d653728b6174a34d6c07e556f8682bbe3425`
and is still an ancestor of `media/ozma-media-probe`. Re-ran
`python3 docs/media-migration/m0/capture.py --check`; it completed with
`M0 fixtures up to date`. The read-only
`python3 tools/controller_migration/capability_map.py --check` remains exit 1:
`controller_inventory_sha256` and `ozma_head` differ and generated outputs are
stale. I left the migration-owned inventory and generated capabilities
artifacts unchanged for Kiro to regenerate from the current controller tree.

**Live Seerr request-feed requalification (2026-12-16 16:24 AEDT):** Ran the
production request-feed adapter against Seerr using the protected qualification
credentials. The bootstrap returned a cursor and no historical items; the
continuation cursor was monotonic and returned no eligible viewer updates. The
adapter made one `GET /request?skip=0&sort=added&take=1` bootstrap and one
bounded `take=50` continuation read; it made no provider changes. Protected
mode-0600 evidence:
[`live-seerr-request-feed-2026-12-16-162403801164.json`](</home/matt/.config/ozma/media-qualification/evidence/live-seerr-request-feed-2026-12-16-162403801164.json>), SHA-256
`c46367b4c3d9258b680cd1ce3a158e2db7f27c3f7c820d49e35a81202bfdbd25`.
This confirms live bootstrap and empty-feed continuation behavior for the
configured qualification viewer; populated eligible updates and provider
failure behavior remain covered only by fixtures.

**Live Seerr/Jellyfin scoped-discovery recheck (2026-12-16 16:24 AEDT):**
Repeated the read-only qualification for Big Buck Bunny (TMDB 10378). Seerr
returned exactly one matching work, confirmed the qualification account is
linked to the configured Jellyfin viewer, and reported no existing request or
available media. The scoped Jellyfin catalog request returned HTTP 200 with
zero matches. No request was submitted and neither provider was modified.
Protected mode-0600 evidence:
[`live-seerr-scoped-discovery-2026-12-16-162443144628.json`](</home/matt/.config/ozma/media-qualification/evidence/live-seerr-scoped-discovery-2026-12-16-162443144628.json>), SHA-256
`9a947cd7d7a56efdb278a775ce9c7a317ea60a1b1db0d2d126bb68cc50471792`.
This requalifies scoped discovery and confirms this sample is currently absent
for the qualification viewer; it does not establish other viewers' catalog
state or a full household migration preflight.

**Video-streams consumer gate rerun (2026-12-16 05:25 UTC):** Kiro's
`controller-migration/r-video-streams-media-probe` worktree has uncommitted
contract updates (manifest/fixture ABI 1.5, core minimum 1.4, and the
`media-http` resource). I reran
`cargo test --manifest-path ozma-video-streams/Cargo.toml --locked`: all 21
unit tests pass, but all 7 behavior tests fail. Six behavior tests cannot
admit the candidate because their fixture core serves ABI 1.4, below the
candidate's ABI 1.5. The manifest-parity case is a separate fixture mismatch:
route `streams.node_id.hls.filename.read`
(`/api/v1/streams/{node_id}/hls/{filename:path}`) in the current main
video-streams contract declares `forward.content_types` as
`application/vnd.apple.mpegurl` and `video/mp2t`, with `headers.keep: []`;
the consumer's copied contract fixture lacks `content_types` and retains
`content-type`. These are Kiro-owned consumer files; I left them unchanged.
B5 behavior qualification and the media library edge remain unproven until the
fixture matches the current contract and the harness serves a compatible core
ABI.

**Shared probe crate qualification rerun (2026-12-16 05:27 UTC):** In the
clean `controller-migration/l-media-probe` worktree at `2be96c6ee`.
`cargo fmt --check`, locked unit and integration tests (11 unit and 7 integration passed; one real-media test
is ignored by default), Clippy with `-D warnings`, and the explicit ignored
10-bit AV1/RFC6381 probe all passed. This verifies the standalone library API
and real probe path at the current crate revision. It does not clear the
video-streams consumer B5 failures or K-media generated library-edge/sign-off
gates.

**Live compatibility deployment preflight (2026-12-16 05:29 UTC):** The
current `ozma-controller` container is healthy, but read-only inspection of
its effective runtime environment shows `OZMA_JELLYFIN_COMPAT` and
`OZMA_AUTH_ENABLED` are both disabled (API port 7380; image
`ghcr.io/ozmalabs/ozma-controller:latest`, started
`2026-12-15T02:30:01Z`). Therefore the Jellyfin compatibility facade is not
served by this deployment, and route-level live qualification against it
cannot run. No controller restart or configuration change was made. M0's
legacy capture and replay remain evidence for the Python reference, not for a
currently deployed compatibility listener.

**Live Jellyfin revoked-credential recovery requalification (2026-12-16
16:35 AEDT):** Issued a fresh token to the dedicated qualification viewer,
verified its identity, logged out that token, and confirmed Jellyfin returned
HTTP 401 for it afterward. A temporary private media index retained its
synthetic sentinel row and marked freshness `unknown` when the catalog adapter
rejected the revoked credential; sync state became `revoked`. No provider
catalog was modified, and the temporary index was removed. Protected
mode-0600 evidence:
[`live-jellyfin-revoked-catalog-credential-2026-12-16-163501404024.json`](</home/matt/.config/ozma/media-qualification/evidence/live-jellyfin-revoked-catalog-credential-2026-12-16-163501404024.json>), SHA-256
`ebe0f0b5c047ab39a0930fb12bd31a8849992c22c9e004527cb29f21ec477997`.
This confirms revoked-credential preservation for an isolated temporary
index; deployed multi-viewer recovery and the continuous full-scan gate remain
separate acceptance requirements.

**Live controller Seerr discovery with a fresh scoped catalog sync (2026-12-16
16:39 AEDT):** The production Jellyfin adapter completed a full viewer-scoped
sync into an isolated temporary index (0 items for this qualification
viewer). The authenticated controller Seerr discovery route returned HTTP
200, exactly one Big Buck Bunny work, `catalog_projection: joined`, and an
empty viewer catalog join; availability remained `not_checked`. No provider
was modified, and the temporary index/root was removed. The TestClient startup
logged a missing `mnemonic` package and unreadable node-token-store warnings;
the discovery request and assertions still passed. This validates the live
provider adapters and current working-tree controller route with an empty
viewer catalog; it does not qualify the deployed controller listener or a
populated catalog projection. Protected mode-0600 evidence:
[`live-seerr-discovery-api-2026-12-16-163952459111.json`](</home/matt/.config/ozma/media-qualification/evidence/live-seerr-discovery-api-2026-12-16-163952459111.json>), SHA-256
`f1fcd0ea727a570469bffb8f78d2ce388b36dd0b8267b9c5b7b799c5b001cb5f`.


**Current-tree recovery-container requalification (2026-12-16 16:44 AEDT):**
`python3 scripts/qualify_media_recovery_container.py --runtime podman` passed
with rootless Podman and `--network=none`. The isolated run restored the media
index and artwork, rebound the adopted media root, started the production
controller over recovered data, and verified named-viewer login, offer
selection, HTTP 206 range delivery, and artwork reads. A second viewer received
HTTP 403 for offer selection, media ranges, and artwork. Host checks verified
relocated media/artwork bytes, hashes, and private modes. This is repeatable
same-host isolated recovery evidence, not clean-host or physical-host failure
recovery. Protected mode-0600 evidence:
[`media-recovery-container-2026-12-16-164410141271.json`](</home/matt/.config/ozma/media-qualification/evidence/media-recovery-container-2026-12-16-164410141271.json>), SHA-256
`6fc6359c794275a283451e1f0aef5c3ef3b1f6adcf87648ddfb914aadb9d93a3`.


**Current-tree integrated browser playback requalification (2026-12-16 16:48
AEDT):** `python3 scripts/qualify_native_media_controller_browser.py
--prolonged-stall-seconds 12` exited 0 with Chromium 159.0.8154.6. The
local current-tree flow qualified authenticated MP4 byte ranges and 640x360
virtual-output playback (audio RMS 693.2, 446.03 Hz; A/V sync p95 8.9 ms, max
13.5 ms; seek/pause/resume), Hls.js retry after HTTP 503, segment 503/reset/
timeout recovery, a 12-second stall, 240p downshift at emulated 32 KiB/s,
track switching, and HLS restart/resume at 17.32 seconds. Revoked grants denied
subsequent segment reads with HTTP 404; malformed manifests and invalid TS
closed durable sessions. Chromium rendered embedded `mov_text` stream 2, with
3,516 differing pixels in the caption region versus subtitle-free output.
The run used local fixtures and did not modify providers. Protected
mode-0600 summary evidence:
[`native-media-controller-browser-2026-12-16-164813055902.json`](</home/matt/.config/ozma/media-qualification/evidence/native-media-controller-browser-2026-12-16-164813055902.json>), SHA-256
`c7fbceb1304e578b1de9ed8b7eca30ce07c94b93629d866fdc7cffd1c88ea01f`. This
requalifies current-tree local browser and virtual-output behavior; the
deployed Jellyfin compatibility listener, native JMP readiness retry, durable
HLS packaging jobs, and fenced restart remain separate open gates.


**Live Radarr queue recheck (2026-12-16 16:50 AEDT):** The read-only
production adapter sampled ten distinct queue movies from the 48-row first
page. All ten returned `queued`, without ETA. It performed one Seerr Radarr
settings read, one Radarr queue read, and ten adapter reads; it submitted no
request or provider mutation. Protected mode-0600 evidence:
[`live-radarr-download-status-2026-12-16-165022309025.json`](</home/matt/.config/ozma/media-qualification/evidence/live-radarr-download-status-2026-12-16-165022309025.json>), SHA-256
`cc05e9bd8c4955e6e29615e3bf485f4d5d2deb767345f9e707d980604cf00955`. Live
downloading/ETA, failed-import, pagination-boundary, changing-queue, and
provider-failure cases remain unqualified.

**M0 protected GET auth-context precedence expansion (2026-12-16):** Extended
the catalog capture to combine a valid `X-Emby-Token` with each broader auth
context across every protected GET route. All 62 controller-JWT combinations
and all 62 trusted-WireGuard combinations matched their valid-token-only
response byte-for-byte, including HLS ticket denials. A third matrix sends
Alice's valid `X-Emby-Token` before a different viewer's valid MediaBrowser
`Authorization` on all 62 protected GET routes; every response matches the
first-token baseline byte-for-byte (14 HTTP 200, 2 HTTP 401, and 46 HTTP 404).
The regenerated source fixtures pass `capture.py --check`. Current `catalog.json`
SHA-256 is
`791b06cf731b35e507c5c64c937b9bab9dec6823ec40c22abe0c110cbc219cfc`;
`coverage.json` SHA-256 is
`a816a4213abe656813f6fe36197665247ec4015d320613dcfe9bed14516e9761`;
the updated M0 README SHA-256 is
`f1f70f7f9b43649e78ecb01b689cfb742bcbdea25eca712e8b3379c2ef43dafe`.
`python3 docs/media-migration/m0/capture.py --check` exits 0 with
`M0 fixtures up to date`.
Kiro still needs to copy the changed source fixtures and refresh their
provenance in the K-media artifacts. This strengthens auth-context evidence,
but leaves route-specific body-shape, provider outcome, and broader
compatibility fallback review open.

**Viewer-sync monitor checkpoint (2026-12-16 06:16 UTC):** Verified attempt 2
is still running as PID `1167325`. Its protected report contains 384 complete
observations through `2026-12-16T06:16:30Z`, two fresh scoped items at start
and latest, snapshot revision 99, no failure, and a maximum poll gap of
60.525 seconds. The next full scan is due at `2026-12-16T14:10:29Z`; the
24-hour observation ends at `2026-12-16T23:52:06Z`. The gate remains pending;
keep this process running without restart.

**Origin baseline refresh (2026-12-16 06:16 UTC):** Fetched `origin` again.
`origin/main` remains `d6e7d653728b6174a34d6c07e556f8682bbe3425` and is an
ancestor of current `media/ozma-media-probe` HEAD `0bd28a6d458b07fa7bee2c3073cc2e1d1581e669`.
There is no upstream delta to merge; the existing dirty media implementation
and migration work remain preserved.

**Shared probe library API requalification (2026-12-16 06:19 UTC):** Rechecked
`controller-migration/l-media-probe` at `2be96c6ee0c891ce7bd2c8f0c324d634f5a78bdf`
(clean worktree) and reran `cargo test --manifest-path ozma-media-probe/Cargo.toml
--locked`: 11 unit and 7 integration tests passed;
one hardware-backed AV1 test remains intentionally ignored in the default run.
The crate publicly exports `gpu_order::{uses_nvenc,
ffmpeg_command_uses_nvenc, needs_pci_order, nvenc_child_environment}`. The
pure `needs_pci_order` predicate does not inspect or copy the process
environment; `uses_nvenc` documents ASCII case-insensitive suffix matching as
parity with Python casefold for FFmpeg's ASCII encoder identifiers. This
confirms the requested stable library API is present and qualified, but does
not resolve K-media's stale generated inventory/sign-off or the video-streams
consumer's ABI 1.5 host and route-fixture mismatches.

**Viewer-sync monitor checkpoint (2026-12-16 06:20 UTC):** Rechecked the
same live attempt 2 process (PID `1167325`) and its protected mode-0600 report.
It has 387 observations through `2026-12-16T06:20:31Z`, no failure, two fresh
scoped items, snapshot revision 99, and a 60.525-second maximum poll gap. The
full-scan watermark is still `2026-12-15T14:10:29Z`; the scheduled scan is due
at `2026-12-16T14:10:29Z`, and the 24-hour window ends at
`2026-12-16T23:52:06Z`. `passed` remains false. The process is alive; continue
this same attempt without restart.

**Full local routing regression requalification (2026-12-16 06:23 UTC):**
`python3 -m pytest -q tests/unit/test_routing` passed all 635 tests in 19.85
seconds. This covers the current routing, format, transform-planner and FFmpeg
executor/provider unit suites. It is local regression evidence only; it does
not close the plan's broader source × transform × receiver qualification,
hardware placement, or physical receiver gates.

**M0 compatibility-auth fixture replay (2026-12-16 06:25 UTC):** Re-ran
`python3 docs/media-migration/m0/capture.py --check`; it completed with
`M0 fixtures up to date`. The checked source fixtures contain all 87
Jellyfin-compatible handlers and 3,280 catalog cases. `coverage.json` reports
74 protected operations, with valid `X-Emby-Token` on 282 response-shape probes
and valid MediaBrowser `Authorization` on 284; it also records 74/74 denials
for each controller-JWT-only, trusted-WireGuard-only, invalid-token, and
invalid-token-plus-controller/WireGuard fallback dimension. Valid MediaBrowser
token precedence alongside controller JWT and trusted WireGuard, plus
credential-source ordering, remains explicitly exercised on all 62 protected
GET operations (124 context cases and 62 source-order cases). Current fixture
SHA-256 values remain `catalog.json`
`791b06cf731b35e507c5c64c937b9bab9dec6823ec40c22abe0c110cbc219cfc`,
`coverage.json`
`a816a4213abe656813f6fe36197665247ec4015d320613dcfe9bed14516e9761`, and
M0 `README.md`
`f1f70f7f9b43649e78ecb01b689cfb742bcbdea25eca712e8b3379c2ef43dafe`.
This confirms deterministic legacy-reference auth coverage at the stated
scope; it does not prove every route/body fallback or provider outcome, and
Kiro must refresh copied fixtures and provenance during K-media regeneration.

**M0 protected-write context expansion (2026-12-16 06:34 UTC):** Extended
`docs/media-migration/m0/capture.py` and regenerated the Python reference
fixtures. Each of the 12 protected non-GET compatibility routes is now
exercised with a valid `X-Emby-Token` alongside a valid controller JWT and,
separately, from a trusted WireGuard source. All 24 requests reached route
handling without an authentication 401 (8 HTTP 204 and 16 HTTP 422 for the
empty-body vectors). `coverage.json` validates that both contexts cover the
same 12-route set. The broader valid-token-plus-context GET probes still
compare response bodies byte-for-byte; the new write probes establish
route-reaching auth precedence only, with write-body parity remaining in the
route-specific fixtures. `python3 docs/media-migration/m0/capture.py --check`
passes with `M0 fixtures up to date`; `catalog.json` now has 3,304 cases.
SHA-256: `capture.py`
`feec51abe2c78ceab7660efa3d3843083e8e599c8b715a499362de048d96a664`,
`catalog.json`
`720cd153277b80d9acbd79fe4a7c0d05b1d41effdf7498c7863191cded0faae8`, and
`coverage.json`
`1ada5d0d3b73cdea72d2e98cbe8957f4860d3dd2e01c8ef134e8e261c217745a`.
The copied K-media fixtures and provenance remain Kiro-owned and need refresh
when the generated contract is corrected.

**Viewer-sync checkpoint (2026-12-16 06:33 UTC):** The same process remains
alive (PID `1167325`). Its protected report has 400 observations through
`2026-12-16T06:32:34Z`, no failure, and `passed: false`; the last full-scan
watermark remains `2026-12-15T14:10:29Z`. The scheduled scan and 24-hour
observation are still pending. Do not restart this run.

**Protected-write response-parity assertion (2026-12-16 06:39 UTC):** Tightened
the M0 capture to compare each protected non-GET route's valid-token-only
response against its valid MediaBrowser Authorization, valid-token-plus-
controller-JWT, and trusted-WireGuard-plus-valid-token responses. All 12 routes
match status and response bytes in every context; the recorded outcomes are 8
HTTP 204 and 16 HTTP 422 across the 24 combined-context cases. The independent
`coverage.json` check confirms both contexts contain exactly the same 12
protected write routes. `python3 docs/media-migration/m0/capture.py --check`
passes with `M0 fixtures up to date`. SHA-256: `capture.py`
`c9ebcdd723c9d8a57430d1057bd3cbb48b5c636281d4c07b047f1c81ef9a030c`,
`catalog.json`
`ff64c86e671a81228b94a085cf0601d5be279381327dc47737e23be143d6ba84`, and
`coverage.json`
`b8909cd9dc4de028fd27d0fa645e063e5d9429f1b7d66008925bd4f47af9e0fb`.
K-media's copied fixture and provenance refresh remains pending its generated
contract correction.

**Viewer-sync checkpoint (2026-12-16 07:01 UTC):** Confirmed the same attempt
2 process (PID `1167325`) remains alive. Its mode-0600 report has 429
observations through `2026-12-16T07:01:43Z`, no failure, two fresh items, and
snapshot revision 99. The last full scan remains
`2026-12-15T14:10:29Z`; the next is due at `2026-12-16T14:10:29Z`. The
24-hour observation ends at `2026-12-16T23:52:06Z`. `passed` remains false;
continue the same process without restart.

**SDK credential-contract and origin recheck (2026-12-16 06:40 UTC):** Read-only
review of the available SDK candidate worktrees through A4.8 found no
`context.credentials` collection; the generated K-media contract therefore
still cannot represent ordered ticket-then-header validation for the M0
canonical and `/emby` direct-stream vectors. No media sign-off is possible on
that contract. Fetched `origin`; `origin/main` remains
`d6e7d653728b6174a34d6c07e556f8682bbe3425`, an ancestor of the media worktree
HEAD `0bd28a6d458b07fa7bee2c3073cc2e1d1581e669`, with no upstream commits to
merge. The dirty shared implementation and migration worktree were preserved.

**K-media artifact recheck (2026-12-16 07:07 UTC):** Re-ran the M0 source
capture; `python3 docs/media-migration/m0/capture.py --check` passes with
`M0 fixtures up to date`. K-media remains stale: `capability_map.py --check`
reports changed `controller_inventory_sha256` and `ozma_head` plus differing
outputs; `manifest_gen.py --check --cap media` reports live inventory
`c27cb736b0df` differs from A3 `f1c5021806f7` and requires the A3 generators
to run first. The current generated media `manifest.json` declares ABI 1.2
and still requires `org.ozma.controller.video-streams`; `SIGNOFF.md` claims
A4.7 / ABI 1.4 and the old inventory hash `434842ecd7e31b1377083fffac277ab279d7cead4c13f18cc2cafc60fc6dd1bc`. M0 source and copied fixture SHA-256
values differ for `catalog.json` (`ff64c86e671a81228b94a085cf0601d5be279381327dc47737e23be143d6ba84` vs
`af468ae531504bf9e1a818ac7d2ca0d8982f28d56aaea8923108fcd26058b069`) and
`coverage.json` (`b8909cd9dc4de028fd27d0fa645e063e5d9429f1b7d66008925bd4f47af9e0fb` vs
`5f65c279f93a31a2a5550f149bcc2a01e9fcc126b4d02b9506e30b35cebe5f78`);
`hls.json` matches at `66e11f80c61883f6dc9f89561b296535a7c5a302bee264eccc6b517fb43e906f`.
`fixtures/PROVENANCE.json` still records the older inventory and capture
revision. These checks establish that K-media must be regenerated from the
current A3 inventory, update its `ozma-media-probe` library edge, recopy M0,
and regenerate SIGNOFF before media can review the contract. Kiro-owned
artifacts remain untouched.

**Rust consumer library regression (2026-12-16 07:11 UTC):** In the
`r-video-streams-media-probe` consumer worktree,
`cargo test --manifest-path ozma-video-streams/Cargo.toml --lib` passes all 21
unit tests, compiling against the committed `ozma-media-probe` crate. This
confirms the in-process library integration and Rust JSON fidelity unit
coverage. It does not clear the behavior suite, which still has the ABI 1.4
host mismatch and stale HLS route fixture described above.

**Rust consumer behavior-gate recheck (2026-12-16 07:12 UTC):** Re-ran
`cargo test --manifest-path ozma-video-streams/Cargo.toml --test behaviour`.
All 7 behavior tests fail: six cannot admit the ABI 1.5 manifest because the
B1.2 harness core serves ABI 1.4, and `manifest_is_the_contract_plus_listed_deltas`
fails because the copied HLS route fixture omits the current
`forward.content_types` and keeps `content-type` instead of the current empty
keep list. The six process and data-plane tests do not reach behavior under
this harness. No media bytes crossed capability IPC in this run because
admission failed before those checks.

**Video-streams contract fixture correction (2026-12-16 07:20 UTC):** Updated
the consumer worktree's copied HLS route and `ozma-video-streams/manifest.json`
to match the generated `streams.node_id.hls.filename.read` policy:
`content_types` permits HLS playlists and MPEG-TS, and the forwarded header
keep-list is empty. The focused
`manifest_is_the_contract_plus_listed_deltas` test now passes, clearing the
stale-fixture failure. A fresh full behavior run now has 1 pass and 6 failures;
each of the six process/data-plane cases fails while deserializing the ABI 1.5
manifest because `ozma-capability` reports unknown field `content_types`
(allowed fields: `errors`, `headers`, `pass_typed`). This confirms the Rust
host parser must learn revision 8's 1.5 forward policy. `CLIENT_MINOR` remains
4 and the harness core remains 1.4, so those host/negotiation changes are
still required after parsing is fixed. Revision 8 ABI 1.5 also includes
manifest `objects` and core-enforced object permissions; `ozma-capability`
currently has no object field or ACL handling. A partial bump to 1.5 just to
admit video-streams would misstate the core contract. The consumer worktree has pre-existing
uncommitted Kiro changes; the route correction is left uncommitted with those
changes for review.

**M0 Jellyfin episode-list failure vectors (2026-12-16):** Extended
`capture_media_provider_methods()` with a sanitized HTTP 503 case for
`media.jellyfin.list_episodes`, complementing its successful page-facts vector.
The fake provider includes private error detail. In addition to the direct
method vector, the capture now invokes the production `handle_sequence()` path
for a configured series playlist and verifies it returns the generic safe
message, without provider detail. Regenerated M0 and verified
`python3 docs/media-migration/m0/capture.py --check` reports `M0 fixtures up
to date`. The updated `provider-rpc.json` SHA-256 is
`7db2fa971ac3a67bd6cf25971437b667809fe92d35816130384db7a7e77eb690`.
The focused `controller/tests/test_voice_sequences.py` suite also passes (2
tests).
This qualifies that public voice failure boundary; it does not establish
route-wide Jellyfin fallback parity or refresh K-media's copied
fixture/provenance.

**Migration dependency refresh (2026-12-16 07:42 UTC):** Fetched remote refs
read-only in the B1.2 host, A4.9 credential-context, video-streams consumer,
and generated-artifacts worktrees. None of their local candidate branches has
an upstream configured, and no matching candidate branch appeared in the
fetched remotes. The B1.2 host and K-media generated artifacts therefore
remain at the revisions and gates recorded above; the ABI 1.5 behavior suite
and K-media sign-off cannot be advanced from these refs. M0 still replays
deterministically, and viewer-sync attempt 2 remains live with no failure but
has not reached its scheduled full scan.

**`ozma-media-probe` qualification refresh (2026-12-16 07:44 UTC):** Re-ran
the committed `controller-migration/l-media-probe` worktree at `2be96c6ee`.
`cargo test --manifest-path ozma-media-probe/Cargo.toml --locked` passed all
11 unit tests and 7 non-ignored integration tests (one real-media test ignored
by default). Explicitly ran
`cargo test --manifest-path ozma-media-probe/Cargo.toml --locked --test
library probes_a_real_10_bit_av1_file_and_reads_its_rfc6381_header -- --ignored`;
the real 10-bit AV1/RFC 6381 probe passed. This refreshes the standalone
library qualification only; it does not clear the consumer behavior gate,
K-media sign-off, or Rust media-worker parity.

**A4.9 ordered-credential contract recheck (2026-12-16 07:45 UTC):** In the
local `controller-migration/a49-credential-context` SDK worktree at `1a6d8b1`,
`python3 -m pytest -q conformance/suites/core/test_controller_capability.py`
passes 129 tests and 1,156 subtests. The draft specifies ABI 1.6 ordered
`context.credentials`, retains the first-value compatibility field, and strips
declared sources from forwarded requests. This is Python contract conformance
only; Rust SDK/host interop and generated K-media refresh are still required.

**Live Radarr read-only recheck (2026-12-16 07:46 UTC):** Ran
`qualify_live_radarr_download_status.py --sample-count 5` with the existing
mode-0600 qualification credentials. The read observed 48 queue records and
sampled five distinct movies through the production `download_status` adapter;
all five reported `queued`. The qualifier made no provider mutations and did
not persist provider payloads or identifiers. Protected mode-0600 evidence is
[`live-radarr-download-status-2026-12-16-184659801156.json`](</home/matt/.config/ozma/media-qualification/evidence/live-radarr-download-status-2026-12-16-184659801156.json>),
SHA-256 `4d3bda2984bafd70c3132ac7f072bf0706e2aed19854d475cdff0a4b490ecbc0`.
This refreshes positive queued-state evidence only; downloading/ETA,
failed-import, pagination-boundary, changing-queue and provider-failure
behavior remain open.

**Local client/provider regression refresh (2026-12-16 07:48 UTC):** The
pinned Jellyfin Media Player API/CDP endpoints on loopback ports 18765 and
18766 were unavailable, so no real-client action was made. Ran
`python3 -m pytest -q controller/tests/test_media_router.py
tests/unit/controller/test_jellyfin_compat.py`; all 32 tests passed. This
requalifies the Python router and compatibility implementation only; it does
not replace the pinned-client run or provider-backed playback qualification.

**Pinned-client endpoint recovery attempt (2026-12-16 07:51 UTC):** Started
the isolated compatibility API on loopback port 18765 using the existing
mode-0600 qualification configuration. `/System/Info/Public` and `/health`
returned HTTP 200. Launched Jellyfin Media Player 1.12.0 under Xvfb with CDP
on 18766; its saved session opened the separate Jellyfin server at
`127.0.0.1:8096`, not the Ozma compatibility API. No playback or provider
mutation was made. The API startup also logged a node-token-store permission
warning and a missing movie-watch module; the two health responses do not
qualify provider routes. Stopped both processes after confirming this is not
the target test session. A provider-backed pinned-client check still needs a
JMP session configured for the Ozma API at 18765.

**Qualification server movie-watch runtime fix (2026-12-16 07:55 UTC):** Fixed
`serve_media_qualification_api.py` to add the repository root to `sys.path`
before starting its top-level `api` import, allowing the configured movie-watch
runtime to resolve `controller.voice_terminal`. `py_compile` passed. Restarted
the loopback fixture with a private isolated JWT signing key pair; startup
completed without the prior movie-watch `ModuleNotFoundError`. Test-account
authentication returned HTTP 200 and authenticated
`GET /api/v1/media/movie-watches` returned HTTP 200 with zero entries. The
server still logs that it cannot read the shared node token store; this check
does not qualify node-backed routes. Stopped the fixture and client, removed
the temporary signing keys, and verified ports 18765 and 18766 are closed.

**Pinned Jellyfin Media Player compatibility playback (2026-12-16 19:16 AEDT):**
Completed the visible client check in an isolated private fixture. Jellyfin
Media Player 1.12.0 authenticated through the loopback compatibility proxy,
opened `Sintel-Qualification` in its native MPV player, received playback info
HTTP 200 with one AV1/AAC media source, advanced playback position, sought to
8.67 seconds, resumed at 9.67 seconds, and stopped with zero active sessions.
Captured 15.36 seconds of nonzero PCM from the `media_virtual` monitor. The
mode-0600 sanitized evidence is
[`jmp-compat-playback-2026-12-16-1916.json`](</home/matt/.config/ozma/media-qualification/evidence/jmp-compat-playback-2026-12-16-1916.json>),
SHA-256 `6a96c302e7880c66d1204d6a7abf443cd9e7e6d51c218397769346c59039dffa`.
Restored the HDMI default sink, removed the temporary PCM capture and private
fixture directory, stopped the isolated API/client/proxy, and verified loopback
ports 18765–18767 are closed. The pre-existing Jellyfin service on port 8096
was left untouched. Viewer-sync process PID `1167325` remains active; its latest
report still contains only its start timestamp, so no new sync result is claimed.
This qualifies the local client-to-compatibility-fixture flow and virtual audio
output; it does not close provider-backed or physical receiver qualification.
K-media remains unsigned/stale, and the r-video-streams-media-probe behavior
gate remains blocked by the ABI 1.4 test host: the copied HLS route fixture is
now corrected, but the host rejects ABI 1.5 `forward.content_types` before six
behavior cases can execute.

**Current probe-consumer gate and inventory recheck (2026-12-16 19:24 AEDT):**
Re-ran the full Rust consumer behavior suite in
`controller-migration/r-video-streams-media-probe` at `343aa5cc4`, including
its current uncommitted fixture changes. The manifest-versus-contract fixture
check passes. The other six cases fail during ABI manifest parsing because the
B1.2 host at `a37db92d3` serves ABI 1.4 and its forward-policy parser accepts
only `errors`, `headers`, and `pass_typed`, not the ABI 1.5 `content_types`
field. No behavior result is claimed for those cases. The HLS route fixture
correction and manifest updates remain uncommitted in the consumer worktree;
the host/contract revision must advance together before B5 can qualify the
consumer. Re-ran `docs/media-migration/m0/capture.py --check`; all source M0
fixtures are current. `tools/controller_migration/capability_map.py --check`
still exits 1 because `inventory.json` has stale `controller_inventory_sha256`
and `ozma_head`; its Kiro-owned output is left untouched. Thus the copied
K-media artifacts/sign-off remain stale independently of the M0 source
fixtures. The checker's read-only current values are inventory hash
`c27cb736b0dfd979e4c23595433b9d6284c1eed413d2ee7a8ff1a2c120365261` and
HEAD `0bd28a6d458b07fa7bee2c3073cc2e1d1581e669` (recorded values were
`f1c5021806f7c2fcc98ee5a10deddd07df59c7c36042c3ae66db1ac95d483b07` and
`d6e7d653728b6174a34d6c07e556f8682bbe3425`).

**Current Python media-reference regression (2026-12-16 19:25 AEDT):** Ran
the media, Jellyfin compatibility, catalog, playback delivery, HLS, workflow,
and voice integration unit suites:
`python3 -m pytest -q tests/unit/controller/test_media*.py
tests/unit/controller/test_jellyfin*.py controller/tests/test_voice_catalog.py
controller/tests/test_voice_jellyfin.py controller/tests/test_voice_pending.py
controller/tests/test_voice_seerr.py controller/tests/test_voice_sequences.py
controller/tests/test_media_router.py`. All 365 tests passed in 97.21 seconds.
This refreshes Python reference regression evidence; it does not satisfy the
Rust worker parity, K-media sign-off, ABI 1.5 host/B5, G-core, or cutover gates.

**Viewer-sync observation checkpoint (2026-12-16 08:26 UTC):** Polled the
existing attempt-2 report while its process remained active at PID `1167325`.
It now contains 512 observations through `2026-12-16T08:25:58Z`, sync state
`complete`, snapshot revision 99, two fresh items, no failure, and a maximum
observed poll gap of 60.525 seconds. The full-scan watermark is still
`2026-12-15T14:10:29Z`; the next full scan is due `2026-12-16T14:10:29Z`, and
the minimum observation ends `2026-12-16T23:52:06Z`. `passed` remains false.
Keep this same process running through both gates; this checkpoint is not a
completed full-scan or 24-hour qualification.

**K-media report-only gate refresh (2026-12-16 08:28 UTC):** Ran
`python3 tools/controller_migration/manifest_gen.py --report --cap media`
without writing generated artifacts. The live A3 inventory derives 128 routes
and 130 operations and still reports 13 issues with `reviewed=0`. It identifies
an additional library-edge classification gap: A2's `media_hls.py` import of
`controller.gpu_order.nvenc_child_environment` is not recognized as an import
from the `ozma-media-probe` API. The Python reference helper and Rust library
exports both exist; Kiro's generated edge must represent the relationship
before the media → video-streams capability requirement can safely disappear.
The existing generated `SIGNOFF.md` is still A4.7 / ABI 1.4 with singular
`context.credential`, while `manifest.json` still requires video-streams.
Therefore neither the ordered direct-stream credential parity nor library-edge
acceptance can be signed from the current artifacts. The report also confirms
the source route set equals the derived scope; Kiro-owned files remain
untouched.

**Library-edge correction to propose to Kiro:** The B5 matcher on
`controller-migration/b5-media-library-edge` classifies an import as a library
edge only when the media-owned override declares the exact module and imported
symbol in `libraries[].api`, the consumer list includes media and
video-streams, and `replaces` names that pair. The current declaration has no
`gpu_order` API entry. To cover the A2 import at `media_hls.py:21`, regenerate
the library record with `"gpu_order": ["nvenc_child_environment"]` and add the
same exported symbol to the contract API table and consumption review; rerun
B5's exact-symbol edge suite. Keep the Python helper in
`controller/gpu_order.py` as the reference implementation and the Rust export
in `ozma-media-probe` as the ported API. This proposed artifact correction is
recorded for Kiro; no Kiro-owned file was edited.

**B5 library-edge matcher recheck (2026-12-16 08:30 UTC):** Ran
`cargo test -p ozma-capability --test b5_edges -- --nocapture` in
`controller-migration/b5-media-library-edge` at `630379c28`. The matcher unit
tests passed, but `every_a2_edge_is_accounted_for` skipped the live input set:
the consumer artifacts are at contract minor 5 while this host serves minor 4.
This does not qualify the media edge; B5 must rerun once host and manifest
revisions are aligned.

**Standalone media-probe qualification refresh (2026-12-16 08:32 UTC):** In
the clean `controller-migration/l-media-probe` worktree, ran
`cargo test --manifest-path ozma-media-probe/Cargo.toml --locked`: 11 unit
tests and 7 non-ignored integration tests passed (one hardware test is ignored
by default). Then explicitly ran the ignored real-media case
`probes_a_real_10_bit_av1_file_and_reads_its_rfc6381_header`; it passed. The
GPU-order tests covered NVENC detection, case-insensitive matching, and the
pure PCI-order predicate. This refreshes standalone library and real AV1 probe
qualification only; it does not establish the consumer's B5 library edge or
Rust media-worker parity.

**Phase 0/1 routing regression refresh (2026-12-16 08:34 UTC):** Ran
`python3 -m pytest -q tests/unit/test_routing`; all 635 routing format, intent,
transform-planner, FFmpeg-provider, probe, and executor tests passed in 19.87
seconds. This requalifies local planner/executor behavior; source breadth,
hardware placement and capacity, LAN conditions, and physical-receiver
acceptance remain separate gates.

**Migration remote refresh (2026-12-16 08:43 UTC):** Fetched `origin` with
pruning from the B1.2 host worktree. No `controller-migration` B1, artifacts,
or video-streams candidate branches are published there; the active host,
artifact, and consumer candidates remain local worktrees at `a37db92d3`,
`9dba8c6ed`, and `343aa5cc4`. `origin/main` remains
`d6e7d653728b6174a34d6c07e556f8682bbe3425`, an ancestor of the B1.2 worktree.
No remote host revision is available to unblock ABI 1.5 behavior qualification.

**GPU assignment runtime recheck (2026-12-16 08:46 UTC):** `nvidia-smi`
currently reports the GTX 1660 SUPER as CUDA index 0, UUID
`GPU-e88e2536-789f-8b56-b2c0-db9e1197497b`, PCI bus `00000000:29:00.0`; the
RTX 3090 is index 1. The controller NVENC qualifier pins the 1660 SUPER UUID
and `CUDA_DEVICE_ORDER=PCI_BUS_ID`. NeMo is active on the 1660 SUPER, and no
Whisper process appears in the GPU compute list. Several FFmpeg processes
also share that GPU, so this confirms device selection but is not an isolated
capacity measurement.

**Media migration continuation recheck (2026-12-16 19:54 AEDT):** Refetched
`origin` in the media-probe, artifacts, B1.2 host, video-streams consumer and
A4.9 credential-context worktrees; no migration candidate branch is published
for these local candidates. K-media in `ozma-artifacts` remains unsigned at
A4.7 / ABI 1.4 with singular `context.credential`, and its generated manifest
still requires video-streams. The local A4.9 / ABI 1.6 credential-context
candidate is at `1a6d8b17` but has not been incorporated into K-media. The
video-streams consumer still has uncommitted ABI 1.5 manifest and route-fixture
changes at `343aa5cc4`; the B1.2 host remains `a37db92d3`, so the ABI behavior
gate is unresolved. The media-owned `ozma-media-probe` branch remains clean at
`2be96c6ee`; `cargo test --manifest-path ozma-media-probe/Cargo.toml --locked`
passes (11 unit, 7 integration; one hardware test ignored). Re-ran the source
M0 `capture.py --check`; it reports `M0 fixtures up to date`. Viewer-sync
attempt 2 is still the original live process PID `1167325`; the report through
`2026-12-16T08:54:04Z` shows complete sync observations, two fresh items, no
failure, and a 120.424-second maximum poll gap under the 180-second limit. Its
`passed` flag remains false and the last full scan remains
`2026-12-15T14:10:29Z`; the next full scan is due `2026-12-16T14:10:29Z` and
the 24-hour window ends `2026-12-16T23:52:06Z`. This does not yet meet the
pending full-scan and 24-hour qualification gates. No Kiro-owned artifacts were
changed.

**Router-to-executor qualification and K-media gate recheck (2026-12-16
20:10 AEDT):** Ran the full `pytest -q tests/unit/test_routing` suite after
connecting the source-to-receiver media query to its selected FFmpeg executor
plan; all 635 tests passed in 19.69 seconds. The actual encode fixture routes
160×90/24 MPEG-4 plus AAC through `Router.recommend_media`, passes the returned
plan to `execute_ffmpeg_plan`, and probes 80×44/12 fps H.264, two-second
duration, preserved AAC, and 24 frames. Read-only migration checks still fail:
`capability_map.py --check` reports stale A3 inventory fields;
`manifest_gen.py --check --cap media` reports live inventory
`c27cb736b0df` versus A3 `f1c5021806f7`. `manifest_gen.py --report --cap media`
derives 128 routes/130 operations but reports 13 issues, `reviewed=0`, and the
unclassified `gpu_order.nvenc_child_environment` library symbol. In Kiro's
artifact worktree, M0 catalog source/copy hashes are
`ff64c86e671a81228b94a085cf0601d5be279381327dc47737e23be143d6ba84` /
`af468ae531504bf9e1a818ac7d2ca0d8982f28d56aaea8923108fcd26058b069`, and
coverage source/copy hashes are
`b1982e8892e5776bb537d295f9225c272c549dc3018bd3e846a86a130ecce6ac` /
`5f65c279f93a31a2a5550f149bcc2a01e9fcc126b4d02b9506e30b35cebe5f78`; HLS
matches at `66e11f80c61883f6dc9f89561b296535a7c5a302bee264eccc6b517fb43e906f`.
The copied provenance still names inventory `434842ecd7e3`, so K-media remains
stale and unsigned. Viewer-sync PID `1167325` remains alive; its latest report
has 558 complete observations through `2026-12-16T09:12:08Z`, no failure, and
`passed=false`. Saved observation rows are written only when the sync completion
timestamp advances; the maximum interval between those rows is 120.424 seconds
at `06:05:27Z`–`06:07:28Z`. The report's 60.525-second maximum records the more
frequent polling-loop interval. Both are below the configured 180-second
limit. The full-scan and 24-hour gates remain pending. No Kiro-owned artifacts
were changed.

**HTTP logout during active compatibility stream (2026-12-16 20:17 AEDT):**
Strengthened the direct-play compatibility regression so its first media read
triggers `POST /Sessions/Logout` through the actual HTTP route, rather than
calling the token revocation runtime directly. The response returns 204, the
stream performs no second file read after logout, its active playback session
is stopped, its ticket no longer authorizes delivery, and the token no longer
authorizes `/Users/Me`. Re-ran
`python3 -m pytest -q tests/unit/controller/test_jellyfin_compat.py`; all 5
tests passed, including both provider variants of the in-stream logout case.
This verifies route-triggered server-side interruption, not the pinned client's
visible logout behavior. The pinned client logout gate, K-media sign-off and
Rust behavior gates remain open.

**Qualification and migration-ref refresh (2026-12-16 20:21 AEDT):** Re-ran
`python3 docs/media-migration/m0/capture.py --check`; source M0 fixtures report
`M0 fixtures up to date`. Refreshed origin with pruning; no published
`origin/controller-migration/*` branches are available, so the ABI host and
K-media corrections remain external dependencies. Viewer-sync attempt 2 is
still running as PID `1167325`; its report has 567 observations through
`2026-12-16T09:21:10Z`, no failure, and `passed=false`. Its last full-scan
watermark remains `2026-12-15T14:10:29Z`, so the full-scan and 24-hour gates
remain open.

**Video-streams fixture parity recheck (2026-12-16 20:24 AEDT):** In the
current uncommitted `controller-migration/r-video-streams-media-probe`
consumer worktree, ran
`cargo test --manifest-path ozma-video-streams/Cargo.toml --test behaviour manifest_is_the_contract_plus_listed_deltas -- --nocapture`;
the manifest/contract/route-fixture parity check passed. The currently
observed blocker is the B1.2 host serving ABI 1.4 while these generated inputs
require contract minor 5; the B5 all-edge test therefore skips. This local
fixture result does not validate the host behavior gate or make K-media
sign-off current.

**B5 exact-edge recheck (2026-12-16 20:23 AEDT):** Re-ran
`cargo test -p ozma-capability --test b5_edges -- --nocapture` in the local
`controller-migration/b5-media-library` host worktree. Its exact-pair unit
test passes, but the live all-edge check explicitly skips: generated inputs
are contract minor 5 while this host serves 1.4. The green test-process exit
therefore does not qualify B5 or the media library edge. The current
read-only `manifest_gen.py --report --cap media` still shows 13 issues,
`reviewed=0`, and fails to classify `gpu_order.nvenc_child_environment` as
covered by `ozma-media-probe`; K-media remains unsigned and stale.

**Full video-streams consumer behavior recheck (2026-12-16 20:26 AEDT):** Ran
`cargo test --manifest-path ozma-video-streams/Cargo.toml --test behaviour -- --nocapture`
in the same consumer worktree. The manifest/contract/route-fixture parity case
passed; the other six cases failed before their behavior assertions because
the B1.2 host parser rejects ABI 1.5 `forward.content_types` as an unknown
field (it accepts only `errors`, `headers`, and `pass_typed`). This confirms
the current local fixture is aligned and the host ABI is the active behavior
gate. The consumer's existing uncommitted Kiro-owned files were left
untouched; no cutover or K-media sign-off follows from this partial suite.

**Initial isolated JMP fixture check (2026-12-16 20:34 AEDT):** Started the
compatibility API on loopback with a mode-0700 temporary state directory and
mode-0600 temporary JWT keys. The qualification account authenticated and
`/Users/Me` returned 200, but the shared media index had three stored rows and
`browse_page` returned zero fresh items. The API also reported a node-token
store permission warning and an HLS startup cleanup failure. I stopped the
API and removed its temporary database and signing keys. A second check with
an isolated index showed the configured Jellyfin viewer sync completed but
still produced no fresh items; this led to the synthetic local offer used in
the pinned-client run below. No provider write was made.

**Pinned-client logout during active playback (2026-12-16 20:54 AEDT):**
Qualified Jellyfin Media Player 1.12.0 with a fresh local AV1/AAC offer through
the loopback Ozma compatibility API and proxy. The client used a temporary
XDG profile under Xvfb with `PULSE_SINK=media_virtual`; the live Jellyfin
service on port 8096 and its saved client profile were left untouched. After
MPV entered playback at 0.04 seconds with an active playback session, invoked
the client's `Dashboard.logout` handler (the handler used by the visible
Sign Out menu). `POST /Sessions/Logout` returned 204, the saved token then
received 401 from `/Users/Me`, the client cleared its current user and moved to
`/web/#/selectserver`, and the MPV player was gone. In the isolated
compatibility DB the revoked token's sessions were stopped and its tickets
were removed. A second client logout POST returned 401 after revocation.
Sanitized mode-0600 evidence:
[`jmp-compat-logout-during-playback-2026-12-16.json`](</home/matt/.config/ozma/media-qualification/evidence/jmp-compat-logout-during-playback-2026-12-16.json>),
SHA-256 `bb1e5b50fb8a6c8db0ec9ad7de76c3d9fd1a630b0d4ad71c7b01da961fb935eb`.
The player, API, proxy and disposable fixture were stopped and removed;
ports 18765–18767 are closed. This closes local pinned-client logout and
playback-session interruption for a synthetic local offer; it does not close
the broader Phase 7 operation matrix, provider-backed JMP qualification, or
physical receiver gates. K-media and Rust behavior gates remain open.

**Continuous viewer-sync recheck (2026-12-16 20:55 AEDT):** PID `1167325` is
still running. Its report has 601 observations through
`2026-12-16T09:55:18Z`, no recorded failure, and `passed=false`; the last
full-scan watermark remains `2026-12-15T14:10:29Z`. Full-scan and 24-hour
acceptance remain open.

**Migration and probe qualification recheck (2026-12-16 21:04 AEDT):** The
media-owned `controller-migration/l-media-probe` branch remains clean at
`2be96c6ee`. In its dependency worktree,
`cargo test --manifest-path ozma-media-probe/Cargo.toml --locked` passes 11
unit and 7 non-ignored integration tests (one real-media AV1 probe is
ignored); `cargo fmt --check` and locked all-target Clippy with `-D warnings`
also pass. Repeated the same checks on `media/ozma-media-probe` at `0bd28a6d4`;
the crate-local M0 fixture layout passes there too. The stable GPU-order API,
environment-independent predicate and ASCII case-insensitive NVENC suffix
behavior are present in both crates.

The current read-only media manifest report still shows 13 issues,
`reviewed=0`, and does not classify `gpu_order.nvenc_child_environment` under
`ozma-media-probe`. It reports `route_set_equal=true`; the copied M0 catalog
and coverage provenance and inventory hash remain stale, so K-media is still
unsigned. `capability_map.py --check` also reports changed inventory hash and
`ozma_head`; no Kiro-owned artifact was regenerated. In the current local
video-streams consumer checkout, the manifest/contract/route-fixture parity
case passes. The other six behavior cases fail before assertions because the
available B1.2 host rejects ABI 1.5 `forward.content_types`; this confirms the
host blocker, while the K-media copied M0 fixtures remain a separate stale
artifact. `python3 docs/media-migration/m0/capture.py --check` exits zero with
`M0 fixtures up to date`.

Viewer-sync attempt 2 remains live at PID `1167325`; at the last read it had
607 observations through `2026-12-16T10:01:19Z`, two fresh scoped items and no
failure, but `passed=false` and the last full-scan watermark was still
`2026-12-15T14:10:29Z`. I left Jellyfin unchanged while this observation is
active. Provider-backed pinned-client playback and the full-scan/24-hour
viewer-sync gates remain open.

**Credential-context contract review (2026-12-16 21:09 AEDT):** Compared
A4.5 (`sdk-a45`, ABI 1.2) with Kiro's A4.9 credential-context candidate
(`sdk-a49-credential-context`, `1a6d8b1`, ABI 1.6). A4.5 supports only the
first present credential source in `context.credential`; the desired ordered
multi-source behavior therefore needs a new contract revision, not an A4.5
patch. A4.9 specifies `context.credentials` in declared source order while
retaining the first entry in `context.credential`, removes every declared
source from forwarded headers/query, redacts every value in logs, and gates
the field on ABI 1.6. Its golden direct-stream vector carries an invalid
`api_key`, a valid `X-Emby-Token`, and a valid MediaBrowser Authorization
header. Ran
`python3 -m unittest -v conformance.suites.core.test_controller_capability.Revision9Credentials`
in that SDK worktree; all three credential-context conformance tests passed.
This verifies the SDK candidate only. K-media still targets A4.7 / ABI 1.4,
and the B1.2 Rust host at `a37db92d3` serves ABI 1.4, so generated media
vectors and Rust host/worker interop remain pending before sign-off. The
copied K-media catalog contains the four expected invalid-ticket plus valid
header HTTP 206 vectors, but it is an old 771-case snapshot (SHA-256
`af468ae531504bf9e1a818ac7d2ca0d8982f28d56aaea8923108fcd26058b069`) versus
the current 3,304-case source fixture (SHA-256
`ff64c86e671a81228b94a085cf0601d5be279381327dc47737e23be143d6ba84`). The
copied HLS fixture matches the source; copied coverage remains stale. Kiro
must regenerate from current M0 and refresh provenance alongside the A4.9
contract update.

**Provider-backed JMP preflight (2026-12-16 21:12 AEDT):** Read-only inspection
of the deployed controller index found two rows marked fresh, but the scoped
Jellyfin viewer returned HTTP 200 with zero movie items and HTTP 404 for each
cached provider item ID. Those rows cannot support provider-backed playback;
this explains the earlier empty compatibility browse result. The configured
viewer-sync observer is still running and its last full-scan watermark remains
`2026-12-15T14:10:29Z`. I left the isolated Jellyfin sample root empty and made
no provider or library changes. Do not use these stale rows as playback
evidence; repeat the preflight after sync reconciliation and require a live
provider item before starting the pinned-client run.

**B5 exact-edge gate recheck (2026-12-16 21:20 AEDT):** Re-ran
`cargo test -p ozma-capability --test b5_edges -- --nocapture` in the current
`controller-migration/b5-media-library-edge` worktree. The exact-pair library
unit test passes, but `every_a2_edge_is_accounted_for` skips against both its
default inputs and the current main checkout: each declares contract minor 5
while this B1.2 host serves 1.4. The test process exits successfully with a
skip, so this does not qualify the current media library edge. The earlier B5
pass in B12-RESULTS used a 1.4 live manifest set and does not cover these
newer artifacts; K-media still needs regenerated API coverage and a host that
serves its contract revision.

**Provider-backed JMP playback and cleanup (2026-12-16 22:08 AEDT):** The
isolated provider item was opened in Jellyfin Media Player 1.12.0 through the
compatibility API and played by its native MPV backend. This exposed a client
interoperability issue: for an HLS source with `SupportsDirectPlay=false`, JMP
uses `MediaSource.StreamUrl` directly, and a relative URL was interpreted as a
local file path. `controller/jellyfin_compat.py` now returns the absolute,
ticket-scoped URL in `StreamUrl` for HLS while preserving relative direct
stream URLs. The targeted route qualification
`python3 -m pytest -q tests/unit/controller/test_jellyfin_compat.py::test_compat_direct_play_uses_fresh_offer_ticket_ranges_and_live_grant`
passes (2 tests). End-to-end JMP playback then advanced, sought to 8.71
seconds, paused, resumed at 9.71 seconds and stopped with zero active
sessions. HLS packaging used `h264_nvenc` GPU 0, mapped to the GTX 1660 SUPER.
The virtual output capture measured 10.24 seconds at 48 kHz stereo, RMS
788.26 and peak 11,845 in signed 16-bit PCM. Sanitized mode-0600 evidence:
[`jmp-provider-backed-playback-2026-12-16.json`](</home/matt/.config/ozma/media-qualification/evidence/jmp-provider-backed-playback-2026-12-16.json>),
SHA-256 `dbb221f3599f903b868e010615a9e4fa4108d29451709b9684e8c6cab23bb494`.
The temporary WAV was removed after calculating its digest and audio levels.
Regenerated the M0 source capture after the route change; `capture.py --check`
passes with 3,304 catalog cases and `catalog.json` SHA-256
`0dec350a1c6b236bb024ca1bbd43bf657e7d8a3368513eb8080b4a237f72316b`.

The exact temporary Jellyfin catalog item was verified by ID, title and sample
filename, then deleted through Jellyfin (HTTP 204); readback returned 404.
The sample file hash and size matched the pinned fixture before deletion, and
`/bulk/media/ozma-qualification` is empty. The temporary compatibility API,
proxy, JMP process, isolated client profile and qualification state directory
were stopped or removed. Production Jellyfin remains running. Viewer-sync
attempt 2 remains live at PID `1167325`; its latest report at
`2026-12-16T11:07:34Z` had 673 observations, 3 fresh items, no failure, and
the old `2026-12-15T14:10:29Z` full-scan watermark. Full-scan and 24-hour
acceptance remain open. K-media is still unsigned/stale, and Rust behavior
qualification remains blocked by the ABI 1.4 host plus stale copied route
fixture. Kiro must refresh the generated HLS `StreamUrl` route vector along
with the current M0 copies from this catalog digest; no generated capability
artifact was edited.

**Viewer-sync recheck (2026-12-16 22:16 AEDT):** PID `1167325` is still
running and has 682 completed observations through `2026-12-16T11:16:37Z`,
three fresh scoped items, and no recorded failure. Its full-scan watermark is
still `2026-12-15T14:10:29Z`; the next scan is targeted for
`2026-12-16T14:10:29Z`. Full-scan and 24-hour acceptance remain open. I left
the observer running.

**K-media artifact recheck (2026-12-16 22:20 AEDT):** The generated
`capabilities/media/manifest.json` still declares controller contract 1.2,
requires core 1.4 and video-streams 1.0, and has no reviewed sign-off boxes
(0 of 58 checked). The read-only
`manifest_gen.py --report --cap media` reports 128 routes, 130 operations,
`route_set_equal=true`, 13 issues and `reviewed=0`; one issue is the
unclassified `gpu_order.nvenc_child_environment` import from the
`ozma-media-probe` API. The generated library edge has therefore not yet
replaced the video-streams requirement. M0 source `catalog.json` is 3,304
cases at SHA-256
`0dec350a1c6b236bb024ca1bbd43bf657e7d8a3368513eb8080b4a237f72316b`, while
K-media's copy remains 771 cases at
`af468ae531504bf9e1a818ac7d2ca0d8982f28d56aaea8923108fcd26058b069`.
Source `coverage.json` is
`b1982e8892e5776bb537d295f9225c272c549dc3018bd3e846a86a130ecce6ac`; the
copy is `5f65c279f93a31a2a5550f149bcc2a01e9fcc126b4d02b9506e30b35cebe5f78`.
HLS source and copy still match at
`66e11f80c61883f6dc9f89561b296535a7c5a302bee264eccc6b517fb43e906f`.
Kiro must regenerate the manifest/contract and copied fixtures against the
current M0 capture and A4.9 multi-credential contract, then review the library
API and sign-off checklist. No `capabilities/` or
`tools/controller_migration/` artifacts were changed here.

**Rust behavior and viewer-sync recheck (2026-12-16 22:24 AEDT):** Re-ran
`cargo test --manifest-path ozma-video-streams/Cargo.toml --test behaviour`
in the `controller-migration/r-video-streams-media-probe` worktree at
`343aa5cc4` with its current uncommitted ABI 1.5 fixture/manifest edits. The
manifest equality test passes, but all six runtime behavior cases fail while
the B1.2 host parses the manifest: it rejects the ABI 1.5 `forward.content_types`
field as unknown (the host expects only `errors`, `headers` and `pass_typed`).
This confirms the host-version blocker is still active; it does not qualify
route behavior. The worktree already has an uncommitted fix to make the
`media-http` resource delta idempotent, so it was left untouched. Viewer-sync
attempt 2 remains live at PID `1167325`, sleeping between scheduled polls; its
report currently has 690 observations through `2026-12-16T11:24:02Z`, 3 fresh
items, and the unchanged full-scan watermark `2026-12-15T14:10:29Z`. The
observer was not restarted. Full-scan/24-hour acceptance and K-media
regeneration/sign-off remain open.

**M0 and observer poll (2026-12-16 22:27 AEDT):** Re-ran
`python3 docs/media-migration/m0/capture.py --check`; it completed with
`M0 fixtures up to date`. Viewer-sync attempt 2 is still the same live PID
`1167325`; the report advanced to 691 observations through
`2026-12-16T11:25:02Z`, 3 fresh items, and no failure. Its full-scan watermark
has not advanced from `2026-12-15T14:10:29Z`, so full-scan acceptance remains
open. I left the observer running.

**HLS recovery regression (2026-12-16 22:28 AEDT):** Ran
`python3 -m pytest -q tests/unit/controller/test_media_hls.py`; all 10 tests
passed, including durable-session and cleanup coverage in the module. This is
Python implementation evidence only; it does not clear fenced lease recovery
or Rust worker parity. Viewer-sync attempt 2 remains live at PID `1167325`;
its report has 694 observations through `2026-12-16T11:28:03Z`, no failure,
and the full-scan watermark remains `2026-12-15T14:10:29Z`.

**HLS startup cleanup wiring (2026-12-16 22:29 AEDT):** Ran
`python3 -m pytest -q tests/unit/controller/test_media_runtime_wiring.py`; both
tests passed. The startup test verifies that the serving app schedules configured
HLS cleanup with the active media index; the HLS unit test separately verifies
expired package deletion stays within the configured private root. This
qualifies Python startup wiring and cleanup confinement, not process-crash
fencing or Rust parity. Viewer-sync attempt 2 remains live with 695 observations
through `2026-12-16T11:29:04Z`, no failure, and its previous full-scan watermark.

**Python media-reference regression (2026-12-16 22:32 AEDT):** Re-ran the
plan's media/Jellyfin/voice regression command across `tests/unit/controller`
and `controller/tests`; all 365 tests passed in 98.05 seconds. This verifies
the current Python reference and does not substitute for Rust worker parity.
Viewer-sync attempt 2 remains live with 697 observations through
`2026-12-16T11:31:04Z`, no failure, and the full-scan watermark still at
`2026-12-15T14:10:29Z`.

**Shared routing regression (2026-12-16 22:32 AEDT):** Ran
`python3 -m pytest -q tests/unit/test_routing`; all 635 routing and FFmpeg
planner/executor tests passed in 19.95 seconds. This establishes the Python
shared-library reference only. Viewer-sync attempt 2 remains live at PID
`1167325`; its report has 698 observations through `2026-12-16T11:32:04Z`,
no failure, and the full-scan watermark remains unchanged.

**K-media generator source recheck (2026-12-16 22:34 AEDT):** Read-only
`manifest_gen.py --report --cap media` from the Kiro artifacts worktree at
`9dba8c6ed` aborts with `routing.probe.probe_av1_rfc6381_codec is not a
top-level definition`; that worktree's `controller/routing/probe.py` predates
the current definition. The same report from the current media checkout at
`0bd28a6d4` completes with 128 routes, 130 operations, 13 issues,
`route_set_equal=true`, and `reviewed=0`. Its remaining library edge issue is
the unclassified `gpu_order.nvenc_child_environment` import; the generated
media manifest still declares contract 1.2 and requires video-streams 1.0.
Kiro must regenerate from the current source snapshot before using the report
or reviewing/signing the artifacts. No generated capability or migration
tool files were edited.

**L-media-probe qualification refresh (2026-12-16 22:35 AEDT):** In clean
worktree `controller-migration/l-media-probe` at `2be96c6ee`, ran
`cargo test --manifest-path ozma-media-probe/Cargo.toml --locked`: 11 unit and
7 non-ignored integration tests passed; one real AV1 integration test was
ignored by default. Ran that case explicitly with `-- --ignored`; it passed,
confirming the 10-bit AV1 probe reads the RFC 6381 header. The library itself
is qualified against its Python golden/M0 fixtures; this does not clear K-media
artifact regeneration/sign-off, video-streams behavior against the compatible
host, or media worker parity. Viewer-sync PID `1167325` remains live with 701
observations through `2026-12-16T11:35:05Z`, no failure, and the previous
full-scan watermark.

**Video-streams candidate unit regression (2026-12-16 22:36 AEDT):** In the
dirty `controller-migration/r-video-streams-media-probe` candidate at
`343aa5cc4`, `cargo test --manifest-path ozma-video-streams/Cargo.toml --lib`
passed all 21 library unit tests. This qualifies local helper behavior and
JSON fidelity only; the 6 process/route behavior tests still fail before
execution because B1.2 ABI 1.4 rejects the candidate's ABI 1.5 manifest field.
Viewer-sync attempt 2 remains live with 702 observations through
`2026-12-16T11:36:06Z`, no failure, and the full-scan watermark remains
`2026-12-15T14:10:29Z`.

**B5 live edge-gate recheck (2026-12-16 22:38 AEDT):** Ran the B5
`every_a2_edge_is_accounted_for` test from `controller-migration/b5-media-library-edge`
against the current checkout (`OZMA_B5_REPO=/applications/data/projects/ozma`).
The harness explicitly skipped: live inputs are contract minor 5, while this
B1.2 host serves minor 4. The test process exits successfully due to the
documented skip, so this is not a B5 pass and does not validate K-media's
library edge or current A2 inventory. Viewer-sync attempt 2 remains live with
703 observations through `2026-12-16T11:37:06Z`, no failure, and the unchanged
full-scan watermark.

**A4.9 credential-context conformance (2026-12-16 22:40 AEDT):** Ran
`python3 -m unittest conformance.suites.core.test_controller_capability` in
the SDK candidate `controller-migration/a49-credential-context` at `1a6d8b1`;
all 129 tests passed, including ABI 1.6 ordered multi-credential context,
single-source compatibility, ABI gating, and redaction vectors. This validates
the Python contract/conformance candidate only; no compatible Rust host or
worker interop is available yet. Viewer-sync attempt 2 remains live with 705
observations through `2026-12-16T11:39:06Z`, no failure, and its full-scan
watermark remains `2026-12-15T14:10:29Z`.

**Jellyfin route-auth fixture audit (2026-12-16 22:46 AEDT):** Replayed the
M0 capture check; it reports `M0 fixtures up to date`. The source catalog has
3,304 cases and the compatibility inventory has 87 route forms: the static
dispatch review classifies 13 as public and 74 as MediaBrowser-token routes,
with no valid representative path falling through to controller auth. The
148 invalid-token cases cover both MediaBrowser header forms on all 74
protected forms and return 401. The dynamic-path matrix covers 320 path/value
variants across 38 route forms (canonical and `/emby`) with 1,280 response
probes; all outcomes are 401/403/404. Its own basis records that these probes
use no provider credentials or live provider, so `MEDIA-JF-OZMA-FALLBACK`
remains open for route/provider outcome parity. The fixture's inventory hash
is still the old A3 value `f1c5021806f7…`; `capability_map.py --check` reports
the current inventory fields changed, so internal fixture replay does not
refresh K-media's stale generated inventory or provenance. Viewer-sync attempt
2 remains live with 711 observations through `2026-12-16T11:45:08Z`, no
failure, and the full-scan watermark still at `2026-12-15T14:10:29Z`.

**Current migration gate summary (2026-12-16 22:48 AEDT):** The M0 source
fixtures replay, and the Python media/Jellyfin/voice (365), routing/FFmpeg
(635), HLS (10), runtime-wiring (2), and `ozma-media-probe` suites (11 unit,
7 integration, plus the real AV1 case) pass. A4.9's 129 Python conformance
tests pass. K-media remains at contract 1.2, `reviewed=0`, and still requires
video-streams; its artifacts worktree is on an older source snapshot. The
current-source generator reports 13 issues, including the unclassified
`gpu_order.nvenc_child_environment` import, and the A3 inventory check is
stale. The ABI 1.5 video-streams behavior candidate's six process/route tests
fail before execution because the B1.2 host serves ABI 1.4; B5 likewise skips
contract-minor-5 inputs on that host. Formal B1 handoff, G-core, R-media.impl,
parity, shadow-read and cutover gates remain open. Viewer-sync attempt 2 is
live at PID `1167325` with 713 observations through `2026-12-16T11:47:09Z`, no
failure, and full-scan watermark `2026-12-15T14:10:29Z`. No capability or
controller-migration generator artifact was modified.

**Read-only current inventory fingerprint (2026-12-16 22:49 AEDT):** Called
`capability_map.inventory()` directly without invoking its output-writing main
path. For working-tree source HEAD `0bd28a6d458b07fa7bee2c3073cc2e1d1581e669`,
the live controller inventory is 370 Python files with SHA-256
`31f7d07bf34ddb9a3720a7c033ac68f97c0e05b7ef365b7820ebd58c6b01e2b3` (method:
sorted path and file-digest lines, including modified and untracked controller
files). M0 and A3 still record `f1c5021806f7c2fcc98ee5a10deddd07df59c7c36042c3ae66db1ac95d483b07`.
Kiro can use the full current fingerprint when regenerating A3/K-media; no
inventory or generated migration output was written here.

**CUDA GPU-order hardware check (2026-12-16 22:51 AEDT):** Ran
`python3 -m pytest -q tests/unit/controller/test_gpu_order.py`; all 13 tests
passed. On this host, `nvidia-smi` lists the GTX 1660 SUPER at PCI
`00000000:29:00.0` and RTX 3090 at `00000000:2F:00.0`. A CUDA runtime query
with `CUDA_DEVICE_ORDER=PCI_BUS_ID` enumerates CUDA device 0 as the GTX 1660
SUPER and device 1 as the RTX 3090. This directly verifies the PCI-order fix
for NVENC selection; runtime HLS/JMP playback evidence separately confirms
the 1660 SUPER performed transcoding.

**Jellyfin auth route-set consistency (2026-12-16 22:53 AEDT):** Cross-checked
the M0 dispatch, invalid-token and dynamic-path coverage sets after normalizing
case-insensitive paths, the `/emby` alias, and FastAPI's `{asset_path:path}`
notation. All 74 protected route forms (37 canonical endpoints and 37 `/emby`
forms) are present in the invalid-token matrix for both MediaBrowser header
types (148 total, all 401); no protected route form is missing. Every dynamic
path probe maps to one of these protected route forms. This validates route-set
coverage in the fixture, not live-provider outcomes; that parity issue remains
open. Viewer-sync attempt 2 is still live with 718 observations through
`2026-12-16T11:52:10Z`, no failure, and the old full-scan watermark.

**Live Radarr method recheck (2026-12-16 22:57 AEDT):** Ran the read-only
`qualify_live_radarr_download_status.py --sample-count 5` against Seerr's
configured Radarr instance. From 48 queue rows, the production adapter read
five distinct movies; all reported `queued`. The run performed no provider
mutation and persisted no titles, IDs, API keys or provider payloads. Evidence
is mode `0600` at
[`live-radarr-download-status-2026-12-16-225755100321.json`](</home/matt/.config/ozma/media-qualification/evidence/live-radarr-download-status-2026-12-16-225755100321.json>),
SHA-256 `663aed4bd6aab103f18bceea90764e434e6d89d088641f82cf3aaaa79ca75720`.
This confirms the live `media.radarr.download_status` positive queued-state
path only; downloading/ETA, failed import, queue transitions, pagination and
provider failures remain unqualified.

**Viewer-sync metric recheck (2026-12-16 23:01 AEDT):** PID `1167325` remains
live. Its protected report has 727 saved observations through
`2026-12-16T12:01:47Z`, no failure, and `passed=false`. Recomputed saved-row
intervals peak at 120.424 seconds because rows are added only when a sync
completion advances; the monitor's maximum polling-loop interval is 60.608
seconds. Both are below the 180-second threshold. The full-scan watermark is
still `2026-12-15T14:10:29Z` (next target `2026-12-16T14:10:29Z`), and the
24-hour observation window ends `2026-12-16T23:52:06Z`. I left the process
running.

**Live Seerr request-feed recheck (2026-12-16 23:03 AEDT):** Ran the
read-only bootstrap/continuation qualifier with the existing mode-0600 test
credentials. Seerr returned no historical items during bootstrap, the cursor
was monotonic, and no eligible viewer request arrived in the continuation
page. The qualifier made two GET requests and no provider mutation. New
mode-0600 evidence:
[`live-seerr-request-feed-2026-12-16-230303460014.json`](</home/matt/.config/ozma/media-qualification/evidence/live-seerr-request-feed-2026-12-16-230303460014.json>),
SHA-256 `c46367b4c3d9258b680cd1ce3a158e2db7f27c3f7c820d49e35a81202bfdbd25`.
This confirms bootstrap and empty-page continuation only; request arrival,
pagination with eligible entries, and provider failures remain unqualified.

**Viewer-sync live poll (2026-12-16 23:06 AEDT):** Confirmed PID `1167325`
remains live. Attempt 2 has 731 complete observations through
`2026-12-16T12:05:48Z`, no failure, and `passed=false`. The latest poll reports
three fresh scoped items; the last full-scan watermark is still
`2026-12-15T14:10:29Z`. The observed maximum polling-loop gap remains 60.608
seconds, below the 180-second limit. The 24-hour observation ends at
`2026-12-16T23:52:06Z`; keep the run active until its scheduled scan and full
window are both complete.

**Migration artifact recheck (2026-12-16 23:07 AEDT):** The Kiro artifacts
worktree remains at `9dba8c6ed` with no media artifact changes. Its
`capabilities/media/SIGNOFF.md` is still A4.7/ABI 1.4, records A3 inventory
`434842ec…`, and has 58 unchecked items; it does not represent the A4.9
multi-credential contract or current M0 provenance. The video-streams consumer
candidate remains dirty at `343aa5cc4`: its manifest and route fixture have
local ABI 1.5 edits, but the available B1.2 host is still `a37db92d3`/ABI 1.4.
These candidate changes do not clear the behavior gate. No Kiro-owned
capability or host artifacts were edited.

**Viewer-sync live poll (2026-12-16 23:09 AEDT):** Rechecked the same PID
`1167325`; it is alive with 734 complete observations through
`2026-12-16T12:08:49Z`, three fresh scoped items, no failure, and a 60.608
second maximum polling-loop gap. Its 24-hour endpoint is
`2026-12-16T23:52:06Z` (Dec 17 10:52 AEDT), but
the required next full scan is scheduled for 01:10:29 AEDT on Dec 17. Keep this
attempt running through the later condition; the report remains `passed=false`
until the observer exits.

**M0 replay and viewer-sync poll (2026-12-16 23:12 AEDT):**
`python3 docs/media-migration/m0/capture.py --check` exited successfully with
`M0 fixtures up to date`. The two `Jellyfin search failed` log lines come from
the capture's injected provider-failure cases, which are explicitly asserted
and sanitized; they are not live-provider failures. Current source digests are
catalog `0dec350a…`, HLS `66e11f80…`, and coverage `b1982e88…`. Attempt 2 is
still live at PID `1167325` with 737 observations through
`2026-12-16T12:11:49Z`, no failure and the prior full-scan watermark
`2026-12-15T14:10:29Z`; it remains `passed=false` pending the scheduled scan
and 24-hour window.

**Kodi control pre-effect failure fixtures (2026-12-16 23:18 AEDT):** Extended
the real `MediaRouter.control` workflow capture with synthetic failures in
`Player.GetItem` and the initial `Player.GetProperties` read before a pause.
Both return `provider_read_failed`, record no provider detail, and assert zero
`Player.PlayPause` effects. Regenerated all M0 fixtures and reran
`python3 docs/media-migration/m0/capture.py --check`; it reports
`M0 fixtures up to date`. The provider-RPC fixture now has 45 cases with SHA-256
`a04037caa408bfd1954ea468ebd4cdf428cd51468c5a21d2fe74e94eabf661f5`; its
coverage digest remains `b1982e8892e5776bb537d295f9225c272c549dc3018bd3e846a86a130ecce6ac`.
Attempt 2 remains live at PID `1167325` with 743 observations through
`2026-12-16T12:17:51Z`, no failure, and the prior full-scan watermark.

**K-media fixture refresh handoff (2026-12-16 23:26 AEDT):** On the next
K-media regeneration, refresh the copied `provider-rpc.json` and its provenance
from the current M0 source digest above; it now includes the two Kodi
pre-effect failure cases. The Kiro artifacts worktree remains at `9dba8c6ed`
with no media artifact changes. Viewer-sync attempt 2 is still alive at PID
`1167325` with 751 observations through `2026-12-16T12:25:53Z`, no failure,
and the prior full-scan watermark.

**Viewer-sync live poll (2026-12-16 23:34 AEDT):** PID `1167325` remains alive.
Attempt 2 has 759 completed observations through `2026-12-16T12:33:54Z`, no
failure, and maximum polling-loop gap 60.608 seconds. The full-scan watermark
is still `2026-12-15T14:10:29Z`; the next scan is scheduled at
`2026-12-16T14:10:29Z` (Dec 17 01:10 AEDT). The 24-hour window ends Dec 17 at
10:52 AEDT, so this same run must remain active through the later condition.

**Live Radarr sample expansion (2026-12-16 23:43 AEDT):** Re-ran the
read-only production `media.radarr.download_status` adapter over ten distinct
movies from the configured Radarr queue (48 rows). All ten returned `queued`;
the run made 12 GET requests total and no provider mutation. No movie title,
ID, API key, or provider payload was stored. Mode-600 evidence is
[`live-radarr-download-status-2026-12-16-234349989542.json`](</home/matt/.config/ozma/media-qualification/evidence/live-radarr-download-status-2026-12-16-234349989542.json>),
SHA-256 `949f08c4aa77e8929eb0868931d303d6d4887e2c4db23cef70343a455433e92f`.
This expands the live queued-state sample; downloading, ETA, import-failure,
queue-transition and provider-failure states remain unqualified.

**Viewer-sync attempt-2 checkpoint (2026-12-16 23:52 AEDT):** Attempt 2 had
777 observations through `2026-12-16T12:51:33Z`, no failure, and
`passed=false`. The 24-hour endpoint was `2026-12-16T23:52:06Z` (Dec 17
10:52 AEDT); the next full scan was due at `2026-12-16T14:10:29Z` (Dec 17
01:10 AEDT). This checkpoint did not satisfy either condition.

**L-media-probe locked requalification (2026-12-16 23:55 AEDT):** Re-ran
`cargo test --locked --manifest-path ozma-media-probe/Cargo.toml` in the clean
`controller-migration/l-media-probe` worktree at `2be96c6ee`. All 11 unit and
7 non-ignored library integration tests passed. The separately ignored real
media probe also passed when run explicitly with
`cargo test --locked --manifest-path ozma-media-probe/Cargo.toml --test
library probes_a_real_10_bit_av1_file_and_reads_its_rfc6381_header --
--ignored --exact`. This refreshes the standalone library qualification; it
does not qualify the generated K-media library edge or the video-streams
consumer behavior gate.

**M0 replay storage constraint (2026-12-16 23:57 AEDT):** A default
`python3 docs/media-migration/m0/capture.py --check` initially failed while
creating its synthetic authorized HLS session: `/tmp` had only 65 MB free,
below the API packager's 512 MB minimum-free reserve plus 256 MB minimum
working space. The project volume has ample capacity. Re-running the unchanged
capture with `TMPDIR` set to a private temporary directory on the project
volume completed with `M0 fixtures up to date`; the temporary directory was
removed. This is an environment storage requirement, not a fixture or HLS
behavior mismatch. With the same `TMPDIR` override,
`python3 -m pytest -q tests/unit/controller/test_media_hls.py` passed all 10
tests in 4.74 seconds.

**Viewer-sync attempt-2 interruption and attempt-3 restart (2026-12-17 00:04
AEDT):** At the next poll, PID `1167325` was absent. Attempt 2's protected
report remained at 785 observations through `2026-12-16T13:00:01Z`, with no
`finished_at`, `failure=null`, and `passed=false`; its last full scan remained
`2026-12-15T14:10:29Z`. The controller was still healthy and its sync state
remained complete, so the monitor stopped before the scheduled scan and before
its 24-hour endpoint. No success is inferred from this incomplete report.
Started attempt 3 as a detached read-only observer, PID `2447932`, report
[`attempt-3.json`](</home/matt/.config/ozma/media-qualification/evidence/jellyfin-continuous-viewer-sync-2026-12-17/attempt-3.json>), with a mode-0600 log at
`/home/matt/.config/ozma/media-qualification/evidence/jellyfin-continuous-viewer-sync-2026-12-17/attempt-3.log`.
It started at `2026-12-16T13:04:00Z`; its scheduled scan is
`2026-12-16T14:10:29Z` (Dec 17 01:10 AEDT), and its 24-hour endpoint is
`2026-12-17T13:04:00Z` (Dec 18 00:04 AEDT). At start the controller was
healthy, sync state complete, full-scan watermark `2026-12-15T14:10:29Z`, and
the scope had three fresh items. Keep attempt 3 running through both gates.

**Media migration coordination recheck (2026-12-17 01:13 AEDT):** Fetched
`origin`; the current `origin/main` is `d6e7d653728b6174a34d6c07e556f8682bbe3425`.
`python3 docs/media-migration/m0/capture.py --check` exits 0 with
`M0 fixtures up to date`. The read-only
`python3 tools/controller_migration/capability_map.py --check` still exits 1:
`controller_inventory_sha256` and `ozma_head` differ from generated inventory.
I left `capabilities/` and `tools/controller_migration/` untouched.

The Kiro artifacts worktree remains at `9dba8c6ed`; its media sign-off is
still unchecked and the generated route credential model remains singular
`context.credential`, so it cannot represent the ordered multi-source direct
stream fallback vectors. Kiro-owned K-media regeneration, current inventory,
copied M0 fixture provenance, and contract revision are still required before
sign-off. A source-to-copy digest check finds `catalog.json` stale
(`0dec350a…` source, `af468ae5…` copy), `coverage.json` stale
(`b1982e88…` source, `5f65c279…` copy), and `provider-rpc.json` absent from
the K-media copy; `hls.json` matches at `66e11f80…`. In the dirty
`r-video-streams-media-probe` candidate at
`343aa5cc4`, the HLS route/manifest parity case now passes. I reran
`cargo test --manifest-path ozma-video-streams/Cargo.toml --test behaviour --
--nocapture`: one of seven tests passed; the remaining six stop before behavior
execution because the B1.2 host at `a37db92d3` serves ABI 1.4 and rejects ABI
1.5 `forward.content_types`. This confirms the route fixture correction in
the candidate, but does not clear the consumer behavior gate or make its
uncommitted changes authoritative.

The current M0 `coverage.json` also closes the route-wide denial subgate for
controller-identity fallback: `controller_jwt_denied` and
`trusted_wireguard_denied` each exercise all 74 protected canonical and
`/emby` route forms, all returning 401. Invalid X-Emby token plus controller
JWT, and both invalid-token forms plus trusted WireGuard, likewise return 401
on all 74 forms. The dynamic-path suite covers 1,280 response probes across
320 variants. This verifies that those Ozma identities do not authorize the
protected Jellyfin routes in the Python reference. `MEDIA-JF-OZMA-FALLBACK`
remains open for route-specific authorized response and provider-outcome
parity; M0's fallback probes use fixture providers and are not live-provider
evidence.

**Live compatibility listener recheck (2026-12-17 01:27 AEDT):** The healthy
controller listens on port 7380, but its container environment has neither
`OZMA_JELLYFIN_COMPAT` nor `OZMA_AUTH_ENABLED` set, and no Jellyfin Media
Player debugging listener is available on 18766. `controller/main.py` only
constructs the compatibility runtime when the feature flag is enabled and
refuses that mode without controller authentication. Therefore no deployed
Ozma compatibility endpoint is available for live provider-outcome parity;
the existing 8096 service is the upstream Jellyfin and was left untouched.
No runtime configuration was changed.

**Migration ref refresh (2026-12-17 01:30 AEDT):** Fetched `origin` again;
`origin/main` remains `d6e7d653728b6174a34d6c07e556f8682bbe3425`, and there
are no published `origin/controller-migration/*` refs for the media artifacts
or ABI host. The artifacts and host worktrees remain at `9dba8c6ed` and
`a37db92d3`; the consumer remains the dirty `343aa5cc4` candidate.

**Current-source K-media generator report (2026-12-17):** Ran the read-only
`python3 tools/controller_migration/manifest_gen.py --report --cap media`.
It reports 128 routes, 130 operations, exact route-set equality, zero route
scope changes, 13 open issues, and `reviewed=0`. It still treats
`gpu_order.nvenc_child_environment` (`controller/media_hls.py:21`) as outside
the declared `ozma-media-probe` API, so the generated library edge and removal
of the video-streams requirement are not qualified. `capability_map.py
--check` remains stale on `controller_inventory_sha256` and `ozma_head`. No
generated artifact or migration tool was edited.
For Kiro's regeneration, map the Python reference import at
`controller/media_hls.py:21` to
`ozma-media-probe::gpu_order::nvenc_child_environment` in the media
`libraries[].api` declaration, and retain the exact-symbol B5 check; do not
model it as an RPC or a served `video-streams` dependency.

**Current media-probe crate qualification (2026-12-17 01:34 AEDT):** On
`media/ozma-media-probe` at `0bd28a6d458b07fa7bee2c3073cc2e1d1581e669`,
`cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`,
and `cargo test --locked` all pass (11 unit, 7 integration; 1 hardware-backed
integration ignored by default). Explicitly ran the ignored
`probes_a_real_10_bit_av1_file_and_reads_its_rfc6381_header` test; it passed.
This qualifies the media-owned library at this exact revision, but not the
generated K-media library edge or the video-streams consumer behavior gate.

**Live Seerr discovery recheck (2026-12-17 01:21 AEDT):** Ran
`scripts/qualify_live_seerr_discovery_api.py` with the existing private
credentials. A temporary viewer-scoped Jellyfin index completed a full scan
with zero items. The authenticated controller route returned HTTP 200 and a
joined projection with exactly one Seerr match for `movie:tmdb:10378` (Big
Buck Bunny), `availability=not_checked`, and zero viewer-catalog matches. The
report records `provider_modified: false`; the temporary index was removed.
Mode-0600 evidence is
[`live-seerr-discovery-api-2026-12-17.json`](</home/matt/.config/ozma/media-qualification/evidence/live-seerr-discovery-api-2026-12-17.json>), SHA-256 `879f696756a4bc211c923f43513e90771f6275b7446069ae75244118b6de6bbb`. AppState logged that it could not read `controller/node_tokens.json`; the discovery route does not depend on that store. This refreshes live discovery qualification only, not request fulfillment or playback.

**Test-media cleanup spot check (2026-12-17 01:25 AEDT):** Read the prior
mode-0600 Jellyfin/Seerr sample-cleanup evidence and checked the configured
isolated qualification library root. The evidence records delete HTTP 204,
zero admin search matches, and a removed sample path; the root still exists
and is empty now. No new provider item was created.

**Live Jellyfin revoked-credential recheck (2026-12-17 01:29 AEDT):** Issued
a fresh token to the dedicated qualification viewer, verified its identity,
logged out only that token (HTTP 204), and confirmed the provider rejected it
after logout (HTTP 401). The isolated catalog adapter marked sync `revoked`,
retained its synthetic row as `unknown`, and removed the temporary index. The
provider catalog was unchanged. Mode-0600 evidence:
[`live-jellyfin-revoked-catalog-credential-2026-12-17.json`](</home/matt/.config/ozma/media-qualification/evidence/live-jellyfin-revoked-catalog-credential-2026-12-17.json>), SHA-256 `47dede59f1be4ec5fb572d2982f71c1eb0957c588a2965c015a5019a138c4b6d`. This refreshes isolated credential-revocation recovery, not deployed multi-viewer recovery.

**Current media-recovery container requalification (2026-12-17 01:38 AEDT):**
Ran `python3 scripts/qualify_media_recovery_container.py --runtime podman
--api-image localhost/ozma-media-recovery-api:73685788a0cd`. The network-isolated
run restored the index and artwork, rebound the media root, started the
controller over recovered data, and verified named-viewer login, offer
selection, HTTP 206 media-range delivery, and artwork access. A second viewer
received HTTP 403 for offer selection, media range, and artwork. Host checks
verified media and artwork bytes, hashes, and private file modes. The provider
was not accessed; Podman containers and temporary work directories were
removed. Mode-0600 evidence:
[`media-recovery-container-2026-12-17-013825.json`](</home/matt/.config/ozma/media-qualification/evidence/media-recovery-container-2026-12-17-013825.json>), SHA-256 `0377d8aa9f1a9bd94cc5c6323581f286de46b2b1f3162b09660b84eca6dab58c`. This refreshes same-host, network-isolated recovery; clean-host and physical-host recovery remain open.

Viewer-sync attempt 3 ended before its scheduled full scan and did not produce
a passing report. Attempt 4 also ended without a terminal report after its
initial observation, so no success is inferred. Attempt 5 is running in the
active qualification session `18230` (process `2891654`) with protected report
[`attempt-5.json`](</home/matt/.config/ozma/media-qualification/evidence/jellyfin-continuous-viewer-sync-2026-12-17/attempt-5.json>), started at `2026-12-16T14:13:18Z`. Its baseline full-scan watermark is
`2026-12-16T14:10:57Z`; the next full scan and 24-hour observation must both
complete before acceptance. Its latest poll has 64 complete observations
through `2026-12-16T15:16:32Z`, no failure, a 60.241-second maximum poll gap,
and zero fresh items in scope; the state remains `complete`. A separate
read-only query of the healthy controller's SQLite index at `15:16:15Z`
confirms the same complete state, snapshot revision 103, zero fresh items, and
full-scan watermark `2026-12-16T14:10:57Z`. The next full scan is scheduled
for `2026-12-17T14:10:57Z`, about 23 hours after this checkpoint; the monitor
allows up to one hour of lateness before it records failure. The 24-hour
observation endpoint is `2026-12-17T14:13:18Z`.

**Viewer-sync and Rust consumer recheck (2026-12-17):** Attempt 5 remains
live (PID `2891654`). Its report now has 64 complete observations through
`2026-12-16T15:16:32Z`, a maximum poll gap of 60.241 seconds, no failure, and
`passed=false`. A fresh read-only controller SQLite query agrees at
`15:16:15Z`: state `complete`, revision 103, zero fresh items, and the old
full-scan watermark `2026-12-16T14:10:57Z`. The next scan and 24-hour endpoint
are both still upcoming.

Ran `python3 docs/media-migration/m0/capture.py --check`; it exited after
printing `M0 fixtures up to date`. The capture emitted nonfatal Jellyfin search
failure messages during rendering, so this confirms deterministic local M0
fixture freshness only; it does not replace live-provider parity evidence.

Re-ran
`cargo test --manifest-path ozma-video-streams/Cargo.toml --test behaviour --
--nocapture` in the dirty `r-video-streams-media-probe` candidate at
`343aa5cc4`. The current route/manifest parity test passes; all six behavior
tests fail before behavior execution because the B1.2 host at `a37db92d3`
serves ABI 1.4 and rejects ABI 1.5 `forward.content_types`. This is a fresh
reproduction, not a qualification pass. Keep the candidate changes
non-authoritative until a compatible host runs the behavior suite. K-media
also remains unsigned with stale copied catalog/coverage fixtures and the
unresolved `gpu_order.nvenc_child_environment` library API mapping recorded
above.

**Shared probe library and generated API recheck (2026-12-17 01:44 AEDT):**
Requalified the clean `controller-migration/l-media-probe` worktree at
`2be96c6ee` with `cargo test --locked --manifest-path
ozma-media-probe/Cargo.toml`: 11 unit tests and 7 integration tests passed;
the hardware-backed AV1 integration test remains ignored in this run. The
crate publicly exports `gpu_order::{uses_nvenc, needs_pci_order,
ffmpeg_command_uses_nvenc, nvenc_child_environment}` with parity vectors for
casefold-compatible names and NVENC-only PCI ordering. However, the current
artifacts worktree `9dba8c6ed` has not incorporated that API into either
`capabilities/media/overrides.json` or the video-streams library API table:
the media record still lists only probe, ffmpeg-provider, and formats modules,
while the Rust video-streams candidate consumes `uses_nvenc` and
`needs_pci_order`. Kiro should add the exact `gpu_order` symbols to both
consumer API inventories and rerun exact-symbol B5; no capability artifact
was edited here. The K-media SIGNOFF remains unsigned and its copied M0
catalog/coverage provenance remains stale.

**K-media fixture/sign-off recheck (2026-12-17 01:45 AEDT):** Compared the
canonical `docs/media-migration/m0/fixtures/` files with the K-media copy in
the artifacts worktree. `catalog.json` remains stale (source SHA-256
`0dec350a1c6b236bb024ca1bbd43bf657e7d8a3368513eb8080b4a237f72316c`, copy
`af468ae531504bf9e1a818ac7d2ca0d8982f28d56aaea8923108fcd26058b069`);
`coverage.json` remains stale (source
`b1982e8892e5776bb537d295f9225c272c549dc3018bd3e846a86a130ecce6ac`, copy
`5f65c279f93a31a2a5550f149bcc2a01e9fcc126b4d02b9506e30b35cebe5f78`).
`hls.json` matches at `66e11f80c61883f6dc9f89561b296535a7c5a302bee264eccc6b517fb43e906f`;
`provider-rpc.json` is present in the source (`a04037caa408bfd1954ea468ebd4cdf428cd51468c5a21d2fe74e94eabf661f5`) but absent in the K-media copy. `SIGNOFF.md` still has unchecked
items, including the multi-credential contract incompatibility. No
Kiro-owned capability artifact was changed.

**Python reference regression (2026-12-17 01:54 AEDT):** Re-ran the documented
media, Jellyfin, sharing, WireGuard, voice, media-router, and routing suite on
the current working tree rooted at `0bd28a6d4` (with pre-existing local edits):
`python3 -m pytest -q tests/unit/controller/test_media*.py
tests/unit/controller/test_jellyfin*.py tests/unit/controller/test_sharing.py
tests/unit/controller/test_wg_peering.py controller/tests/test_voice_catalog.py
controller/tests/test_voice_jellyfin.py controller/tests/test_voice_pending.py
controller/tests/test_voice_seerr.py controller/tests/test_voice_sequences.py
controller/tests/test_media_router.py tests/unit/test_routing`. All 1,071
tests passed in 142.99 seconds. This updates Python reference regression
evidence only; it does not clear Rust parity, K-media sign-off, provider/live
receiver, shadow-read, rollback, or cutover gates.

**GPU-order regression recheck (2026-12-17):** The broad reference suite above
does not select `test_gpu_order.py`; ran the dedicated selection and HLS
integration coverage with `python3 -m pytest -q
tests/unit/controller/test_gpu_order.py tests/unit/controller/test_media_hls.py`.
All 23 tests passed in 4.49 seconds. This verifies the in-code PCI device
ordering and NVENC child-environment behavior on the current Python tree; the
separate hardware-backed 1660 SUPER encode evidence and Rust parity remain
distinct gates.

**Controller migration dependency recheck (2026-12-17 02:01 AEDT):** Kiro's
current integrated migration plan records C6.1 as complete. Its final C6
report at
`/applications/data/projects/ozma-c6-full-final-20261217/report.md` is marked
`GATE PASS` with 496 passed, 37 expected refusals, 67 replaced cases, zero
pre-existing outcomes, and zero failures. The recorded node-gateway and
Python rollback sub-gates are closed. This removes C6.1 as an outstanding
media cutover prerequisite; it does not pass G-core. The current G-core
reassessment still requires C6 state/event/audit shim removal, remaining
auth/key ownership, contract/capability cutovers, and a synthetic differential
lifecycle replay. Media implementation and cutover remain gated on formal B1,
signed K-media, G-core, media Rust parity, shadow reads, and a rehearsed
single-owner rollback.

**Video-streams Rust unit recheck (2026-12-17 02:04 AEDT):** In the dirty
`controller-migration/r-video-streams-media-probe` candidate at
`343aa5cc4`, ran `cargo test --manifest-path
ozma-video-streams/Cargo.toml --lib`: all 21 unit tests passed. This includes
Python JSON integer/order fidelity vectors. It qualifies unit behavior only;
the six process/route behavior cases remain unqualified because the available
B1.2 host is ABI 1.4 and rejects the candidate's ABI 1.5 manifest field.

**Video-streams lint/format recheck (2026-12-17 02:06 AEDT):** On the same
candidate, `cargo clippy --manifest-path ozma-video-streams/Cargo.toml
--all-targets -- -D warnings` passes. `cargo fmt --manifest-path
ozma-video-streams/Cargo.toml --check` fails with rustfmt diffs across the
candidate source and tests. I left the Kiro-owned worktree unchanged; request
formatting before treating the candidate as review-ready.

**Migration ref refresh (2026-12-17 02:07 AEDT):** Ran `git fetch --prune
origin` in the media checkout. `origin/main` remains
`d6e7d653728b6174a34d6c07e556f8682bbe3425`; no
`origin/controller-migration/*` refs are published. K-media, the ABI host,
and the consumer candidate therefore remain available only in their local
worktrees at the revisions recorded above; the fetch changed no working-tree
files.

**Video-streams Rust fixture replay (2026-12-17 02:09 AEDT):** Ran
`cargo test --manifest-path ozma-video-streams/Cargo.toml --test fixtures --
--nocapture` in the same dirty candidate. Both HTTP and denied-fixture tests
fail before fixture replay: the B1.2 host parser rejects `forward.content_types`
as an unknown field and reports only ABI 1.4 fields. This confirms the host
version mismatch blocks the fixture parity gate as well as behavior tests; no
fixture comparison result is claimed.

**Current-source K-media generator recheck (2026-12-17 02:11 AEDT):** Ran
`python3 tools/controller_migration/capability_map.py --check` and
`python3 tools/controller_migration/manifest_gen.py --report --cap media`.
The inventory check still exits 1 because `controller_inventory_sha256` and
`ozma_head` are stale. The media report remains 128 routes / 130 operations,
exact A3 route-set equality, zero scope changes, 13 open issues, and
`reviewed=0`; it explicitly still fails to classify
`controller/media_hls.py:21`'s `gpu_order.nvenc_child_environment` against the
declared `ozma-media-probe` API. No Kiro-owned capability or migration-tool
file was edited.

**Locked media-probe requalification (2026-12-17 02:13 AEDT):** Re-ran
`cargo test --locked --manifest-path ozma-media-probe/Cargo.toml` in the clean
`controller-migration/l-media-probe` worktree at `2be96c6ee`. All 11 unit and
7 non-ignored integration tests passed; the hardware-backed AV1/RFC 6381 test
remains ignored in the default run. This confirms the library's locked
reference/parity suite at the current commit, not the unrecorded K-media
library edge or video-streams behavior gate.

**Real-file AV1 probe requalification (2026-12-17 02:14 AEDT):** Explicitly
ran the ignored media-probe test with
`cargo test --locked --manifest-path ozma-media-probe/Cargo.toml --test
library probes_a_real_10_bit_av1_file_and_reads_its_rfc6381_header --
--ignored --exact`. It passed against the local ffmpeg/ffprobe/libaom-av1
source. This adds current real-file probe evidence; it does not establish
hardware decoding, Rust media-worker parity, or the generated library edge.

**Media-probe format/lint requalification (2026-12-17 02:15 AEDT):** On the
same clean `controller-migration/l-media-probe` commit `2be96c6ee`,
`cargo fmt --manifest-path ozma-media-probe/Cargo.toml --check` and
`cargo clippy --locked --manifest-path ozma-media-probe/Cargo.toml
--all-targets -- -D warnings` both pass. Together with the locked unit,
integration, and explicit real-file AV1 probe results above, this completes
the local library quality checks at this revision. The generated K-media edge
and video-streams consumer behavior remain unqualified.

**Video-streams route-fixture refresh (2026-12-17 02:22 AEDT):** In the
isolated `controller-migration/r-video-streams-media-probe` candidate at
`343aa5cc4`, `python3 ozma-video-streams/fixtures/capture.py --check`
reproduced stale `fixtures/http.json` and `fixtures/denied.json`. Regenerated
those two captures from the current Python reference. The changed files are
small (two JSON lines in each), and a second `capture.py --check` reports
`fixtures are current`. The targeted
`manifest_is_the_contract_plus_listed_deltas` test passes (1/1). Re-ran the
fixture integration suite; HTTP and denied-fixture replay still stop before
execution because the available B1.2 host at `a37db92d3` serves ABI 1.4 and
rejects `forward.content_types` as an unknown field. Thus the stale route
fixtures are corrected, while the host-dependent video-streams behavior gate
remains blocked. K-media's separate copied M0 fixture provenance remains
stale and unsigned.

**Continuous viewer-sync attempt 5 live checkpoint (2026-12-17 02:25 AEDT):**
Confirmed the existing observer process PID `2891654` is still running; it was
not restarted. Its latest report has 73 observations through
`2026-12-16T15:25:34Z`, no failure, and a maximum poll gap of 60.418 seconds.
A separate read-only query against the running `ozma-controller` SQLite index
at `15:25:18Z` matched the report: state `complete`, revision 103, zero fresh
items, and last full-scan watermark `2026-12-16T14:10:57.734195Z`. The next
full-scan target is `2026-12-17T14:10:57.734195Z`; the 24-hour observation
window ends at `2026-12-17T14:13:18.716952Z`. Both acceptance conditions are
still pending, so viewer-sync qualification remains open.

**Controller cutover dependency recheck (2026-12-17 02:26 AEDT):** The current
Kiro artifacts worktree's migration plan records C6.1 node-gateway/ownership
and Python rollback as complete (full C6: 496 passed, 37 expected refusals,
67 replaced, zero failures; C7 conformance: 1 passed; focused node-gateway and
rollback suite: 489 passed). This is a read-only cross-check of the DAG update;
its plan file is modified in that worktree and the gate report was not present
there for independent replay. G-core is explicitly still not passed: remaining
items include lifecycle/auth and key ownership, event/audit consumers, route
parity, contract/capability cutovers, and the synthetic differential lifecycle
replay. `R-media.cut` therefore remains gated on G-core, independently of the
media-probe and K-media blockers above.

**K-media source artifact consistency recheck (2026-12-17 02:29 AEDT):**
Read-only inspection of the shared `capabilities/media/` artifacts confirms
that their versions are internally inconsistent and cannot be signed as-is:
`manifest.json` declares contract ABI 1.2 and still requires
`org.ozma.controller.video-streams`; `SIGNOFF.md` identifies A4.7, SDK revision
7, ABI 1.4, and inventory `434842ecd7e3…`; `contract.md` identifies A4.8,
ABI 1.2. The contract prose describes direct-stream ticket-first then
MediaBrowser-header fallback, but its route declarations still use singular
`credential` fields, which cannot express both present values or the M0
invalid-ticket plus valid-header 206 vectors. The available artifact copy
therefore needs one consistent regeneration against the ordered
`context.credentials` contract and current inventory, followed by its copied
fixture/provenance refresh and sign-off. `capabilities/` remains untouched.

**Local host revision inventory (2026-12-17 02:30 AEDT):** Rechecked the
available local controller/capability worktrees before treating the ABI
mismatch as external. `ozma-b11` is the ABI 1.1 host; `ozma-b12` and the
B5 media-library worktree use the ABI 1.4 / A4.7 host at `a37db92d3`. No
local ABI 1.5 host is available for video-streams' `forward.content_types`,
and no ABI 1.6 host is available for K-media's ordered `context.credentials`.
Do not adapt the media candidate back to ABI 1.4: that would remove the
forwarded content-type policy and ordered credential semantics needed by the
accepted contract and M0 vectors. Host/SDK contract advancement and regenerated
K-media artifacts remain required migration inputs.

**M0 source fixture requalification (2026-12-17 02:32 AEDT):** Re-ran
`python3 docs/media-migration/m0/capture.py --check` against the current Python
reference; it exited 0 with `M0 fixtures up to date`. The capture emitted
nonfatal Jellyfin search failures while rendering fixture-provider cases.
Current source digests are catalog
`0dec350a1c6b236bb024ca1bbd43bf657e7d8a3368513eb8080b4a237f72316c`, HLS
`66e11f80c61883f6dc9f89561b296535a7c5a302bee264eccc6b517fb43e906f`, and
coverage
`b1982e8892e5776bb537d295f9225c272c549dc3018bd3e846a86a130ecce6ac`. This
revalidates the Python reference fixtures only; the copied K-media artifacts
remain stale and unsigned.

**Continuous viewer-sync attempt 5 checkpoint (2026-12-17 02:33 AEDT):**
The same observer PID `2891654` remains alive. Its latest report has 80
observations through `2026-12-16T15:32:36Z`, no failure, and a 60.418-second
maximum poll gap. The controller remained healthy; an independent read-only
SQLite query returned the matching completion time `15:32:20Z`, full-scan
watermark `2026-12-16T14:10:57.734195Z`, complete state, revision 103, and zero
fresh items. The target scan (`2026-12-17T14:10:57.734195Z`) and minimum
observation endpoint (`2026-12-17T14:13:18.716952Z`) remain pending. Do not
restart this run.

**Python reference regression requalification (2026-12-17 02:36 AEDT):** On
working tree `0bd28a6d4`, reran the documented media/Jellyfin/sharing/
WireGuard/voice/media-router/routing suite:

```sh
python3 -m pytest -q \
  tests/unit/controller/test_media*.py \
  tests/unit/controller/test_jellyfin*.py \
  tests/unit/controller/test_sharing.py \
  tests/unit/controller/test_wg_peering.py \
  controller/tests/test_voice_catalog.py \
  controller/tests/test_voice_jellyfin.py \
  controller/tests/test_voice_pending.py \
  controller/tests/test_voice_seerr.py \
  controller/tests/test_voice_sequences.py \
  controller/tests/test_media_router.py \
  tests/unit/test_routing
```

All 1,071 tests passed in 116.89 seconds. This requalifies the Python
reference at the current working tree; Rust parity, K-media sign-off,
provider/receiver, shadow-read, rollback, and cutover gates remain separate.

**Continuous viewer-sync attempt 5 checkpoint (2026-12-17 02:36 AEDT):** The
same observer PID `2891654` remains alive. Its report has 83 observations
through `2026-12-16T15:35:36Z`, no failure, and maximum poll gap 60.418
seconds. The controller's independent read-only SQLite result exactly matches
the latest completion time `15:35:20Z`, full-scan watermark
`2026-12-16T14:10:57.734195Z`, complete state, revision 103, and zero fresh
items. The scheduled scan and 24-hour window remain pending; do not restart
the run.

**Migration origin refresh (2026-12-17 02:37 AEDT):** Ran
`git fetch --prune origin`. `origin/main` remains
`d6e7d653728b6174a34d6c07e556f8682bbe3425`, and no
`origin/controller-migration/*` refs are published. The local artifacts and
host candidates remain at `9dba8c6ed`, `a37db92d3` (ABI 1.4), and
`b3a568390` (ABI 1.1); no newer K-media or compatible-host handoff is
available from origin.

**Continuous viewer-sync attempt 5 checkpoint (2026-12-17 02:38 AEDT):**
The same observer PID `2891654` is still running. Its report has 84
observations through `2026-12-16T15:36:36Z`, with no failure; the maximum gap
remains 60.418 seconds. At `15:37:21Z`, the healthy controller's read-only
index query remained complete at revision 103 with zero fresh items and the
same last full-scan watermark, `2026-12-16T14:10:57.734195Z`. The monitor is
waiting for its scheduled scan and 24-hour endpoint.

**GPU-order and shared probe requalification (2026-12-17 02:39 AEDT):** On
Python working tree `0bd28a6d4`,
`python3 -m pytest -q tests/unit/controller/test_gpu_order.py
tests/unit/controller/test_media_hls.py` passed all 23 tests in 4.76 seconds.
In the clean `controller-migration/l-media-probe` worktree at `2be96c6ee`,
`cargo test --locked --manifest-path ozma-media-probe/Cargo.toml` passed 11
unit and 7 integration tests (one real-media probe ignored by default);
`cargo fmt --manifest-path ozma-media-probe/Cargo.toml --check` and
`cargo clippy --locked --manifest-path ozma-media-probe/Cargo.toml
--all-targets -- -D warnings` passed. The ignored 10-bit AV1/RFC 6381 probe
also passed when run explicitly. This reconfirms the Python GPU selection and
the standalone shared library at its current commit; it does not qualify the
generated K-media library edge, video-streams behavior, or Rust media worker.

**Continuous viewer-sync attempt 5 checkpoint (2026-12-17 02:39 AEDT):**
Observer PID `2891654` remains alive with 86 observations through
`2026-12-16T15:38:37Z`, no failure, and maximum poll gap 60.418 seconds. The
controller's read-only index query matches the report's completion timestamp
`15:38:21Z`, full-scan watermark `2026-12-16T14:10:57.734195Z`, complete
state, revision 103, and zero fresh items. Both scheduled completion
conditions remain outstanding.

**K-media generator and fixture-copy recheck (2026-12-17 02:40 AEDT):** The
read-only `manifest_gen.py --report --cap media` still reports 128 routes,
130 operations, exact route-set equality, zero scope changes, 13 open issues,
and `reviewed=0`; it fails to map `gpu_order.nvenc_child_environment` to the
`ozma-media-probe` API. `capability_map.py --check` exits 1 because
`controller_inventory_sha256` and `ozma_head` are stale. The current copied
M0 files remain mismatched: catalog source/copy SHA-256 are
`0dec350a…` / `af468ae5…`, coverage is `b1982e88…` / `5f65c279…`, and
`provider-rpc.json` is missing; `hls.json` matches at `66e11f80…`. The media
manifest still declares ABI 1.2 and requires video-streams, while SIGNOFF has
0 checked and 58 unchecked items. These checks reconfirm Kiro-owned
regeneration, library API mapping, current M0 copy/provenance, and sign-off as
open; no file under `capabilities/` or `tools/controller_migration/` was
changed.

**Continuous viewer-sync attempt 5 checkpoint (2026-12-17 02:42 AEDT):**
Observer PID `2891654` remains live with 89 observations through
`2026-12-16T15:41:38Z`, no failure, and maximum poll gap 60.418 seconds. The
controller is healthy; its read-only index row exactly matches the reported
completion time `15:41:22Z`, watermark `2026-12-16T14:10:57.734195Z`, state
`complete`, revision 103, and zero fresh items. Its target scan and full
observation endpoint remain pending.

**Continuous viewer-sync attempt 5 checkpoint (2026-12-17 02:44 AEDT):**
Observer PID `2891654` is still alive. Its report has 91 observations through
`2026-12-16T15:43:38Z`, no failure, and maximum poll gap 60.418 seconds. The
controller's read-only index query matches completion `15:43:23Z`, watermark
`2026-12-16T14:10:57.734195Z`, complete state, revision 103, and zero fresh
items. The scheduled full scan and 24-hour endpoint remain pending.

**Live Radarr method requalification (2026-12-17 02:44 AEDT):** Ran the
read-only `scripts/qualify_live_radarr_download_status.py --sample-count 5`
against Seerr's configured Radarr instance. The queue page had 48 records;
the production adapter read five distinct queue movies and reported `queued`
for all five. The run made no provider mutations and recorded no titles, IDs,
keys, or provider payloads. Mode-0600 evidence:
[`live-radarr-download-status-2026-12-17-024423104628.json`](</home/matt/.config/ozma/media-qualification/evidence/live-radarr-download-status-2026-12-17-024423104628.json>).
This requalifies the Python adapter only; the Rust `media.radarr.download_status`
contract and implementation remain pending K-media and B1.

**Live Seerr request-feed requalification (2026-12-17 02:45 AEDT):** Ran
`python3 scripts/qualify_live_seerr_request_feed.py` with the existing
mode-0600 qualification credentials. Bootstrap completed with a cursor and
zero historical requests; continuation kept the cursor monotonic and returned
zero eligible viewer updates. The adapter made two read-only `GET /request`
calls (`take=1`, then `take=50`); no provider mutation occurred. Protected
evidence:
[`live-seerr-request-feed-2026-12-17.json`](</home/matt/.config/ozma/media-qualification/evidence/live-seerr-request-feed-2026-12-17.json>).
This qualifies the Python Seerr feed behavior only; the Rust media methods and
K-media contract remain pending.

**Live Seerr scoped-discovery requalification (2026-12-17 02:45 AEDT):** Ran
`python3 scripts/qualify_live_seerr_scoped_discovery.py` with the existing
mode-0600 qualification credentials. Seerr returned exactly one Big Buck Bunny
match (`movie:tmdb:10378`); the Seerr user is linked to the configured viewer.
Jellyfin viewer-scoped search returned HTTP 200 with zero catalog matches, so
availability was `unavailable`. No request was submitted and neither provider
was modified. Mode-0600 evidence:
[`live-seerr-scoped-discovery-2026-12-17.json`](</home/matt/.config/ozma/media-qualification/evidence/live-seerr-scoped-discovery-2026-12-17.json>).
This is live Python adapter evidence; it does not close the Rust media method,
K-media or viewer-sync gates.

**Continuous viewer-sync attempt 5 checkpoint (2026-12-17 02:46 AEDT):**
The existing observer PID `2891654` remains alive. Its report has 93
observations through `2026-12-16T15:45:39Z`, no failure, and maximum poll gap
60.418 seconds. The healthy controller's read-only index query exactly
matches completion `15:45:23Z`, watermark `2026-12-16T14:10:57.734195Z`,
complete state, revision 103, and zero fresh items. The scheduled full scan
and 24-hour endpoint are still pending.

**Viewer-sync attempt 5 storage failure and fresh attempt 6 (2026-12-17
02:56 AEDT):** Attempt 5 terminated with exit 1 after its Docker exec failed
with `no space left on device` while creating `/tmp/runc-process…`; its failure
handler then also failed to persist because the filesystem was full. The last
persisted attempt-5 report remains intact at 94 observations through
`2026-12-16T15:46:39Z`. A mode-0600 sidecar records the terminal error at
[`attempt-5-observer-failure.json`](</home/matt/.config/ozma/media-qualification/evidence/jellyfin-continuous-viewer-sync-2026-12-17/attempt-5-observer-failure.json>).
I reclaimed 498 MB of APT package-download cache and removed an inactive,
Nov-8 Buildah temporary cache after checking that no Buildah process or open
file used it; 3.7 GB is now available. Started attempt 6 as PID `3549102` with
a new mode-0600 report at
[`attempt-6.json`](</home/matt/.config/ozma/media-qualification/evidence/jellyfin-continuous-viewer-sync-2026-12-17/attempt-6.json>).
Its first observation is complete at revision 103 with zero fresh items and
baseline full-scan watermark `2026-12-16T14:10:57.734195Z`. The scheduled
full scan is `2026-12-17T14:10:57.734195Z`; the new 24-hour observation
endpoint is `2026-12-17T15:56:16.142292Z`. Attempt 6 has not passed; continue
polling this same process and monitor storage headroom.

**Viewer-sync attempt 6 live recheck (2026-12-17 02:58 AEDT):** PID
`3549102` remains running and its protected report remains mode 0600. Two
observations are persisted; the latest at `2026-12-16T15:57:16Z` reports
complete state, revision 103, zero fresh items, and the baseline watermark.
The controller's independent read-only SQLite query at `15:57:26Z` matches
those values. Report gap is 60.216 seconds, with no failure; disk headroom
remains 3.7 GB. The full-scan and 24-hour conditions are still pending.

**Viewer-sync attempt 6 checkpoint (2026-12-17 03:00 AEDT):** The same
observer PID `3549102` is active with three persisted observations; the latest
is `2026-12-16T15:58:16Z`, complete at revision 103 with zero fresh items and
no failure. The independent controller query at `15:58:26Z` matches the
current completed timestamp and baseline full-scan watermark. The report is
still mode 0600, the maximum observed gap is 60.225 seconds, and free space
remains 3.7 GB. Qualification remains pending both scheduled conditions.

**API route-governance requalification (2026-12-17 03:00 AEDT):** On Python
working tree `0bd28a6d4`,
`python3 -m pytest -q tests/unit/controller/test_api_governance.py` passed all
23 tests in 23.31 seconds. This qualifies the current controller API-governance
suite; it does not refresh the separate controller-migration inventory hash
or generated K-media artifacts.

**Viewer-sync attempt 6 checkpoint (2026-12-17 03:00 AEDT):** PID `3549102`
remains alive with five persisted observations. The latest at
`2026-12-16T16:00:17Z` matches a read-only controller query at completion
`15:59:26Z`: complete state, revision 103, zero fresh items, baseline
full-scan watermark `2026-12-16T14:10:57.734195Z`. Maximum poll gap remains
60.225 seconds, no failure is recorded, and storage headroom remains 3.7 GB.
The scheduled full scan and minimum 24-hour observation endpoint are pending.

**Viewer-sync attempt 6 checkpoint and storage monitor (2026-12-17 03:02
AEDT):** PID `3549102` remains active with six observations through
`2026-12-16T16:01:17Z`; its latest row matches the controller read-only query
at `16:01:27Z` (complete, revision 103, zero fresh items, baseline watermark),
with no failure and a 60.225-second maximum gap. Disk headroom is 3.2 GB at
this check. `/var/log/syslog` is 506,546,063 bytes and Docker reports 11.82 GB
of images with 7.41 GB unused; I did not remove logs or images. Continue
monitoring both the qualification and storage headroom.

**Viewer-sync attempt 6 checkpoint (2026-12-17 03:04 AEDT):** Observer PID
`3549102` remains active with eight observations through
`2026-12-16T16:03:18Z`, no failure, and maximum poll gap 60.417 seconds. The
read-only controller index query at `16:03:27Z` matches complete state,
revision 103, zero fresh items, and watermark
`2026-12-16T14:10:57.734195Z`. Disk headroom remains 3.2 GB. The scheduled
full scan and 24-hour endpoint remain pending.

**Viewer-sync attempt 6 checkpoint (2026-12-17 03:05 AEDT):** PID `3549102`
remains live with nine observations through `2026-12-16T16:04:18Z`, complete
state, revision 103, zero fresh items, no failure, and a 60.417-second maximum
poll gap. The controller's read-only SQLite query at `16:04:28Z` matches the
latest completion and baseline full-scan watermark. Disk headroom remains 3.2
GB. Scheduled scan and full observation conditions remain pending.

**Video-streams candidate recheck (2026-12-17 03:07 AEDT):** In the isolated
`controller-migration/r-video-streams-media-probe` worktree at
`343aa5cc4`, `python3 ozma-video-streams/fixtures/capture.py --check` reports
`fixtures are current`; the focused
`manifest_is_the_contract_plus_listed_deltas` behavior test passes (1/1). The
full behavior suite still fails before route behavior executes: six tests
cannot decode the manifest because the available B1.2 host at `a37db92d3`
serves ABI 1.4 and rejects `forward.content_types` as an unknown field. Thus
the old stale-fixture finding is cleared at this candidate revision, while
the ABI host mismatch remains the active video-streams behavior gate. This
does not qualify K-media, which remains unsigned with stale copied fixtures and
inconsistent contract metadata. Attempt 6 viewer-sync observer PID `3549102`
is still live with ten healthy observations through `2026-12-16T16:05:18Z`;
the latest is complete at revision 103 with zero fresh items and the baseline
watermark. Disk headroom is 3.2 GB. The scheduled full scan and 24-hour
observation endpoint remain pending.

**Viewer-sync attempt 6 checkpoint (2026-12-17 03:09 AEDT):** PID `3549102`
is still active; its protected report is mode 0600 with twelve observations
through `2026-12-16T16:07:18Z`, no failure, and 60-second polling. The
independent read-only controller check at `16:08:29Z` reports a healthy
container and sync complete at revision 103, zero fresh items, with baseline
full-scan watermark `2026-12-16T14:10:57.734195Z`. Disk headroom is 3.1 GB.
The scheduled scan and 24-hour observation conditions remain pending.

**M0 source and migration-input recheck (2026-12-17 03:11 AEDT):**
`python3 docs/media-migration/m0/capture.py --check` exits successfully with
`M0 fixtures up to date`. The current source fixture SHA-256 values are
catalog `0dec350a1c6b236bb024ca1bbd43bf657e7d8a3368513eb8080b4a237f72316b`,
HLS `66e11f80c61883f6dc9f89561b296535a7c5a302bee264eccc6b517fb43e906f`,
coverage `b1982e8892e5776bb537d295f9225c272c549dc3018bd3e846a86a130ecce6ac`,
and provider RPC
`a04037caa408bfd1954ea468ebd4cdf428cd51468c5a21d2fe74e94eabf661f5`.
These are source fixtures only; the copied K-media `catalog.json` and
`coverage.json` are stale and `provider-rpc.json` remains absent. After
`git fetch --prune origin`, there are still no published
`origin/controller-migration/*` refs; the available B1.2 host remains
`a37db92d3`/ABI 1.4. Attempt 6 PID `3549102` remains live with 16 healthy
observations through `2026-12-16T16:11:19Z`, no failure, and zero fresh items.
Its scheduled full scan and 24-hour endpoint remain outstanding.

**Rust media-probe release-gate requalification (2026-12-17 03:13 AEDT):**
The clean `controller-migration/l-media-probe` worktree at `2be96c6ee` passes
`cargo test --locked` (11 unit and 7 non-ignored integration tests), the
explicit ignored real 10-bit AV1/RFC 6381 probe (1/1), `cargo fmt --check`,
and locked all-target Clippy with warnings denied. This verifies the standalone
crate and its current Python parity vectors; K-media still needs to regenerate
the declared library API edge, and the video-streams ABI host gate remains
separate. The attempt-6 viewer-sync observer PID `3549102` remains active; its
report still needs the scheduled full scan and 24-hour observation before it
can pass.

**K-media manifest diagnostic and viewer-sync checkpoint (2026-12-17 03:14
AEDT):** The read-only
`python3 tools/controller_migration/manifest_gen.py --report --cap media`
reports 128 routes, 130 operations, exact route-set equality, zero route-scope
changes, 13 open issues, and `reviewed=0`. It still cannot classify the A2
import `controller/media_hls.py:21` of
`gpu_order.nvenc_child_environment` as part of the `ozma-media-probe` library
API, so the generated edge and sign-off are not ready. No Kiro-owned artifacts
were changed. Attempt 6 PID `3549102` remains active; the protected report has
18 complete observations through `2026-12-16T16:13:20Z` with no failure. The
independent read-only controller query at `16:13:30Z` matches complete state,
revision 103, zero fresh items, and full-scan watermark
`2026-12-16T14:10:57.734195Z`. The scheduled full scan and 24-hour window
remain outstanding.

**M0 route-by-route dynamic fallback audit (2026-12-17 03:18 AEDT):**
Strengthened `capture.py` so it fails if any protected dynamic route template
is absent from the path-fallback matrix, any of the four auth contexts is
missing for a path-value variant, a response is outside 401/403/404, or error
JSON contains non-error fields. `python3 docs/media-migration/m0/capture.py`
regenerated the fixtures and the deterministic `--check` passed. Independent
catalog/coverage audit confirms all 36 normalized protected dynamic route
templates, 320 invalid path-value variants, four contexts per variant, and
1,280 response cases; every response is an error/miss and carries no useful
JSON fields. `capture.py` SHA-256 is
`e41908b6a601dc8fe4892c68a64c072b558af6bb1c47f4f0eb33df7cd347aecd`; updated
`coverage.json` SHA-256 is
`284468ef8687928deb8a77f5d60267f47db1e94c8899b783ccf11c6ef5a46ae6`.
This closes dynamic-path fallback coverage for the Python reference only;
route-specific provider parity, remaining body-shape intersections, copied
K-media fixtures, and contract behavior remain open. No Kiro-owned artifacts
were changed.

**Viewer-sync attempt 6 and storage checkpoint (2026-12-17 03:25 AEDT):**
PID `3549102` remains active with a mode-0600 report containing 29 complete
observations through `2026-12-16T16:24:22Z`. The independent read-only
controller query at `16:24:33Z` matches complete state, revision 103, zero
fresh items, and the baseline full-scan watermark. No failure is recorded.
Root filesystem headroom is 2.2 GB. APT archives are only 252 KB, `/var/tmp`
is 180 KB, and no Buildah/Podman cache or process is present; Docker reports
7.41 GB reclaimable images and 805 MB reclaimable volumes. I left those images
and volumes intact because they are not classified as disposable caches and
may contain useful local data. Monitor disk and the same observer process; the
full-scan and 24-hour conditions are still pending.

**M0 user-ID shape-matrix invariant requalification (2026-12-17 03:31 AEDT):**
Extended `capture.py` to require all 22 malformed user-query routes × five
value classes × both MediaBrowser credential forms (220 cases), plus both
PlaybackInfo aliases × five malformed/unknown body `UserId` classes × both
header forms (20 cases). The capture fails on a missing/duplicate context,
route, value class, or unexpected response class. Regeneration and
`python3 docs/media-migration/m0/capture.py --check` both pass. `coverage.json`
records 22/2 routes, five classes, and two credential forms for the query/body
matrices. Current SHA-256 values: `capture.py`
`d9201026a551ebcd43bc3d51ad0282a8a5ce831a2d3f2c934b50d74527a990a1`,
`coverage.json`
`f77a7e89ded904462f37b2af087115fe8eaa4c94064a9721f26c41955dfcd054`.
This tightens two user-ID shape dimensions only; the wider provider/auth and
body-shape intersections remain open. No Kiro-owned artifacts were changed.

**Viewer-sync attempt 6 storage recovery (2026-12-17 03:35 AEDT):** Root
headroom had fallen to 1.2 GB while the observer remained healthy. Inspection
found `/var/log/syslog.1`, a 758 MB rotated log dated Dec 13 with no open file
handle; logrotate is configured to compress older logs. Compressed that rotated
log to `/var/log/syslog.1.gz`, preserving its contents; it occupies 107 MB and
headroom recovered by about 0.8 GB. No Docker images or volumes were removed.
Attempt 6 PID `3549102` is still live with 39 observations through
`2026-12-16T16:34:25Z`, no failure, complete sync at revision 103 and zero
fresh items. Full-scan and 24-hour conditions remain pending; headroom is 1.9
GB at this check.

**M0 session-event shape-matrix invariant (2026-12-17 03:38 AEDT):** Added a
capture invariant for Playing, Progress, and Stopped across canonical and
`/emby` routes, both MediaBrowser credential forms, and all eight malformed or
unknown identifier/field classes. All 96 combinations are required, with 72
validation responses (422) and 24 unknown-resource responses (404).
Regeneration and `python3 docs/media-migration/m0/capture.py --check` pass.
`capture.py` SHA-256 is
`b4b780cdc78db90523ba408ad22540de5c7d7e77b35e991ef8d2394048008dc3`, and
`coverage.json` SHA-256 is
`e6da3db8505a62b1c7a0169c48a6440be7f509b8ac40d3d28baa893ed29501b3`.
Other body-shape cross-products and provider/auth parity remain open.

**M0 PlaybackInfo shape-matrix invariant (2026-12-17 03:44 AEDT):**
`capture.py` now enforces all five top-level body-shape classes, ten boolean
coercion/rejection cases, and ten nested profile-shape classes on each
canonical/`/emby` × X-Emby/MediaBrowser-Authorization combination. It checks
422 for malformed top-level and boolean inputs, preserved false coercion to
`NoCompatibleStream`, and fail-closed nested profiles with `NoCompatibleStream`
and no media sources. Regeneration and `python3
docs/media-migration/m0/capture.py --check` pass. Current `capture.py` SHA-256:
`44232ece937cbdc9dc76a1d3765aca19662c436eb4703cebb456816a4b123f7c`.
The unchanged coverage digest is
`e6da3db8505a62b1c7a0169c48a6440be7f509b8ac40d3d28baa893ed29501b3`.
Provider/auth parity and other request-body intersections remain open.

**M0 compatibility size-boundary invariants (2026-12-17 03:49 AEDT):**
Capture now enforces all Playback/BitrateTest combinations (two aliases × six
size classes × two credentials = 24 cases), including exact response lengths
for sizes 1 and 5,000,000. It also enforces Sessions/Capabilities/Full at
65,536 and 65,537 bytes across both aliases and both credential forms (eight
cases); fixtures retain only body length and SHA-256. Regeneration and
`python3 docs/media-migration/m0/capture.py --check` pass. Coverage records 8
successful bitrate replies and 16 rejected sizes, plus four 204 and four 413
session-capability responses. `capture.py` SHA-256:
`141ca00efa165a29d7a709149e439ab10c7bd14148a612b48effa3b293062db4`;
`coverage.json` SHA-256:
`39cba61273fc2cf47e63eb50ddb5e0bcd93c9f511406b6c90b6755d46a3bfc50`.
Attempt 6 remains live with 54 healthy observations through
`2026-12-16T16:49:28Z`; its read-only controller query matches complete state,
revision 103, zero fresh items, and the baseline full-scan watermark. Disk
headroom is 2.6 GB. The scan and 24-hour conditions remain pending.

**Media-probe library qualification recheck (2026-12-17 03:57 AEDT):** On
`media/ozma-media-probe` at `0bd28a6d4`, `cargo test --locked --offline`
passes all 11 unit tests and 7 integration tests; one real-media probe remains
ignored because it requires a local FFmpeg/libaom setup. This rechecks the
committed `gpu_order` API and Python M0 parity vectors without network access.
It does not qualify K-media's generated library edge, its copied fixtures, or
the ABI-dependent video-streams behavior gate. The root filesystem has 861 MB
available at this check; the media workspace filesystem has 6.9 TB available.
K-media and controller migration artifacts were not modified.

**Current M0/K-media handoff audit (2026-12-17 03:58 AEDT):**
`TMPDIR=/applications/data/projects/ozma/.m0-check.Rxd6Y7 python3
docs/media-migration/m0/capture.py --check` exits 0 with `M0 fixtures up to
date`. The source hashes are catalog
`0dec350a1c6b236bb024ca1bbd43bf657e7d8a3368513eb8080b4a237f72316b`, HLS
`66e11f80c61883f6dc9f89561b296535a7c5a302bee264eccc6b517fb43e906f`, coverage
`7e320c947eeab58ba9b1eab9f0ab6c190d75f5893b49a484fae030c9c84fefef`, and
provider RPC
`a04037caa408bfd1954ea468ebd4cdf428cd51468c5a21d2fe74e94eabf661f`.
In the authoritative `ozma-artifacts` worktree, copied catalog is
`af468ae531504bf9e1a818ac7d2ca0d8982f28d56aaea8923108fcd26058b069`, copied
coverage is `5f65c279f93a31a2a5550f149bcc2a01e9fcc126b4d02b9506e30b35cebe5f78`,
HLS matches, and copied `provider-rpc.json` is absent. Thus the source capture is
current while K-media copies/provenance are not. That worktree's
`SIGNOFF.md` remains unchecked at A4.7 / ABI 1.4 with stale inventory hash
`434842ecd7e31b1377083fffac277ab279d7cead4c13f18cc2cafc60fc6dd1bc`.
Read-only `python3 tools/controller_migration/manifest_gen.py --report --cap
media` in `ozma-artifacts` exits 2: its library API record names
`routing.probe.probe_av1_rfc6381_codec`, which the validator says is not a
top-level definition. Regenerate K-media against A4.9 / ABI 1.6, fix the API
symbol paths and include the full `gpu_order` surface, refresh all M0 copies
and provenance, then rerun the report and behavior gates before sign-off.

**Python media-probe consumer requalification (2026-12-17 04:03 AEDT):** On
the current Python reference working tree,
`PYTHONDONTWRITEBYTECODE=1 TMPDIR=/applications/data/projects/ozma python3 -m
pytest -q -p no:cacheprovider tests/unit/controller/test_gpu_order.py
tests/unit/controller/test_media_hls.py` passes 23 tests in 4.55 seconds.
This rechecks Python GPU-order behavior and the HLS consumer integration; it
does not clear the generated K-media library-edge issue or Rust-host behavior
gate. The authoritative `ozma-artifacts` worktree remains at `9dba8c6ed` with
only its controller migration plan modified; root filesystem headroom is 869
MB at this check.

**Viewer-sync attempt 6 live checkpoint (2026-12-17 04:04 AEDT):** Confirmed
observer PID `3549102` is still running. Its mode-0600 report has 68
observations, no failure, maximum observed poll gap 60.555 seconds, and latest
state complete at revision 103 with zero fresh items. The last full-scan
watermark remains `2026-12-16T14:10:57.734195Z`; the next scan is due
`2026-12-17T14:10:57.734195Z`, and the 24-hour observation ends
`2026-12-17T15:56:16.142292Z`. The gate remains open until the scheduled scan
and minimum duration are both recorded and the observer reports a pass.

**K-media generator source-snapshot clarification (2026-12-17 04:06 AEDT):**
The `manifest_gen.py --report --cap media` error in `ozma-artifacts` is caused
by that worktree's stale `controller/routing/probe.py` (SHA-256
`97643bc5bc2edfa0ca4e5b5906c263004d32f8890ee1a39157819f7791529bf1`), which
does not define `probe_av1_rfc6381_codec`. The current Python reference file
(SHA-256 `078fbd2122340c93b3cafc9f78bda6f0e6690502d21792edbf35715213fc9a37`)
does define it. The current-tree generator runs and reports the separate
unmapped `gpu_order.nvenc_child_environment` import instead. Refresh the
artifacts worktree's controller snapshot before interpreting or correcting the
library symbol record; then regenerate inventory, M0 copies and K-media from
one consistent source revision and rerun the contract report.

**A3 inventory freshness recheck (2026-12-17 04:07 AEDT):** Current-tree
`python3 tools/controller_migration/capability_map.py --check` exits 1 because
`controller_inventory_sha256` and `ozma_head` changed. Current-tree
`python3 tools/controller_migration/manifest_gen.py --report --cap media`
exits 0 with 128 routes, 130 operations, exact route-set equality, zero scope
changes, zero redundant overrides, and 13 open contract issues; its first
issue remains the missing `gpu_order.nvenc_child_environment` library API
mapping. K-media generation therefore needs both a refreshed A3 snapshot and
the complete shared-library API record before the sign-off review can proceed.

**Live Radarr download-status requalification (2026-12-17 04:08 AEDT):** Ran
`qualify_live_radarr_download_status.py --sample-count 10` with the protected
Seerr qualification credentials. The read-only run observed 48 queue rows and
queried 10 distinct movies through the production adapter; all 10 returned
`queued`. It made 12 provider requests, performed no mutation, and persisted
no titles, IDs, API keys or provider payloads. Mode-0600 evidence is
[`live-radarr-download-status-2026-12-17-040814749820.json`](</home/matt/.config/ozma/media-qualification/evidence/live-radarr-download-status-2026-12-17-040814749820.json>),
SHA-256 `34edacb10bbf3747e12ca504c0728ddcd4b16d0e342c8b63305ac1cd8ae7131b`.
This strengthens only the live queued-state sample; downloading/ETA, failed
import, queue transitions, pagination and provider-failure behavior remain
unqualified.

**Python media/Jellyfin/voice reference regression (2026-12-17 04:11 AEDT):**
On the current reference working tree,
`PYTHONDONTWRITEBYTECODE=1 TMPDIR=/applications/data/projects/ozma python3 -m
pytest -q -p no:cacheprovider tests/unit/controller/test_media_*.py
tests/unit/controller/test_jellyfin_*.py controller/tests/test_media_router.py
controller/tests/test_voice_{catalog,jellyfin,pending,seerr,sequences}.py`
passes 365 tests in 50.68 seconds. This requalifies the Python media,
Jellyfin and voice reference paths; Rust worker parity and K-media contract
gates remain separate. Viewer-sync attempt 6 is still running as PID `3549102`;
its protected report has 75 healthy observations through
`2026-12-16T17:10:32.954875Z`, zero fresh items, maximum poll gap 60.555
seconds, no failure, and the previous full-scan watermark. Its next full scan
and 24-hour endpoint remain pending. Root filesystem headroom is 865 MB.

**GPU-order library-record handoff detail (2026-12-17 04:12 AEDT):** In
K-media `overrides.json`, add Python module `gpu_order` to the shared library's
source/API record and enumerate the stable exports
`uses_nvenc`, `ffmpeg_command_uses_nvenc`, `needs_pci_order`, and
`nvenc_child_environment`. The current A2 report specifically sees
`controller/media_hls.py:21` importing `gpu_order.nvenc_child_environment`;
the video-streams consumer also imports the pure NVENC predicates. Regenerate
from the refreshed controller snapshot first, then confirm both consumer
imports map to the library and the whole-capability requirement is removed
only after B5 validates the edge.

**Provider-fixture versus live-state audit (2026-12-17 04:13 AEDT):** Current
Python M0 provider fixtures cover Radarr ETA/matching, complete and paged reads,
second-page matches, bounds, queue changes, failed downloads, authorization
rejection, malformed responses and timeout (`radarr.json`, 11 cases). The
45-case `provider-rpc.json` and 8-case `seerr-feed.json` include Jellyfin,
Kodi, Home Assistant, Seerr and sanitized provider-failure cases. These are
deterministic Python-reference vectors, not live provider parity. The latest
live Radarr run still observed only 10 `queued` items; nonqueued and provider
failure states need live evidence or remain explicitly unqualified. Current
origin advertises no `controller-migration/*` refs, and the Kiro artifacts,
B1.2 host, and video-streams consumer worktrees remain at `9dba8c6ed`,
`a37db92d3`, and `343aa5cc4` respectively.

**L-media-probe style and static-analysis recheck (2026-12-17 04:14 AEDT):**
On `media/ozma-media-probe` at `0bd28a6d4`, `cargo fmt --all -- --check` and
`cargo clippy --locked --offline --all-targets -- -D warnings` both exit 0.
Together with the passing locked offline tests above, this clears the local
format/lint/test checks for the standalone library; the ignored real-media
probe and generated K-media/B5 consumer edge remain separate qualification
items. Root filesystem headroom is 863 MB.

**Real AV1 probe requalification (2026-12-17 04:15 AEDT):** On
`media/ozma-media-probe` at `0bd28a6d4`,
`TMPDIR=/applications/data/projects/ozma PYTHONDONTWRITEBYTECODE=1 cargo test
--locked --offline --test library
probes_a_real_10_bit_av1_file_and_reads_its_rfc6381_header -- --ignored
--exact` passes 1/1 with the local FFmpeg/libaom toolchain. The current
standalone library now passes locked tests, formatting, warning-free Clippy,
and the explicit real-media probe; the generated K-media/B5 edge is still
unqualified. Root filesystem headroom fell to 779 MB after this check. A
read-only recent-large-file scan found `/var/log/syslog` at about 512 MB, with
only about 15 KB growth during the interval; no large recent file explained
the available-space change, and no data was removed.

**Viewer-sync attempt 6 live poll (2026-12-17 04:18 AEDT):** Confirmed PID
`3549102` remains active. The mode-0600 report advanced to 82 observations
through `2026-12-16T17:17:34.441042Z`, remains complete at revision 103 with
zero fresh items and no failure, and records maximum poll gap 60.555 seconds.
Its last full-scan watermark is still `2026-12-16T14:10:57.734195Z`; the
scheduled next scan and 24-hour endpoint remain pending. Root filesystem
headroom is 858 MB at this check.

**Viewer-sync attempt 6 poll (2026-12-17 04:20 AEDT):** The same live observer
PID `3549102` advanced to 85 observations through
`2026-12-16T17:20:35.082287Z`. It remains complete at revision 103 with zero
fresh items, no failure, and maximum poll gap 60.555 seconds. No new full scan
has completed yet. Root filesystem headroom is 850 MB.

**Home Assistant provider credential check (2026-12-17 04:21 AEDT):** Read
only the variable-presence metadata from the running `ozma-controller`
container; `OZMA_HA_URL`, `OZMA_HA_TOKEN`, and `OZMA_TV_ENTITY` are all unset.
No values were displayed and no service was contacted. Live Home Assistant
wake/readback remains unqualified until those settings are provisioned.

**Viewer-sync attempt 6 poll (2026-12-17 04:22 AEDT):** The same observer PID
`3549102` remains live with 86 observations through
`2026-12-16T17:21:35.293894Z`, zero fresh items, no failure, and maximum poll
gap 60.555 seconds. The full-scan watermark remains
`2026-12-16T14:10:57.734195Z`; the scheduled scan and 24-hour endpoint are
still pending. Root filesystem headroom is 775 MB.

**Local compatible-host inventory (2026-12-17 04:23 AEDT):** Read-only
worktree inspection found B1.1 host branch `controller-migration/b1-1-host`
at `b3a568390` and B1.2 host branch `controller-migration/b1-2-host` at
`a37db92d3`; B1.2's results identify ABI 1.4 as its latest implemented
revision. No newer controller-migration branches are published on `origin`,
and no local ABI 1.6 host worktree is available. Thus the ordered
`context.credentials` vectors still cannot be exercised against a compatible
host/worker pair. Root filesystem headroom is 771 MB; no generated artifacts
or host files were changed.

**A4.9 ABI 1.6 credential-context conformance (2026-12-17 04:25 AEDT):** The
clean local SDK candidate `controller-migration/a49-credential-context` at
`1a6d8b17` passes the focused
`Revision9Credentials` conformance suite (3 tests). The checks cover declared
source ordering, preserving all present credential values, stripping every
declared source from forwarded headers/query, ABI 1.6 validation, and log
redaction. The golden cases include invalid-ticket/header fallback shapes, but
they are generic edge vectors; route-specific canonical and `/emby` M0 vectors
still need to be incorporated into regenerated K-media. This does not qualify
the ABI 1.4 Rust host or Rust host/worker interop. Root filesystem headroom is
771 MB.

**A4.9 against M0 direct-stream vectors (2026-12-17 04:27 AEDT):** Using the
clean SDK candidate `1a6d8b17`'s `edge_credentials` and revision-9 route
declaration, an ephemeral assertion replay checked the current sanitized M0
catalog inputs. Six canonical/`/emby` HTTP 206 vectors (invalid ticket with
each valid MediaBrowser header form, plus both valid-ticket priority cases)
preserved present values in declaration order and stripped them from forwarded
headers/query. Both alias HTTP 401 ticket-only vectors also passed extraction
and stripping checks. No credential values were printed. This establishes
that ABI 1.6's candidate edge representation can carry the Python reference
vectors; it does not execute the Rust host or media handler and does not
replace copying these exact vectors into regenerated K-media/conformance.

**Viewer-sync attempt 6 poll (2026-12-17 04:27 AEDT):** PID `3549102`
remains active with 92 observations through `2026-12-16T17:27:36.584319Z`.
The latest sync is complete at revision 103 with zero fresh items, no failure,
and maximum observed poll gap 60.555 seconds. Full-scan watermark remains
`2026-12-16T14:10:57.734195Z`; the scheduled next scan and 24-hour endpoint
are still pending. Root filesystem headroom is 769 MB.

**Complete local host-worktree ABI inventory (2026-12-17 04:28 AEDT):**
Parsed the main repository's current `git worktree list`: among 137 worktrees,
48 contain `ozma-capability/src/wire.rs`. None advertises capability contract
revision 8 or later, and none declares the ABI 1.6 ordered credential field.
This confirms the SDK A4.9 conformance cannot be exercised against any local
Rust controller host; the host/worker compatibility gate requires a new
external host revision. Root filesystem headroom is 767 MB.

**Media migration worktree survey and viewer-sync recovery (2026-12-17 07:36
AEDT):** Inspected all 137 registered main-repository worktrees and the nested
SDK worktrees. The only `capabilities/media/SIGNOFF.md` copies are the main
checkout and `ozma-artifacts`; both remain A4.7 / ABI 1.4 with 58 unchecked
items. `ozma-artifacts` is `9dba8c6ed` and has only its controller migration
plan modified. The clean A4.9 SDK candidate is
`/applications/data/projects/ozma-wt/sdk-a49-credential-context` at
`1a6d8b17`; its three ABI 1.6 credential conformance tests and the eight M0
edge-vector assertions pass, but it is not a Rust host. The clean media-probe
library worktree is `2be96c6ee`. The only video-streams media-probe consumer
candidate is dirty at `343aa5cc4`; it remains host-blocked. No R-media worker
branch/worktree exists. Published branches named for media concerns are audio
session/control or integration-wrapper work, not the controller media
capability.

Viewer-sync attempt 6 is terminal/incomplete: its process is absent, its
mode-0600 report ends at 150 observations (`2026-12-16T18:25:49.018637Z`)
with no pass or recorded failure, and a zero-byte `.json.tmp` remains. The
controller is healthy; targeted system-log checks found no OOM or kill record.
Started attempt 7 in the existing tmux server as PID `1122127`, with protected
report/log files (mode 0600). Its first observation is complete at revision
103 with zero fresh items; the next full scan is due
`2026-12-17T14:10:57.734195Z` and the 24-hour endpoint is
`2026-12-17T20:35:25.557628Z`. It must complete both gates before passing.
No Kiro-owned capability, generator, SDK, or host files were modified.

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
media-router API and plugin selection initially reported 86 passed and 1 failed
in 15.56 seconds. The sole failure is the inherited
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
`cargo fmt --all -- --check` passes. The explicitly ignored real 10-bit AV1
probe also passes 1/1 with local FFmpeg/libaom. This qualifies only the
isolated crate at that source revision; it does not satisfy K-media, B1,
G-core, ABI 1.6 host interop, media parity, or cutover.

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
24-hour observation endpoint (`2026-12-17T20:35:25.557628Z`) remain pending. The
report is mode 0600 and the observer remains untouched.

**Independent discovery and router regression (2026-12-17):** The discovery
peer/field tests and media router API/plugin, runtime wiring, and workflow suites
pass 92 tests in 14.66 seconds. This is local deterministic regression evidence;
it does not change the open Rust host, K-media, or live provider qualification
gates.

**I5 stale owner-receipt vectors and M0 replay (2026-12-17):** Added readiness
vectors now also encode removed-encoder and combined wrong-owner/destination
receipts as explicit Rust parity cases; the Python reducer tests show these
receipts cannot confirm state or cause effects. A pytest parameterized runner
now executes every declared I5 readiness vector against the Python reducer; all 13 corpus cases pass in the 17-test owner-trace module. Owner, encoder,
destination and feedback transitions cancel pending deltas and invalidate
confirmed playback to `unknown`. Owner replacement increments generation and
withdraws feedback until the current generation is rebound; a stale owner cannot
rebind it. Receipts require the exact pending delta and current owner/encoder/
destination identity plus generation, and are consumed once. A valid current
receipt causes exactly one owner effect. No I2 Rust native/WASM implementation
or independently captured live media-owner trace is available; these vectors
are portable parity fixtures only. The authoritative source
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
Read-only inspection of `/home/matt/.config/ozma/media-qualification/evidence/jellyfin-continuous-viewer-sync-2026-12-17/attempt-8.json` found mode `0600`, 137 observations through `2026-12-17T05:07:10.434127Z`, latest sync complete at revision 103 with zero fresh items, and `passed=false` with no failure or finish time. Full-scan watermark remains `2026-12-16T14:10:57.734195Z`; scheduled next full scan is `2026-12-17T14:10:57.734195Z`, and minimum observation endpoint is `2026-12-18T02:50:39.233449Z`. The observer process remains live and was not interacted with.

The read-only host/candidate inventory still identifies B1.2 at `a37db92d3` (ABI 1.4), A4.9 SDK candidate at `1a6d8b1` (ABI 1.6 Python conformance only), K-media artifact worktree at `9dba8c6ed`, and media-probe crate at `2be96c6ee`; no ABI 1.6 Rust host or R-media worker worktree is available. Concrete host-worker handoff: implement ordered `context.credentials` at ABI 1.6, run canonical and `/emby` M0 invalid-ticket/valid-header fallback vectors through Rust host and media worker, and record exact trace, source revisions, and results before formal B1. Media handoff remains candidate-only: review the isolated refreshed-source and `gpu_order` API input patch, refresh A3 and copied M0 provenance in the artifact-owner tree, dispose of the 12 remaining K-media issues, and obtain media Codex review plus signed contract. I5 has 13 Python-executed readiness vectors, including owner/encoder/destination replacement, feedback withdrawal and stale/single-use receipt cases; implement them in the I2 Rust native/WASM verifier and capture an independent media-owner trace before claiming I5 parity. G-core, Rust media implementation/parity, shadow-read and single-owner rollback remain separate gates. Do not start `R-media.impl` or cutover.

**I5 controller/Rust handoff (2026-12-18):** Source fixture:
`docs/media-migration/i5-readiness-vectors.json` (13 machine-executed cases;
`rust_acceptance` is normative for the port). Python oracle:
`controller/media_owner_trace.py`; run
`python3 -m pytest -q -p no:cacheprovider tests/unit/controller/test_media_owner_trace.py`.
Implement the same transition contract in the SDK I2 portable resolver/verifier
and run the exact corpus natively and under WASM: each delta/receipt/feedback
bind requires matching owner, encoder and destination identity and positive
integer generation (booleans are invalid); owner replacement increments
owner-generation and cancels deltas, invalidating state to unknown and requiring
fresh feedback binding; encoder loss and destination change cancel affected
deltas, invalidate confirmed playback and require a fresh feedback bind;
feedback-only withdrawal cancels pending deltas and refuses controls but keeps
the last confirmed playback state; stale or duplicate binds/receipts are refused;
one exact receipt for the active binding consumes one pending delta and yields
exactly one effect.
Compare full before/after state for every refusal, cancelled and accepted delta
IDs, binding generations, confirmed state and provenance, feedback availability,
pending receipt consumption, and effect count, not only return codes. Include a
late receipt delivered after feedback withdrawal and after destination change,
including one that carries the new destination identity but names the cancelled
old delta; both must leave state byte-for-byte unchanged. Report compiler/target,
corpus digest, expected/actual traces and native/WASM results.
This handoff does not claim I2 parity: the I2 owner must supply Rust code and
runs, and Media must supply an independently captured owner trace from a real
consumer before I5 can close. Every refusal must leave the full state unchanged;
a stale receipt after feedback withdrawal or destination change (including one
with the new sink identity but the cancelled delta ID) must not confirm playback
or consume any effect. ABI 1.6 ordered-credentials host interop and formal B1,
K-media signoff, G-core and R-media gates remain independent prerequisites.
**I5 late-receipt parity vectors (2026-12-18):** Added a refused late receipt
after feedback withdrawal, plus destination-change receipts for both the old
binding and the new sink/generation paired with the cancelled delta. The
`rust_acceptance` checklist now requires byte-for-byte state preservation on
refusal and explicitly tests the new-sink/old-delta attack. The Python vector
evaluator now also compares the full reducer state around every refusal and
checks cancellation-ledger extension, accepted-delta append, exact receipt
consumption, single effect and confirmed encoder/destination binding. The focused
owner-trace plus invalidation suites pass **21 tests** in 0.15 seconds after the
corpus acceptance update. Rust native/WASM remains
unavailable, so these vectors do not close I2/I5 parity.
The readiness corpus, reference assertion and invalidation regression changes are
selectively committed locally as `9af2dfd962` (`Add stale-receipt I5 readiness
vectors`); the inherited worker modules and plan file were excluded from that
commit. Current readable `ozma-b12/ozma-controller/gate/B12-RESULTS.md` documents
the B1.2 host at ABI 1.4 (recorded 2026-12-15), not ABI 1.6 ordered-credential
interop. The B12 report proves earlier 1.4 host tests only; it is not evidence
for the required ABI 1.6 Rust host/worker vectors or formal B1 handoff. The
separate SDK A4.9 candidate remains Python-only with no compatible Rust host in
the surveyed worktrees.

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

**Checkpoint recovery and final focused rerun (2026-12-17):** Inspection of
local commit `2c2f972` found the discovery engine's two existing `api_port`
assignments removed by selective replay, and a previously uncommitted partial
origin-test file had been committed. Restored the tracked playback RPC regression
tests from the parent commit, restored API-port conversion after the new strict
raw-port validation, and completed the origin test module in the working tree.
The accidentally included playback-test deletion was removed from the worktree;
the committed discovery engine now retains its conversions. After these repairs,
API-origin, peer discovery/TXT fields, I5 owner trace, HLS encoder, and Kodi RPC
tests pass together: 113 passed in 5.12 seconds. The SDK media profile suite
remains blocked in this checkout by absent `sdk/spec/schemas/media/` schemas
(7 failures are `FileNotFoundError`; 27 other tests pass). No attempt was made to
copy schemas from protected worktrees. External A4.9/ABI 1.6 Rust host interop,
formal B1, K-media generation/signoff, G-core, I5 Rust parity, R-media
implementation/cutover, and viewer-sync full-scan/24-hour acceptance remain open.

**Acquisition evidence boundary validation (2026-12-17):** `AcquisitionRecord`
now rejects blank or oversized provider request IDs and evidence beyond the
supported 1,000-character bound, matching the checks already applied when
transitioning persisted acquisition records. This prevents constructing and
persisting records that cannot be safely accepted through the state-transition
API. `tests/unit/controller/test_media_index.py`,
`tests/unit/controller/test_media_catalog_runtime.py`, and
`controller/tests/test_voice_seerr.py` pass together: 107 passed in 24.26
seconds. No provider was contacted. Host/K-media signoff and Rust parity gates
remain open as recorded above.

**GE12 recipient-outcome qualification and Graphic Equalisation (2026-12-17):**
The protected attempt-8 manifest remains unchanged and its observer was not
interacted with. Its current report records 137 observations through
`2026-12-17T05:07:10.434127Z`, complete Jellyfin sync at revision 103, zero fresh
items, maximum observed poll gap 60.353 seconds, and no failure. It does not yet
record the scheduled post-baseline full scan or complete its 24-hour window;
`passed=false`, with no finish time. This is sender/worker continuity evidence
only: the unchanged container start and repeated completed sync observations do
not establish that a recipient actually played or saw media.

Separate, previously captured recipient evidence exists but is not joined to
attempt 8: Jellyfin Media Player 1.12.0 completed provider-backed H.264/AAC
playback with position advance, pause/resume and seek; Chromium evidence records
virtual-output audio/video, seek/pause/resume, HLS error recovery, and manifest /
segment recovery after controller restart. A network-isolated container
recovery record proves restored index/media/artwork, named-viewer HTTP 206 range
and artwork reads, and second-viewer HTTP 403 denial. These prove recipient
outcomes for those separate runs, not continuous receipt or playback during the
24-hour sync trial. The sanitized protected evidence records are
`jmp-provider-backed-playback-2026-12-16.json` (captured
`2026-12-16T11:03:41.099957Z`, SHA-256
`dbb221f3599f903b868e010615a9e4fa4108d29451709b9684e8c6cab23bb494`),
`native-media-controller-browser-2026-12-16-164813055902.json` (captured
`2026-12-16T05:48:13.055617Z`, SHA-256
`c7fbceb1304e578b1de9ed8b7eca30ce07c94b93629d866fdc7cffd1c88ea01f`), and
`media-recovery-container-2026-12-17-013825.json` (captured
`2026-12-17T01:38:25+11:00`, SHA-256
`0377d8aa9f1a9bd94cc5c6323581f286de46b2b1f3162b09660b84eca6dab58c`). The
attempt-8 report itself is
`jellyfin-continuous-viewer-sync-2026-12-17/attempt-8.json`, mode 0600; its
current digest changes as the observer appends observations, so the read-only
ledger records its timestamp/count rather than pinning a mutable hash. All files
remain protected; identifiers, provider payloads, and private media bytes are
not copied here.

GE12 decision at this gate: preserve the current trial, manifest, observer,
approval and isolation safeguards; do not restart, interrupt, or perturb it.
The present zero-fresh-item and no-failure observations cannot be scored as
zero recipient incidents: the trial does not observe recipient playback,
visible interruptions, or missed recipient obligations, and no exposure-linked
incident denominator is available. Adequacy at the recipient remains
unestablished for this trial. Contribution is plausible but not isolated: sync
continuity, separate receiver playback, and separate recovery runs have not been
compared on a shared trace or against removal/substitution. Comparative
alternative cost is also unmeasured; there are no matched measurements of
observer polling/storage, recipient interruption, recovery time, displaced
media work, or the cost of less frequent polling, event-driven sync, or a
reconciliation-only alternative. These options are not currently shown to be
admissible substitutes for the viewer's freshness obligations.

Before deciding to retain, change, or end this arrangement, use a permitted
recipient-observed qualification that joins sender revision/sync transitions to
actual playback and recovery outcomes under the same source trace. Count
exposure and interruptions before recovery, distinguish pending/failed/unknown
from verified playback, then compare the existing cycle with no-change and a
safe substitute while measuring recipient adequacy, contribution and costs by
payer/horizon. Do not reinterpret the present trial as a recipient-success,
zero-incident, or efficiency claim. Its scheduled scan, 24-hour completion, and
all independent ABI 1.6, B1, K-media, G-core and R-media gates remain open.

**I5 owner-replacement fixture extension (2026-12-18):** Added an explicit
owner-replacement transition to the Python reference trace and readiness corpus.
Replacing the playback owner advances its binding generation, cancels queued
deltas and withdraws feedback until the new owner/generation is explicitly bound.
Encoder removal and destination change also invalidate confirmed playback to
`unknown`, and controls remain refused until feedback is rebound to the exact
current owner, encoder, and destination generations. Feedback-only withdrawal
cancels deltas and refuses new controls while preserving the last confirmed
playback state. Stale, boolean-generation, and duplicate-bind attempts are
refused; receipts must match the exact queued delta and active feedback binding,
and are consumed once. The corpus has 13 machine-executed Python reference
vectors; `tests/unit/controller/test_media_owner_trace.py`: 17 passed after
these changes. The final scoped regression set passed 119 tests across I5,
media identity, media index and Jellyfin catalog; JSON validation passed. This
remains a Python fixture, not I2 Rust native/WASM parity or a live media-owner
trace; those gates remain open.

**I5 invalid receipt-state refusal (2026-12-18):** The reference reducer now
rejects unsupported or non-string owner-confirmed playback states before
consuming the pending delta or changing confirmed state. The readiness corpus
includes boolean and unsupported-string receipt states, then verifies a valid
receipt can still consume that same pending delta exactly once. `tests/unit/controller/test_media_owner_trace.py`: 17 passed; the 13-case corpus parses as JSON. Source and vector changes were selectively committed as `da8bd19e76` (`Reject invalid media owner receipt states`). The corpus remains Python reference evidence only and does not qualify I2 Rust native/WASM parity or a live owner trace.

The follow-up mutated-receipt regression was committed separately as `7f644c4e53` (`Test mutated owner receipts are rejected`). It alters a queued delta's operation/value, verifies refusal without consuming the pending delta or changing confirmed state/effects, then confirms the original receipt succeeds once. Final focused set: **120 passed**; JSON parsing and Python compilation passed.

**Provider capability numeric evidence validation (2026-12-18):** The tracked
provider-neutral media contract now rejects booleans and non-finite timing
values, plus non-integer or boolean requests-per-minute values. Previously NaN
and infinity could serialize to non-standard JSON numbers, while booleans passed
integer comparisons. The focused contract suite covers malformed numeric evidence and existing
polling/version/provider-authority checks. Follow-up hardening also rejects an
arbitrary-size integer that overflows `math.isfinite`; the latest focused run
passed **11 tests**. The fix was selectively committed as
`8151fb225f` (`Reject overflowing media capability timings`). This is repository
contract validation only; no provider or runtime qualification was performed.

**I5 stale receipt after binding-loss vectors (2026-12-18):** Extended the
feedback-withdrawal and destination-change readiness cases with late receipts for
already-cancelled deltas, including a stale delta presented with the new
 destination generation. Tightened the corpus evaluator so every refused
transition preserves the complete reducer state, cancelled IDs extend the durable
cancellation ledger, accepted IDs append only the matching pending delta, and a
confirmed receipt consumes its exact delta, increments effects once, and confirms
the current encoder/destination binding. Rust parity handoff requires the same
full-state checks. `test_media_owner_trace.py` plus
`test_media_owner_trace_invalidation.py`: **21 passed** in 0.15 seconds. This is
Python executable oracle evidence only; no SDK Rust native/WASM implementation or
independent live owner trace is available, so I5 remains open.

**I5 mutated receipt replay refusal (2026-12-18):** The focused owner-trace
suite now proves that a receipt carrying a modified operation/value is refused,
leaves the original pending delta and confirmed playback intact, and does not
increment effects; the exact queued delta can then be accepted once. The
expanded scoped regression set passed **120 tests** across I5, media identity,
media index, and Jellyfin catalog. JSON parsing and Python compilation passed.
This adds Python oracle coverage only; Rust native/WASM and live-owner parity
remain open.

**Malformed Unicode identity refusal (2026-12-18):** Canonical identity
projection now leaves provider or item metadata unresolved when strings contain
unpaired surrogate code points that cannot be UTF-8 encoded; reviewed local
external IDs receive the same rejection. This avoids uncaught encoding failures
and invalid canonical IDs. Identity, media-index, owner-trace, and placement
focused tests passed **109**, with one unrelated shared-library placement test
deselected because its inherited SDK golden fixture is absent at
`sdk/conformance/golden/shared-media-library.json`. The attempted unfiltered
run had 109 passes and that single fixture-not-found failure. No provider was
contacted. This is Python metadata behavior only; Rust parity and K-media gates
remain open.

Full-goal audit (2026-12-18): I5 now has a selectively reviewed local Python
reference commit and executable reference vectors, but no Rust native/WASM
port or independent live media-owner trace. Jellyfin sync/recovery, discovery,
metadata and playback qualification work is recorded above; attempt 8 remains a
separate pending sender-continuity trial, not a recipient playback result.
K-media remains candidate-only with 12 issues and unsigned contract; A4.9 / ABI
1.6 host interop and formal B1 are unavailable. G-core, Rust media implementation
and parity, shadow-read, single-owner rollback and cutover remain gated. Do not
claim the delivery DAG complete or start implementation/cutover past these gates.

The I5 source and vector files were selectively reviewed and committed locally
as `c2fc2b7556` (`Add I5 owner binding readiness vectors`); the follow-up source,
test, and vector correction was selectively committed as `4ccfcaa73` (`Require
current media owner feedback binding`). Inherited and mixed worktree changes
were excluded. The GE12 ledger update and metadata-identity change remain
uncommitted because their surrounding hunks overlap inherited plan/test changes
and cannot be isolated confidently with the commit helper.

**Attempt-8 read-only refresh (2026-12-18):** The protected report remains mode
0600 and unchanged by this worker. It records 250 observations through
`2026-12-17T07:01:36.300106Z`; the latest reports complete sync at revision 103,
zero fresh items and no failure. `passed=false`, `finished_at=null`, the last
full-scan watermark is still `2026-12-16T14:10:57.734195Z`, and the next scan /
24-hour completion conditions remain pending. This is sender continuity only;
no recipient-playback or recovery outcome is inferred. Preserve the active
observer and manifest; do not restart or perturb it.

**K-media handoff refresh (2026-12-18):** The artifact-owner directory
`/applications/data/projects/ozma-wt/ozma-artifacts/capabilities/media` is
readable; the previously cited `ozma-artifacts-kmedia-repro` checkout is absent.
Its current `manifest.json` declares capability contract ABI 1.2 and requires
`org.ozma.controller.video-streams` 1.0. `SIGNOFF.md` remains A4.7 / ABI 1.4
with singular credential context, so no A4.9 / ABI 1.6 approval, formal B1, or
K-media signoff is evidenced. Do not patch this artifact tree or regenerate
from an unavailable generator checkout. The existing concrete media handoff
remains to repair generator input (`gpu_order.nvenc_child_environment` in the
library API), refresh artifact provenance, resolve the remaining 12 K-media
issues, and obtain media Codex review and signed contract. No ABI 1.6 Rust host
or R-media worker is available; the controller handoff stays ordered
`context.credentials` interoperability plus canonical and `/emby` M0 malformed-
ticket / valid-header cases and exact traces before B1. `R-media.impl`, G-core,
parity, shadow-read, rollback, and cutover remain blocked on their independent
acceptance evidence.

**K-media AV1 probe metadata candidate (2026-12-18):** Reproduced the
generation failure in a disposable copy without editing the owner checkout. The available
`ozma-artifacts` owner worktree (`cc53576b24fbda07cdf9da95e5e2cef263c099cf`)
contains generator `tools/controller_migration/manifest_gen.py` and the K-media
`overrides.json`; its `controller/routing/probe.py` lacks the top-level
`probe_av1_rfc6381_codec` definition still listed in the library API. The exact
`--report --cap media` error is `libraries['ozma-media-probe']:
routing.probe.probe_av1_rfc6381_codec is not a top-level definition`.
Reproduced from a disposable copy under `/applications/data/projects/ozma/`.
Adding the probe implementation from the current worker controller source to
that copy makes report generation deterministic (two reports byte-identical;
128 routes, 130 operations, 144 issues, zero reviewed) and allows candidate
artifact generation. The generated candidate still declares ABI 1.2 and the
video-streams requirement; it is not a signoff artifact. `--check` remains
blocked because the A3 inventory hash `f1c5021806f7` does not match the copied
live tree `5b6c7a167b4e`. The current source regression file
`tests/unit/test_routing/test_probe.py` passes **13 tests**. An isolated M0 replay
is unavailable because this artifact snapshot omits `docs/media-migration/m0`;
the worker checkout's M0 command also cannot resolve absent
`docs/controller-migration/ownership-map.json`.

Prepared `/applications/data/projects/ozma/kmedia-probe-av1-metadata.patch`
for Kiro: it adds the missing top-level AV1 probe and `shutil` import to
`controller/routing/probe.py`. This is a candidate source-input correction, not
a patch to the generator or Kiro-owned input. The artifact owner should apply
it to their matching controller snapshot, rerun A3 and M0 capture generation,
then regenerate media contract/library API, refresh copied fixture provenance,
resolve the 144 report issues, and seek media Codex sign-off. ABI 1.6 ordered
credential context and a compatible Rust host remain absent; formal B1, G-core,
R-media implementation/parity, shadow-read, rollback, and cutover remain gated.
No Kiro-owned checkout was modified; the latest read-only attempt-8 observation
had 282 observations through `2026-12-17T07:33:43.287394Z`, mode 0600, no recorded
failure or finish, and the prior full-scan watermark unchanged.

**Current Python provider playback regression (2026-12-18):** Full Jellyfin
catalog sync now validates `/Users/Me` against the configured user ID before
requesting any catalog pages, preventing a credential for another viewer from
populating the configured principal's index. Regression coverage asserts that
mismatched identity causes no item request, marks prior catalog state unknown,
and leaves existing rows intact. The focused Jellyfin catalog and HLS package
suites pass **56 tests** in 5.55 seconds on the current worktree. These exercise
viewer-scoped catalog/readback and local HLS package behavior; they are not a
live-provider run, recipient playback proof, Rust parity, or gate closure.
Attempt 8 remains a separate sender-continuity trial; preserve its manifest and
observer until its full-scan and duration conditions complete.

**Viewer identity guard follow-up (2026-12-18):** Both full and incremental
Jellyfin catalog sync validate `/Users/Me` against the configured viewer before
fetching catalog items. A wrong-viewer incremental poll now has explicit
regression coverage: it requests no delta items, records the catalog unavailable,
and preserves existing rows as unknown. The refreshed catalog and local HLS
regression suites pass **57 tests** in 5.24 seconds. No live provider was
contacted. The protected attempt-8 report remains mode 0600 with 290
observations through `2026-12-17T07:41:45.010187Z`; no failure or finish is
recorded, and the full-scan watermark remains `2026-12-16T14:10:57.734195Z`.
This is sender continuity only, not recipient playback evidence.
**Bounded Jellyfin error response handling (2026-12-18):** Catalog sync no
longer reads error response bodies before returning a sanitized HTTP-status
failure. This avoids consuming arbitrarily large untrusted provider payloads on
error. A streaming mock regression asserts the 503 body iterator is never
entered, while the prior catalog is preserved as unknown and sync state becomes
unavailable. The combined I5 owner-trace, Jellyfin catalog, and local HLS suites
pass **76 tests** in 5.37 seconds. This is local Python regression evidence; no
provider was contacted and no migration gate is closed.
**VMAF scratch-estimate input validation (2026-12-18):** Scratch-space planning
now rejects malformed, non-finite duration/frame-rate values and malformed
geometry through the worker's sanitized planning error rather than leaking
conversion exceptions or reaching unsafe arithmetic. Added deterministic tests
for valid estimates, NaN/infinity, malformed width and probe container shapes.
`tests/unit/controller/test_media_optimization_worker.py`: **17 passed** in
0.72 seconds. This changes Python optimization safety only; it does not close
provider, Rust parity, or migration gates.

**Media probe input hardening (2026-12-18):** Both the offline optimization
worker and local-library registrar reject malformed FFprobe JSON structures
before downstream indexing or catalog publication. The worker validates stream
and chapter row shapes, codec metadata, video geometry and scratch estimates;
the registrar rejects non-object roots/stream rows, boolean video dimensions,
and missing, boolean or negative audio/subtitle indexes. Indexed audio/subtitle
streams require codec names. Deterministic tests cover malformed roots, rows,
nested tags/dispositions, missing video streams, malformed format objects,
NaN/infinity and boolean/invalid geometry. The optimization worker, model and
local-library suites pass **32 tests** in 5.36 seconds, including generated-media
range delivery and malformed audio/subtitle indexes.

**Missing-video optimization job refusal (2026-12-18):** FFprobe output with no
video stream now fails as a sanitized `OptimizationWorkerError` inside the
worker's guarded execution block. Previously `next()` raised `StopIteration`
after claim, bypassing the failure-state update. A job-level regression verifies
that the job becomes failed, source bytes remain unchanged, and its capacity
reservation is retained. No provider or receiver was contacted; this is not
production optimization or Rust parity evidence.
These are local Python checks; no external provider was contacted and no
recipient playback or migration gate is inferred.

Protected attempt 8 was read-only: mode 0600, 299 observations through
`2026-12-17T07:50:46.943996Z`, latest sync complete at revision 103 with zero
fresh items; `passed=false`, no failure or finish, and full-scan watermark
`2026-12-16T14:10:57.734195Z`. This is sender continuity only, not recipient
playback evidence. The artifact owner checkout remains `6d2864636`; signoff is
unchecked A4.7 / ABI 1.4 and the manifest still requires
`org.ozma.controller.video-streams`. ABI 1.6 host interop, formal B1, K-media
sign-off, G-core, R-media implementation/parity, shadow-read, rollback and
cutover remain open.

**Current gate recheck (2026-12-17):** The worker branch is at
`9af2dfd962`, following the selectively committed I5 vector checkpoint; the
inherited baseline remains `0bd28a6d4` with 126 modified and 234 untracked paths.
Current status was 64 modified and 115 untracked paths at the last checkpoint
reconciliation; no inherited files were staged. The protected attempt-8 report
is mode 0600 with 336 observations through `2026-12-17T08:27:55.218578Z`; latest
recorded full-sync watermark is still `2026-12-16T14:10:57.734195Z`, which
predates scheduled target `2026-12-17T14:10:57.734195Z`. `passed=false`, with no
failure or finish and no evidence of an achieved scheduled full scan or 24-hour
minimum observation endpoint (`2026-12-18T02:50:39.233449Z`). This remains
sender continuity only. No attempt-7/8 observer was started, stopped, or
perturbed by this continuation; attempt 8 has not completed its gate. The current
worker M0 replay was attempted read-only and exits before fixture comparison
because `docs/controller-migration/ownership-map.json` is absent from this
inherited checkout. Thus there is no current worker-tree M0 replay result; the
isolated candidate's previous M0 success cannot be reproduced without the pinned
ownership map. The readable artifact checkout is `6d2864636`; its signoff remains
unchecked at A4.7 / ABI 1.4 and its generated manifest still requires
video-streams. ABI 1.6 host interop, formal B1, K-media sign-off, I5 Rust
native/WASM parity and live owner trace,
G-core, and R-media implementation/parity, shadow-read, rollback and cutover
remain open. No attempt-7/8 observer was started, stopped, or perturbed.

**K-media generator failure current reproduction (2026-12-17):** Read-only run
of `manifest_gen.py --report --cap media` in the artifact-owner checkout fails
with `libraries['ozma-media-probe']: routing.probe.probe_av1_rfc6381_codec is
not a top-level definition`. Reapplied the existing `input-fix.patch` in a
throwaway artifact copy under `/applications/data`, then supplied the current
worker `gpu_order.py`, `media_owner_trace.py` and `routing/probe.py`. The stale
AV1 definition error disappeared, confirming the artifact source snapshot as the
cause. The resulting report still has 143 other contract/inventory findings,
including route-to-handler mismatches against the copied controller tree; this
is not a clean K-media regeneration. Candidate note `kmedia-candidate-out`
recorded an earlier synchronized candidate report with 12 open issues, so those
counts are not interchangeable. No artifact-owner files were modified. The
patch is still candidate-only; A4.9 / ABI 1.6, A3/M0 provenance synchronization,
remaining issue disposition and signed review are still required.
After synchronizing the disposable artifact copy with the full current worker
`controller/` tree (not only the minimal patch paths), a second
`manifest_gen.py --report --cap media` run was stable at 12 issues, zero reviewed,
and `route_set_equal=True`; it no longer reports the stale AV1 definition and no
longer reports the absent `gpu_order` module. The initial 143-issue report came
from a deliberately partial source copy and must not be used as the candidate's
synchronized issue count. The 12 remaining findings include unsigned signoff,
media bytes/cookie data-plane design, compatibility credentials, voice principal
and settings ownership, storage leases and timeout decisions.
The initial isolated --check did expose a stale A3 fingerprint. Following the
user-directed worktree inventory, the authoritative controller checkout is
`/applications/data/projects/ozma` on `media/ozma-media-probe`, HEAD
`02e8135755ff66f97aecc90386f5f21215011282`. That checkout contains inherited
uncommitted work (72 changed paths under controller); it was read-only. The
isolated snapshot at `/applications/data/projects/ozma/kmedia-a3-refresh-20261217`
contains only readable Python controller sources plus pinned OpenAPI, A3
sources and generators, all copied without edits. Source and snapshot each
contain 370 inventoried controller Python files and have identical controller
inventory SHA-256
`31f7d07bf34ddb9a3720a7c033ac68f97c0e05b7ef365b7820ebd58c6b01e2b3`; A3 records
that digest and the authoritative HEAD. The isolated A3 generators were run in
dependency order: `openapi_working_tree.py`, `callback_graph.py`,
`ownership_map.py`, `capability_map.py`; all four subsequent `--check` commands
reported up to date. A3 gates reported 963 paths, 369 modules, zero cycles,
zero core-RPC gaps and `gate=pass`. Their output hashes are recorded in the
artifact under `/applications/data/projects/ozma/kmedia-a3-refresh-20261217`.

K-media was then copied into a separate disposable tree
`/applications/data/projects/ozma/kmedia-a3-refresh-20261217-kmedia`, using that
same controller snapshot, A3 outputs and the existing candidate `overrides.json`
and `manifest_gen.py`. Two consecutive `manifest_gen.py --cap media --out`
runs were byte-identical across `contract.md`, `contract.schema.json`,
`inventory.json`, `manifest.json`, and `index.json`; exact hashes are recorded
in `kmedia-a3-refresh-20261217-hashes1.txt` and `hashes2.txt`. Both report
128 routes, 130 operations, 12 issues, zero reviewed, and `route_set_equal=True`.
On that exact input snapshot, `manifest_gen.py --check --cap media --out`
returned `up to date: media (A3 inventory 31f7d07bf34d)` (exit 0). This proves
repeatable generation and freshness against the refreshed A3; it does not
resolve the 12 open findings. The report still awaits K-media owner signoff;
the generated manifest remains ABI 1.2 and does not require library-only
`ozma-media-probe`. ABI 1.6, A4.9 verification, current Rust host interoperability,
formal B1 handoff and signed review remain independent gates. No artifact-owner
or authoritative controller files were modified, and attempt 8 was not read or
perturbed during this requested check.

**K-media finding triage and ABI 1.6 candidate (2026-12-18):** Used the current
project-plan checkout `/applications/data/projects/ozma` at `7589647ddaa9`; its
controller inventory still matches the isolated A3 fingerprint `31f7d07bf34d`
(370 files; full digest and A3 provenance remain above). The twelve generated
findings are inventoried in the disposable report and classified here; no issue
was removed or marked reviewed:

| Finding | Owner / evidence | Required disposition |
|---|---|---|
| `MEDIA-SIGNOFF` | Media contract owner; `SIGNOFF.md` remains unchecked and generated report has 12 findings, zero reviewed | Media Codex must review route/provider/method/event/resource/library inventory and each issue, then sign; not self-signable |
| `MEDIA-BYTES` | Controller transport + media owner; data-plane byte routes conflict with core IPC streaming prohibition | Approve transport decision (leased media listener and short-lived ticket/redirect, or another permitted design); implement and fixture its behavior |
| `MEDIA-CONTENT-COOKIE` | Core/SDK edge + media; scoped cookie is stripped by edge and uses core JWT key | Resolve together with byte-plane design: media-held signing key and data-plane validation, then credential/readback M0 coverage |
| `MEDIA-JF-STREAM-CRED` | SDK A4.9 + Rust host + media; M0 canonical and `/emby` vectors require invalid ticket then valid header success | ABI 1.6 ordered credential vector exists in SDK candidate; consume it in ABI-aware worker/host and retain both route vectors in parity |
| `MEDIA-JF-OZMA-FALLBACK` | Media compatibility auth owner; `catalog.json` contains fallback cases but broader route parity is unsigned | Review concrete legacy JWT/WireGuard cases route-by-route; affirm or amend the stricter auth-none behavior and fixture expected outcomes |
| `MEDIA-HLS-PACKAGING` | Media runtime + Jellyfin client compatibility owner; `package_hls_vod` may run up to 1800s vs 300s route ceiling | Decide/implement durable asynchronous preparation and polling or demonstrate bounded route timing under contract; add recovery fixtures |
| `MEDIA-VOICE-PRINCIPAL` | B1 host authorization + voice/media owners; polling has no live `on_behalf_of` context | Specify authenticated voice-only worker identity and media-owned principal setting; test no payload-supplied scope escalation |
| `MEDIA-RADARR-METHOD` | Media Codex + voice owner; `download_status` is in A2 import but absent from media method table | Confirm method ownership or remove media operation and keep Radarr credential/call in voice; owner decision required |
| `MEDIA-SHARE-TOKEN` | Jellyfin-share + network-services owners; dormant filter expects injectable Jellyfin token | Decide delegated media authorization versus explicit secret-handle release; coordinate with proxy hook before activating plugin |
| `MEDIA-STORAGE-LEASES` | B1 host + media; SQLite state requires fenced exclusive ownership and HLS restart policy is undefined | Formalize epoch lease handoff/reopen semantics; add compatibility-store and HLS recovery M0 fixtures |
| `MEDIA-SEERR-CONFIG` | Voice + media settings owners; A3 cycle risk if media reads voice-owned config | Move Seerr origin/user/request target into media settings with secret lease; preserve voice's schedule only and prove no dependency cycle |
| `MEDIA-TIMEOUTS` | Media + receiver/provider owners; Kodi/provider waits currently lack measured ABI deadlines | Measure representative calls or convert long-running calls to jobs; set explicit timeout per route and test deadline behavior |

The only correction unblocked within this isolated worker was generator support
for A4.9 / ABI 1.6: the shared `manifest_gen.py` candidate identified itself as
A4.8 / ABI 1.5, had no ordered-credential feature detector and capped generated
contract minor at 5. The isolated copy now labels A4.9 / SDK `1a6d8b1` revision 9,
sets served ABI to 1.6, and assigns ABI minor 6 when a route declares multiple
credential sources. The direct-stream route rationale now describes ordered
fallback on ABI 1.6 and explicitly preserves the 1.2–1.5 limitation. The
artifact-owner checkout and inherited controller checkout were not changed.

Candidate outputs report media contract ABI 1.6, 128 routes, 130 operations,
12 findings, zero reviewed, and `route_set_equal=True`, against A3
`31f7d07bf34d`. The A4.9 SDK credential conformance selection passed (**3 passed,
126 deselected, 11 subtests passed**). Generator `--verify --cap media` using the
A4.9 SDK candidate passed schema validation, signed-set admission, tampered and
unsigned rejection, and set admission with load order `['media']`. These are
candidate-only checks; they do not prove a current Rust host implements ABI 1.6.
Media signoff, B1 host interop, remaining eleven design/owner decisions, and
G-core/R-media cutover gates remain open. A fourth A4.9 generator invocation
(`--verify --cap media`) against the isolated core+media output also passed; the
SDK credential-focused test command passed 3 tests with 126 deselected and 11
subtests. ABI feature selection is structural: it assigns minor 6 to all 72
routes declaring multiple sources, not only the direct stream pair. This is
conservative (all are declared as multi-source credentials) but each route's
semantic dependence and the SDK's emitted list still require Rust host parity.
No end-to-end host was available here, so signing in a temporary verification
copy does not establish ABI 1.6 runtime interoperability. No K-media source,
A3 snapshot, SDK or artifact-owner file was committed or published. Attempt 8
was not read or perturbed.
**Artifact-owner and checkpoint refresh (2026-12-18):** The readable
`ozma-artifacts` worktree is now at `6d2864636`, with only its migration plan
modified; its media manifest still requires `org.ozma.controller.video-streams`
and its K-media signoff is unchecked at A4.7 / ABI 1.4. The isolated candidate
at `/applications/data/projects/ozma/kmedia-candidate-out/README.md` records
repeatable generation and M0 checks with 12 open issues, but no A4.9 / ABI 1.6
or signoff. The previously cited B1.2 host path is absent; the clean A4.9 SDK
candidate `1a6d8b1` and media-probe crate `2be96c6ee` remain readable, but no
Rust controller host or R-media worker worktree was found in the available
survey. The inherited checkout baseline was recorded as 126 modified and 234 untracked
paths at base `0bd28a6d4`; the current worker branch is at
`9af2dfd962`. The viewer-check change is not committed: its source hunk depends
on the inherited uncommitted Jellyfin sync refactor, and the focused regression
functions share an ambiguous inherited test hunk. Selective checkpoint review
therefore leaves both out rather than risking a partial or mixed commit.
**Final scoped media verification (2026-12-18):** After adding the incremental
wrong-viewer refusal case, ran the I5 owner-trace, Jellyfin catalog and local
HLS package test modules together: **75 passed in 5.31 seconds**. This includes
all 13 machine-executed I5 vectors and local Jellyfin/HLS behavior. No live
provider or receiver was contacted. ABI 1.6 Rust host interop, formal B1,
K-media signoff, G-core, Rust native/WASM parity, live owner evidence, attempt-8
completion, R-media implementation/parity, shadow-read, rollback and cutover
remain independently open.
**Ambiguous external-ID namespace refusal (2026-12-17):** Canonical media
identity projection now refuses to resolve a work when provider metadata contains
case-fold-equivalent namespace keys with conflicting IDs (for example, `Tmdb`
and `tmdb` carrying different values). Identical duplicate values still resolve
normally. This avoids silently selecting one contradictory provider identity
based on map iteration order. The focused identity, media-index, catalog-runtime,
and Jellyfin catalog suites pass together: 126 passed in 16.81 seconds. No
provider was contacted. This is Python metadata/reference behavior only and does
not satisfy K-media review, Rust parity, or the remaining migration gates.
**Media grant validity-window boundary (2026-12-18):** `OfferGrant` now rejects
empty or reversed `[valid_from, valid_until)` windows during construction. The
exclusive end boundary allows playback immediately before `valid_until`, then
refuses at the exact expiry instant. The new regression is isolated in
`tests/unit/controller/test_offer_grant_window.py`. On the earlier version of
the change, `test_delivery_offers.py` and `test_media_index.py` passed 63 tests,
and the authenticated media offer API suite passed 13 tests. A grouped
catalog/placement run had 133 passed and one unrelated inherited fixture failure:
`test_shared_library_fixture_drives_verified_cache_capacity_grant_and_eviction`
requires absent `sdk/conformance/golden/shared-media-library.json`. Re-run the
focused tests after the current test extraction before relying on those results.
No provider was contacted; this local Python validation does not close Rust
parity, K-media review or any cutover gate. The new production guard in
`controller/delivery_offers.py` belongs to an inherited-untracked file; its
selectively attributable code is kept with a new owned test file, avoiding a
partial commit with the inherited `test_media_index.py` hunk. No inherited source
files were staged.

**Current I5 and entitlement focused rerun (2026-12-17):** After isolating the
expiry regression into its own module, the changed offer grant and caller suites
(`test_offer_grant_window.py`, `test_delivery_offers.py`, `test_media_index.py`,
`test_media_catalog_runtime.py`, and `test_media_router_api.py`) pass **101 tests**
in 26.89 seconds. The I5 owner-trace and invalidation pair passes **21 tests**
in 0.15 seconds in the final rerun. No API source changed in
the expiry slice after that verification. The plan's I5 vector change is
committed at `9af2dfd962`; the entitlement implementation and isolated test
remain uncommitted because the production module is inherited-untracked and
cannot be staged independently as a valid new file (selecting its owned lines
alone would commit only a five-line fragment).
