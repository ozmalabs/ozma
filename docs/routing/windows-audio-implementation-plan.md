# Windows Audio Implementation Plan

**Status:** In Progress
**Parent specification:** [Audio Routing](audio.md)

## Goal

Deliver a native Windows audio graph that provides configurable app-to-app and
app-to-device routing, mixing, endpoint management, and media controls through
Ozma's UI. PipeWire is the feature reference; Windows APIs and drivers are the
implementation. Users should not need VoiceMeeter.

This plan builds on the current Ozma audio graph and preserves existing Linux
PipeWire behavior. It does not assume the Windows backend can control every
application: streams that select an exclusive or private audio path must be
identified as limitations in the UI.

## Current starting point

- `agent/multiseat/audio_windows.py` enumerates endpoints through PowerShell or
  pycaw, defers sink creation, and records seat assignments. Its current
  `assign_output` may call `Set-AudioDevice`, which changes the Windows default
  rather than implementing independent per-app routing.
- At plan start, `ozma-audio` had no backend-neutral graph contract or native
  Windows graph inventory. Progress against that starting point is recorded
  below.
- `docs/routing/audio.md` already defines persistent Plumbs, routes, channel
  mapping, mixing, and the Windows backend requirements. This plan turns those
  requirements into an implementation sequence.

## Progress — 2026-12-03

Milestone 1 has a first implementation slice, and parts of Milestones 0, 4, and
5 have discovery/control spikes. These are implementation milestones only;
Windows runtime behavior has not yet been qualified.

- `MultiSourcePcmSynchronizer::push_with_drift_ppm` now provides an opt-in,
  bounded linear resampling path for a caller-measured source clock error up to
  ±2,000 ppm. It carries fractional phase and the boundary sample across
  packets, uses preallocated storage, and keeps packet placement tied to QPC.
  `QpcDriftEstimator` now estimates source frames-per-QPC error over a caller-
  selected window and smooths successive in-range measurements with a 1/4 EWMA
  update. It resets after timestamp discontinuity, a gap longer than four
  windows, or an out-of-range measurement. The experimental Windows
  multi-source mix-bus relay now estimates each capture source over a one-second
  QPC window and feeds the estimate to the bounded linear resampler. Until an
  estimate is available, and after a reset/error, the relay uses zero ppm;
  per-source status reports the current estimate and reset count. Callers must
  supply packet-start timestamps and frame counts from the same source;
  scheduling jitter can bias short windows. Linear interpolation is not a
  high-quality audio resampler, and software checks do not qualify live drift
  behavior. Windows hardware validation remains required before treating drift
  correction as production-qualified. Source packets at different
  nominal rates now convert onto the target bus clock when their ratio is
  between 1:2 and 2:1. Output sample positions use the fractional QPC start
  against the bus frame grid, including retained prior source frames at packet
  boundaries. Conversion output capacity is preallocated per source, capped at
  16,448 frames per input packet, and included in the existing 8 MiB
  synchronizer budget. The relay still requires matching channel count and
  speaker mask; portable tests cover irregular packet boundaries and a ramp
  across three packets. This multi-rate path has no Windows device
  qualification.

- Windows CI run [46997632197](https://github.com/ozmalabs/ozma/actions/runs/46997632197)
  for `d1ed29e` completed successfully. The Windows job passed the agent and
  node checks, Windows test-target compilation, the saved-route resolver,
  process-mute notification and endpoint-loopback format/bounds tests,
  `ozma-audio` and `ozma-agent` tests, and the Windows release ZIP build. The
  collector smoke job also passed on headless Windows Server 2022. This run
  validates the estimator API and hosted software build/test path; it predates
  the `fcc27b1` relay wiring and does not validate live drift correction,
  physical endpoint behavior, or end-to-end routing.

- Commit `977ee05` adds the endpoint's current shared-mode mix format to the
  Windows endpoint graph and Audio panel: channel count, sample rate, bit depth,
  WAVE format tag, and the extensible channel mask/subformat when present. This
  reports the format currently selected for shared-mode mixing; it is not a
  full inventory of formats the endpoint supports. Live hardware and format
  qualification remain open, along with the other Windows host gates below.
- Full Windows run [46993910683](https://github.com/ozmalabs/ozma/actions/runs/46993910683)
  at `f162b42` passed the collector smoke job and the separate Rust Windows job,
  including Windows checks/tests and the Windows release ZIP artifact. The
  collector artifact records successful endpoint enumeration with no endpoints
  on headless Windows Server 2022; default roles were unavailable and
  `core_audio` was partial. This is a successful empty-enumeration smoke result,
  not evidence of endpoint behavior on an audio-equipped machine. The run
  predates `977ee05`, so it does not validate the shared-mode mix-format code.
  Its Windows CI run [46995507044](https://github.com/ozmalabs/ozma/actions/runs/46995507044)
  at `977ee05` completed successfully. The Windows job passed the agent and
  node checks, Windows test-target compilation, saved-route resolver,
  process-mute notification, and endpoint-loopback format/bounds checks; it
  also passed `ozma-audio` and `ozma-agent` tests and built/uploaded the Windows
  release ZIP. Its collector smoke job also passed with successful empty
  endpoint enumeration on a headless Windows Server 2022 runner. This is
  hosted software build/test and collector-execution evidence; it does not
  qualify physical endpoint behavior, media-player behavior, driver install,
  hot-plug recovery, or end-to-end routing. Physical hardware, driver, and
  end-to-end routing exit gates remain open. The endpoint sample-rate conversion
  validation was also successful in Windows CI runs
  [47002340175](https://github.com/ozmalabs/ozma/actions/runs/47002340175)
  and [47002502806](https://github.com/ozmalabs/ozma/actions/runs/47002502806)
  (`6b93242` and `cb73965`). Those runs validate the existing endpoint
  conversion build/test path; they predate this nominal multi-source sync
  change and provide no evidence for its Windows runtime behavior.
- Hosted Windows MSVC CI run `46929470372` passed the Windows agent/node
  checks, node test-target compilation, the focused session-notification and
  endpoint-loopback helper tests, `ozma-audio` and `ozma-agent` tests, and the
  Windows release artifact build. This is hosted software build/test evidence;
  it does not qualify Core Audio behavior on representative physical devices,
  driver signing/installation, or endpoint hot-plug and sleep/resume behavior.
  The hardware and driver release gates below remain open.
- The hosted Windows SDK SignTool audit for pinned VAD-only release 25.7.23
  (`46933265018`) verified the archive SHA-256, then failed `/kp` at the
  catalog signature because its signing certificate did not chain to a
  Microsoft Root Cert. Its JSON report is available in the
  `windows-audio-driver-package-audit` workflow artifact. Reject this exact
  package for Ozma's normal-security retail release path and keep it out of
  integration/packaging. The audit covers the archive hash and signature,
  policy-chain, and catalog checks only; it did not test installation,
  redistribution, WHQL, or OS compatibility. Evaluation of Thesycon and other
  candidates continues, and the Sysvad decision gate remains open.
- Hosted Windows SDK SignTool audit run `46933498200` verified the archive
  SHA-256 for Virtual Audio Driver release 25.7.14, then rejected its catalog
  under `/kp`: the SignPath Foundation / GlobalSign signing chain does not
  reach a Microsoft Root Cert. SignTool verified the timestamp and zero files;
  INF/SYS catalog-membership checks were not reached. The JSON report is
  retained in the `windows-audio-driver-package-audit-25714` artifact. Reject
  this exact package for normal-security retail release and integration/
  packaging. This does not test installation, redistribution, WHQL, revocation,
  or OS compatibility. The Thesycon and other candidate reviews and the Sysvad
  decision gate remain open.
- A public Virtual Audio Streaming standalone installer is now audited without
  executing setup. Its pinned SHA-256 is
  `bff4a6b99ac3dd60a2d0ed345c022726b17ec5f007f4d843a577fd216466daa3`; in
  Windows SDK SignTool 10.0.26100 on Windows Server 2022, the x64 catalog and
  INF/SYS membership passed `/kp` in [run 46976494602](https://github.com/ozmalabs/ozma/actions/runs/46976494602).
  The bundled INF is dated 2011 and the vendor's SDK redistribution terms
  remain unreviewed; this is the standalone package, not the SDK deliverable.
  The corrected x64-only job succeeded in
  [run 46977033716](https://github.com/ozmalabs/ozma/actions/runs/46977033716/job/143807315837).
  The overall workflow is marked failed because its two separate VAD candidate
  audit jobs failed their kernel-policy checks, as expected and recorded above.
  This positive static check does not qualify current retail Code Integrity,
  installation/update/removal, licensing, or routing, and does not change the
  driver release gates.
- Hosted Windows Rust CI passed sample-format conversion in run
  `46935325492`, the encoded mix graph in `46935533307`, and route/mix-bus widget
  controls plus node APIs in `46938155301`, including Windows node checks,
  `ozma-audio` tests, and the release ZIP build. These runs validate hosted
  software compilation, tests, and packaging only; they do not qualify physical
  device behavior, driver trust/install, or end-to-end routing.
- Commit `592b5d3` adds an explicitly started experimental Windows relay for
  saved multi-source buses. It connects concurrent process-loopback captures
  to the saved bus graph and renders the mixed output to the selected endpoint.
  Hosted Windows CI run
  [`46960601940`](https://github.com/ozmalabs/ozma/actions/runs/46960601940)
  passed. This is software CI evidence, not live hardware qualification; the
  relay remains experimental, and `applies_routes` and
  `duplicate_prevention_guaranteed` remain false. Do not infer automatic route
  realization or a no-duplicate guarantee from the relay being available.
  The Windows MSVC workflow also runs the pure resolver test for saved input
  ordering and unique active process IDs, in addition to compiling Windows
  test targets. This validates route selection logic on Windows, not live
  capture, rendering, or device behavior.
- `ozma-audio` now has a preallocated multi-source PCM synchronizer. It maps
  capture QPC positions to a shared sample-frame clock, bounds per-source
  packet and sample queues, zero-fills and counts underruns, drops/counts late
  frames, and feeds aligned inputs into the saved graph workspace. The
  `MultiSourceMixBusPcmBlockProcessor` queues timestamped encoded packets by
  stable Plumb ID, supports per-source PCM encoding and the bus's declared
  output encoding, and reuses decode, render, and output buffers. The
  multi-source processor is now used by the experimental Windows relay. Each
  capture source may use a nominal sample rate from one-half to twice the bus
  rate; bounded linear interpolation maps packets to the bus clock using their
  QPC start, including fractional packet phase and retained samples across
  packet boundaries. The connected QPC drift estimator supplies a bounded
  per-source correction when available; before a measurement or after reset,
  the relay uses zero ppm. This is not a high-quality resampler, and neither
  source synchronization nor drift behavior has been qualified on Windows
  hardware.
- The explicitly opted-in Windows experimental relay now handles saved
  multi-source mix-bus-to-output paths. It resolves source processes and the
  endpoint from a fresh complete graph and exposes start/stop controls. The
  read-only preview reports eligibility and planned actions with capacity and
  process-conflict checks. Both paths keep `applies_routes: false` and
  `duplicate_prevention_guaranteed: false`; hardware behavior is unqualified.
- A saved multi-source MixBus can feed up to four enabled sibling output routes
  through one verified process-capture/mute group. Each endpoint has a bounded
  queue and reusable buffers, an independent renderer, gain/mute/channel-map
  controls, and a route-scoped status record. Sibling routes must resolve from
  one fresh complete graph to unique active WASAPI endpoints. Capture sources
  may use different nominal sample rates when each source-to-bus ratio is
  between 1:2 and 2:1; the multi-source synchronizer converts them onto the bus
  clock. Sources still require a shared channel count and speaker layout, and
  the bus encoding must match the PCM used by its renderer. At the
  final render boundary, shared-mode `AUTOCONVERTPCM` and
  `SRC_DEFAULT_QUALITY` allow endpoint sample-rate and known PCM-encoding
  differences. Ozma accepts this only when the endpoint and bus have matching
  channel counts and known matching speaker layouts (mono/stereo defaults may
  be inferred); it leaves channel conversion to the saved bus/channel-map
  controls. If Core Audio rejects the shared-mode format, relay startup fails.
  Starting a second relay for an already-active saved bus fails before capture
  or mute acquisition. Stopping one output detaches only its renderer; the
  shared coordinator, captures, and mute leases remain until the last output
  stops. Coordinator or renderer failures stop the remaining outputs and
  trigger reverse-order lease restoration. This is software negotiation
  evidence only; endpoint conversion quality and speaker output require
  Windows hardware qualification. These remain explicit experimental relays:
  they do not automatically apply routes, and duplicate prevention is not
  guaranteed.
- The custom Sysvad-derived driver gate now has a planning-only cost envelope
  in the [driver evaluation](windows-audio-driver-evaluation.md): engineering
  ranges are labeled as estimates, EV certificate pricing is a dated public
  reference, and unspecified Microsoft/lab charges remain open items. No
  vendor was contacted and no driver purchase or implementation decision was
  made.
- The Windows Audio page now links directly to `ms-settings:apps-volume` and
  explains that Windows Volume Mixer can assign output devices per app. This
  gives users a built-in, user-mediated recovery path after default or device
  changes; Ozma does not read or write that per-app preference. Microsoft
  documents the [Volume Mixer Settings URI](https://learn.microsoft.com/windows/apps/develop/launch/launch-settings-app)
  and [per-app output selection](https://support.microsoft.com/en-au/windows/hardware/audio/fix-app-audio-not-working-while-system-sounds-work-in-windows).
- The Windows Audio page now states explicitly that Ozma's virtual endpoint
  provider is unavailable because the Ozma-managed driver is not integrated.
  This is a build capability statement only: the page does not claim to inspect
  third-party driver installation, Code Integrity blocking, or package
  compatibility. Windows endpoint discovery currently cannot reliably
  distinguish arbitrary virtual endpoints from physical ones, so those states
  remain unknown until a driver package and its device identity are selected.
- Intent-store schema v6 adds a bounded durable mix-bus contract. Each bus ID
  must resolve to one `MixBus` Plumb with bidirectional direction; bus configs
  carry output PCM format, master gain/mute, and bounded input refs with gain,
  pan, mute, solo, phase inversion, and optional source-channel selection.
  Input references must resolve to source or mix-bus Plumbs, duplicate/cyclic
  bus graphs are rejected, and route endpoints are direction-checked. Schema
  v5 documents migrate with an empty bus list and existing routes unchanged.
  `controller/ui/src/pages/Audio.tsx` now provides a saved-intent editor for
  bus format, master gain/mute, input source/gain/pan/mute/solo/phase and
  channel routing, plus saved bus-to-endpoint routes. The editor enforces the
  schema's size limits and rejects duplicate or cyclic bus graphs. Controls and
  route rows label changes as saved/not applied. This remains a saved-intent
  editor rather than a realized mixer UI. Windows has an explicitly started
  experimental relay for eligible bus-to-output routes; automatic realization
  and an active applied-route status are not claimed.
- `ozma-audio` now provides a bounded block-level float PCM mix primitive for
  saved bus inputs. It validates bus/sample-rate/channel/frame bounds, honors
  gain, pan, mute, solo, phase inversion, and explicit channel routing, and
  leaves float headroom unclipped and rejects non-finite mixed results. This
  primitive computes Float32 blocks. A separate bounded conversion layer now
  decodes and encodes little-endian Float32, signed PCM16, PCM24, and PCM32.
  Integer output saturates, rounds to nearest with halfway cases away from
  zero, and maps negative full scale to the signed minimum. This converts sample
  format only; it does not resample, open devices, run a real-time callback, or
  connect saved buses to Windows/PipeWire capture and render. Route realization
  remains unimplemented.
- `ozma-audio` now also has a bounded graph block renderer over the PCM
  primitive. It resolves bus-to-bus dependencies in topological order,
  validates missing/duplicate IDs and cycles, and caps retained bus output at
  8 MiB. It can render provided Float32 source blocks into saved bus blocks;
  the encoded adapter also accepts bounded little-endian Float32/PCM16/PCM24/
  PCM32 source blocks and encodes returned bus blocks to each configured bus
  format after the Float32 graph pass, avoiding intermediate bus quantization.
  Source and output byte storage are each capped at 8 MiB. It still does not
  capture app streams, resample, schedule real-time work, or apply routes to
  Windows or PipeWire devices.
- `ozma-audio` now exposes an immutable `MixGraphWorkspace` for repeated
  Float32 block rendering. It validates and orders the saved graph once,
  preallocates output buffers under the 8 MiB cap, and reuses those buffers for
  subsequent blocks. Sources are supplied in the workspace's stable declared
  order; graph edits require constructing a new workspace. It does not own a
  callback, capture/render device I/O, or apply routes, and is not evidence of
  real-time performance.
- Hosted Windows Rust CI passed audio format conversion in run
  `46935325492`, the encoded graph in `46935533307`, and route/mix-bus widget
  controls plus node APIs in `46938155301`, including the Windows agent/node
  checks, `ozma-audio` tests, and release ZIP build. These runs validate hosted
  software compilation/tests and packaging only; they do not qualify audio
  behavior on physical devices, a driver, or the end-to-end routing gates.
- Hosted Windows Rust CI run `46941834888` for the reusable `MixGraphWorkspace`
  passed the Windows agent/node compile checks, focused mute-notification and
  endpoint-loopback tests, Windows `ozma-audio` and `ozma-agent` tests, and the
  release ZIP build. It does not establish real-time performance or Windows
  device behavior. In the same commit, the broader Linux workspace test job
  failed three unrelated `ozma-node` device-IR tests and three registration
  parity tests; advisory workspace Clippy/format jobs also failed outside the
  changed audio files. The dedicated Windows audio workflow is green, but the
  broader repository CI is not fully green.
- `ozma-audio` now has backend-neutral graph DTOs, route/default intent types,
  and a durable intent store. Store schema v4 persists a default-off
  `experimental_auto_reconcile` flag per route. The Windows node now starts a
  sequential reconciler, but it acts only on enabled routes with this explicit
  opt-in; it does not make normal saved routes applied or change Windows defaults.
  Existing v1 and v2 documents load through validation and migrate in memory
  with this flag false; v3's explicit opt-in is preserved. V1 still cannot
  carry `selected_output_id`, while v2+'s selected output is preserved;
  migrated documents persist as v4 on the next write. Explicit
  `experimental_auto_reconcile: true` under v1/v2 is rejected.
  The Windows graph reports whether that target is present and active, or unknown
  when the bounded endpoint inventory cannot establish absence. The ID is
  retained while the endpoint is unplugged or policy changes. Windows
  `GET /audio/graph` combines endpoint,
  app-stream, and media-session inventory with backend capabilities, default
  roles, route intent/status, and bounded/truncated signaling. It reports
  `applies_routes: false`; persisted `KeepSelectedRoutes` policy and routes are
  not represented as enforced.
- The Windows inventory/API exposes Core Audio render/capture endpoints,
  default roles, and optional native channel-layout reads; GSMTC media-session
  metadata and advertised transport actions; and app-session discovery with
  per-session volume/mute. Endpoint-level volume/mute is exposed separately.
  These volume and media operations are controls, not app-to-app routing.
- Windows endpoint graph DTOs now include an optional per-snapshot Core Audio
  peak-meter result: normalized overall and up to eight per-channel values,
  hardware-meter support when queryable, and explicit unsupported/unavailable
  states without synthesizing zero readings. Ozma's Windows Audio endpoint
  cards show the values and their previous-period scope. Render peaks are before
  endpoint volume attenuation and are not electrical/acoustic output; as
  Microsoft's documentation notes, a software meter may report zero in
  exclusive mode. This is endpoint meter evidence, not route realization.
- GSMTC session DTOs now include timeline position/ranges in milliseconds when
  Windows supplies a coherent timeline. Seek is advertised only when the
  session reports playback-position support and valid seek bounds. The
  authenticated node/controller seek API refreshes and resolves the live
  session, clamps the requested time to its current range, calls the Windows
  seek operation, and reports the requested target plus OS acceptance. The UI
  shows elapsed time relative to the session start and offers a slider only
  for seek-capable sessions. Acceptance does not confirm that playback moved;
  the UI refreshes metadata but does not claim a readback. ControlManager
  supports `media.seek` with a separate optional `session` selector and a
  normalized incoming value in `0..1`. It resolves app selectors against fresh
  inventory, requires advertised seek capability and valid timeline bounds,
  maps the normalized value to that range, and reports accepted, unsupported,
  or rejected outcomes without logging session IDs. Bindings must not set fixed
  `value` for this action. Acceptance still does not confirm playback moved;
  remote Ozma App widgets can opt in through a node-level `control_action`
  descriptor. Only the declared `media.*` action and target are dispatched
  through `ControlManager`; seek widgets send normalized slider value and
  session selector as separate invocation fields. Widget actions report
  accepted, unsupported, rejected, or lookup-failure outcomes to the app API
  and remote widget window. Acceptance is explicitly not confirmation that
  playback changed. Controller integration tests cover remote transport and
  seek dispatch, required session selection, and invalid seek rejection.
  Legacy widget action IDs retain their existing behavior.
- GSMTC media-session inventory now reports whether a session exposes artwork.
  The Audio page fetches supported JPEG, PNG, or WebP thumbnails separately via
  an authenticated read-scope controller/node API, so image bytes do not grow
  graph snapshots. Each fetch re-resolves the transient session ID against the
  live Windows inventory, caps data at 256 KiB, times out after three seconds,
  and limits concurrent workers. The UI aborts stale requests and revokes object
  URLs when a session or track changes. Sessions without supported artwork
  continue to show metadata and controls without an image. Compilation and
  bounded-response checks do not qualify GSMTC thumbnail behavior on a live
  Windows host; that runtime gate remains open.
- Windows audio-stream inventory now includes the exact AUMID returned by
  Microsoft's [`GetApplicationUserModelId`](https://learn.microsoft.com/windows/win32/api/appmodel/nf-appmodel-getapplicationusermodelid)
  for a queryable packaged process. The Windows graph compares it with GSMTC's
  [`SourceAppUserModelId`](https://learn.microsoft.com/en-us/uwp/api/windows.media.control.globalsystemmediatransportcontrolssession.sourceappusermodelid)
  and attaches exact current stream IDs to each media session. The Audio page
  uses those transient matches to correlate a packaged media session with its
  live audio stream. Saved application routes can use the exact AUMID selector
  when available; route creation chooses it for packaged apps and keeps the
  executable-path selector for other apps. Route preflight and both experimental
  relay resolvers match the selector exactly against stream application IDs or
  the optional AUMID. The relay verifies AUMID selectors against the opened
  process handle with `GetApplicationUserModelId` before capture or mute; it
  continues to verify executable selectors against the full image path.
  Inaccessible or unpackaged processes have no AUMID and do not match a package
  selector. No partial, case-folded, display-name, or PID match is used. This
  improves intent resolution only; it does not apply normal saved routes or
  establish live Windows behavior. Packaged-app and GSMTC host validation
  remains open.
- Full Windows CI run [47006071764](https://github.com/ozmalabs/ozma/actions/runs/47006071764)
  passed on `e1f6c0e` (multi-rate synchronization and QPC phase continuity).
  The collector smoke check and Windows agent job passed, including Windows
  agent/node checks, node test-target compilation, saved-route resolver,
  session-mute notification and endpoint-loopback tests, `ozma-audio` and
  `ozma-agent` tests, and Windows release ZIP build/upload. The collector
  returned no physical endpoints on the headless runner, so this is compile,
  test, packaging, and collector-smoke evidence only. The run predates the
  later truncated-inventory and media-association changes. Full Windows CI runs
  [47007094352](https://github.com/ozmalabs/ozma/actions/runs/47007094352) at
  `5f09b5e` and
  [47007958646](https://github.com/ozmalabs/ozma/actions/runs/47007958646) at
  `f394f73` also passed their collector smoke jobs, Windows agent/node checks,
  test-target compilation, focused route/mute/loopback tests, `ozma-audio` and
  `ozma-agent` tests, and Windows release ZIP build/upload. Both collector
  reports show zero render and capture endpoints, unavailable default roles,
  and `core_audio=partial` on the headless Windows runner. These are successful
  empty-inventory smoke results; they do not qualify physical endpoint behavior,
  hot-plug recovery, or GSMTC behavior. The runs predate the later mute-before-
  capture change. Windows run
  [47014372256](https://github.com/ozmalabs/ozma/actions/runs/47014372256)
  failed at the Windows node cross-platform check with `E0425`: the VM
  registry signature referenced Linux-only
  `ozma_capture::VirtualCaptureProvider` on Windows. Commit `83dc5c9` added a
  target-gated provider type and non-Linux registry path. Follow-up run
  [47016980151](https://github.com/ozmalabs/ozma/actions/runs/47016980151) at
  `83dc5c9` passed the collector smoke job and every Windows agent/node step:
  agent and node checks, Windows test-target compilation, saved-route resolver,
  process-mute notification and endpoint-loopback tests, `ozma-audio` and
  `ozma-agent` tests, and Windows release ZIP build/upload. This head includes
  the mute-before-capture change from `1a2a6e5`. Its collector found zero render
  and capture endpoints, no default roles, and `core_audio=partial` on the
  headless Windows Server 2022 runner. The run verifies hosted compilation,
  tests, and packaging; it does not prove acoustic output, that muting preserves
  process-loopback capture, duplicate-free playback, physical hot-plug behavior,
  or driver lifecycle. No run here qualifies physical audio or driver lifecycle.
- Windows run
  [47020512000](https://github.com/ozmalabs/ozma/actions/runs/47020512000)
  completed successfully at `abea85a` (`fix(audio): resolve Windows routes from
  executable identity`). The collector smoke job passed; the Windows agent job
  passed `Check ozma-agent`, the Windows `ozma-node` cross-platform check and
  test-target compilation, saved-route resolver, process-mute notification
  coalescing and endpoint-loopback format/bounds tests, `ozma-audio` and
  `ozma-agent` tests, and Windows release ZIP build and artifact upload. The
  report is a read-only inventory from Windows Server 2022: zero render and
  capture endpoints, no defaults (Core Audio reports partial), and zero audio
  drivers. It does not qualify physical routing, hot-plug recovery, or driver
  installation/lifecycle. At that point `main` had advanced to `186206b`, a
  UI/WASM asset-only change beyond the `47020512000` head.
- Windows run
  [47021786489](https://github.com/ozmalabs/ozma/actions/runs/47021786489)
  completed successfully at `186206b` (`perf(ui): ship wasm-only intent
  runtime`). The collector smoke job and Windows agent job both passed. The
  agent job passed `Check ozma-agent`, the Windows `ozma-node` cross-platform
  check and test-target compilation, saved-route resolver, process-mute
  notification coalescing and endpoint-loopback format/bounds tests,
  `ozma-audio` and `ozma-agent` tests, and Windows release ZIP build and
  artifact upload. The collector was a read-only Windows Server 2022 inventory:
  zero render/capture endpoints, no default roles (`core_audio=partial`), and
  zero audio drivers. It does not qualify physical routing, hot-plug recovery,
  or driver installation/lifecycle. This run covers the audio/UI tree at
  `186206b`; it predates later documentation-only commits and the unrelated
  device-IR commit now on `main`.
- `npm run typecheck` completed successfully in `controller/ui` at commit
  `186206b` (`perf(ui): ship wasm-only intent runtime`), using an isolated
  worktree with dependencies installed. This confirms the UI TypeScript compile
  and type validity for that revision; it does not exercise live Windows media
  controls, audio routing, endpoint changes, or driver behavior.
- Windows run
  [47024163697](https://github.com/ozmalabs/ozma/actions/runs/47024163697)
  completed successfully at `43a76ca` (`feat(audio): match packaged media
  sessions to streams`). The collector smoke job and Windows agent job passed:
  agent/node checks, Windows test-target compilation, saved-route resolver,
  process-mute notification coalescing, endpoint-loopback format/bounds tests,
  `ozma-audio` and `ozma-agent` tests, and Windows release ZIP build/upload.
  The read-only Windows Server 2022 collector found zero render/capture
  endpoints, no default roles (`core_audio=partial`), and zero audio drivers.
  This validates software compilation and tests for the AUMID matching change;
  it does not verify live GSMTC session discovery or association, physical
  routing, hot-plug behavior, or driver lifecycle. The run predates later
  documentation-only commits and the unrelated device-IR commit now on `main`.
- Current-main Windows run
  [47027765848](https://github.com/ozmalabs/ozma/actions/runs/47027765848)
  completed successfully at `ce09436` (`Fix packaged app resolver test
  fixture`). Both the collector smoke job and Windows agent job passed. The
  agent job passed agent/node checks, Windows test-target compilation, the
  multi-source resolver, packaged AUMID saved-route resolver, process identity
  selector, process-mute notification coalescing and endpoint-loopback
  format/bounds tests, `ozma-audio` and `ozma-agent` tests, and Windows release
  ZIP build/upload. Predecessor run
  [47026512982](https://github.com/ozmalabs/ozma/actions/runs/47026512982)
  failed in the packaged AUMID resolver test because its fixture supplied
  fewer than the required two direct application inputs; `ce09436` corrected
  the fixture. The read-only Windows Server 2022 collector found zero
  render/capture endpoints, no default roles (`core_audio=partial`), and zero
  audio drivers. This is hosted software/test/package evidence; it does not
  qualify physical routing, hot-plug recovery, or driver lifecycle.
- Windows run
  [47032387013](https://github.com/ozmalabs/ozma/actions/runs/47032387013)
  completed successfully at `acd8039` (`feat(audio): persist Windows endpoint
  layout profiles`). The collector smoke job passed, and the Windows agent job
  passed agent/node checks, Windows test-target compilation, the existing
  resolver, process identity, mute-notification and endpoint-loopback tests,
  `ozma-audio` and `ozma-agent` tests, and Windows release ZIP build/upload.
  This validates Windows compilation, tests, package construction, and
  collector execution for the saved-layout profile change. It does not qualify
  a physical endpoint, native layout persistence, channel order, acoustic
  output, routing, hot-plug behavior, or driver lifecycle.
- Windows app-stream DTOs now include an optional transient process ID for
  diagnostics and future process-loopback targeting. It is not stored as a
  durable identity; PIDs can be reused after exit. Stable application matching
  for Plumbs still requires the executable/package identity or another durable
  matcher. PipeWire streams omit this field where the backend does not provide
  it.
- Where an endpoint topology exposes `IAudioChannelConfig`, an authenticated
  endpoint API can set the native speaker mask with `SetChannelConfig` and
  returns the Windows readback. Endpoints without that interface remain
  read-only. The Audio page offers named Windows speaker-mask presets and a
  custom mask, previews the selected speaker positions, and displays the OS
  readback. Driver acceptance and actual speaker behavior still require Windows
  hardware qualification.
- Native channel masks can now be saved in the versioned Ozma audio intent
  document by durable Windows endpoint ID. Saving reads the current active
  endpoint configuration; it does not change the device. The Audio page
  displays the Ozma-owned profile separately from route software channel maps
  and provides an explicit reapply action through `IAudioChannelConfig`, with
  Windows readback. Older intent PUT clients that omit the additive profile
  field preserve existing profiles. A profile is durable desired state, not
  proof that the driver retains its setting across reconnect/update; native
  persistence, channel order, and acoustic output still require live Windows
  hardware qualification.
- The Audio page now offers an explicit, separately labeled experimental
  speaker channel test for one selected active render endpoint. A single
  cancellable worker re-resolves the endpoint and accepts only recognized
  WAVEFORMATEXTENSIBLE PCM16/float32 mix formats with an exact known channel
  mask/count match (up to eight channels, 8–192 kHz). It emits a fixed −36 dBFS
  tone for 200 ms per channel with 400 ms gaps and 500 ms leading/trailing
  silence (at most 5.8 seconds), then joins on stop. Guarded node
  `POST`/`GET`/`DELETE /audio/endpoints/channel-test` starts, observes, and
  cancels the single node-wide worker; controller proxies use write scope for
  start/cancel and read scope for status. It does not change endpoint volume,
  default, or native layout. Channel-mask order and actual acoustic output
  remain experimental and require Windows host qualification; unsupported or
  ambiguous formats return 501.
- The Audio page has a Windows Core Audio panel backed by the common graph
  snapshot. It shows endpoints, sessions, media controls, default policy/status,
  and stored route intent while clearly indicating that routes are not applied.
  Existing PipeWire UI remains in place.
- The controller proxies authenticated routing-intent GET/PUT requests to a
  selected registered node. The Windows Audio page can save or remove an
  app-to-output intent using the stream's stable application matcher and the
  endpoint's stable device ID. It does not use runtime PIDs/session IDs, create
  virtual buses, or apply routes; the UI labels each route as saved and not
  applied. The editor also stores `follow_system` or `keep_selected_routes` as
  desired default policy, plus a stable selected output endpoint for
  `keep_selected_routes`. It shows the observed system output, selected target
  presence/activity, and graph policy status. These values are desired intent
  only; Ozma does not call `SetDefault` or enforce the target after hot-plug.
  The backend-neutral status reducer was added in
  [3c6b53e](https://github.com/ozmalabs/ozma/commit/3c6b53e), and the Windows
  graph integration followed in
  [ef76cf4](https://github.com/ozmalabs/ozma/commit/ef76cf4). The graph
  compares current default endpoint IDs and endpoint default-role assignments
  with the previous observed graph snapshot. The later
  [6ac443c](https://github.com/ozmalabs/ozma/commit/6ac443c) integration
  reports that observation as `ObservedSystemChange`, while preserving
  `PinnedUnavailable` when a selected endpoint is known to be absent or
  inactive. The backend always supplies `policy_applied=false`: this is
  observation and status reporting only, not enforcement of either policy. The
  Audio page now gives a recovery message when a pinned policy observes a
  Windows default change, states that existing app streams may follow Windows,
  and links to Sound Settings for manual recovery. This remains user-mediated
  and does not claim that Ozma moved streams or changed the system default.
  The Windows status integration passed in
  [run 46991351983](https://github.com/ozmalabs/ozma/actions/runs/46991351983),
  and the graph-snapshot change observer tests passed in
  [run 46992024736](https://github.com/ozmalabs/ozma/actions/runs/46992024736).
  A Windows 2022 CI smoke check for the read-only host collector was added in
  [974d1a4](https://github.com/ozmalabs/ozma/commit/974d1a4). Inspection of its
  first artifact exposed a bad `IMMDeviceCollection` IID; the collector and
  smoke validation were corrected in
  [dfb47e1](https://github.com/ozmalabs/ozma/commit/dfb47e1). The corrected
  Windows collector smoke job passed in
  [run 46993910683](https://github.com/ozmalabs/ozma/actions/runs/46993910683)
  after the CI capability lookup was fixed in
  [f162b42](https://github.com/ozmalabs/ozma/commit/f162b42). Its uploaded
  report records successful render/capture endpoint enumeration with empty
  lists on a headless Windows Server 2022 runner, no default endpoints for any
  role, and `core_audio=partial`. This verifies PowerShell execution, Core
  Audio enumeration, and partial-report behavior on that runner; it does not
  qualify physical endpoints or audio behavior. The separate Rust Windows job
  in run 46993910683 also completed successfully; its checks are listed in the
  run summary above.
  The supported API boundary and virtual-endpoint path are recorded in the
  [Windows default-policy API audit](windows-default-policy-audit.md).
  The target remains stored when missing or when policy changes. This only
  works when that node has its optional intent store enabled. Focused
  controller tests cover a missing selected output remaining persisted and a
  truncated endpoint inventory reporting presence as unknown. These tests
  protect intent/status reporting; they do not enforce the selected target.
  The Audio page
  also groups stable app identities against output endpoints in a bounded
  app-to-output intent matrix. Matrix cells create/re-enable or disable saved
  routes using stable app/device Plumbs, show the read-only preflight status,
  and remain explicitly saved/not applied; toggling a cell never starts an
  experimental relay. A separate input saves dormant application routes from
  an explicitly supplied, bounded absolute Windows executable path, normalized
  as `exe:<lowercase full path>`; the UI never guesses from a process name or
  basename. Saved application Plumbs remain visible in the bounded matrix when
  no matching stream is currently observed and are labeled dormant. Their
  preflight remains `application_missing` until the graph reports a matching
  application identity. On Windows WASAPI, the read-only preflight can now
  derive that same `exe:<lowercase full path>` selector from an absolute
  `executable_path` when no explicit `application_id` is stored. It still
  requires an exact identity match in the stream inventory and does not
  select a PID or apply the saved route. When the selected target is present
  and active but is not the observed Windows default, the Windows panel offers
  a user-triggered
  `ms-settings:sound` link. It opens Windows Sound Settings for the user to
  select the target manually; Ozma does not change the default through this
  action. When polling or a native MMDevice callback reports a default change,
  the page also offers the same recovery link; active app rows link to
  `ms-settings:apps-volume` for Windows' per-app output selection. The URIs
  are listed in Microsoft's
  [Settings URI reference](https://learn.microsoft.com/en-us/windows/apps/develop/launch/launch-settings-app).
  When the pinned endpoint is absent, the page now calls out that Windows may
  continue on another default, keeps the stable selection, and offers direct
  links to Sound Settings and Volume Mixer plus the available-output selector
  for a manual replacement. An incomplete endpoint inventory is reported as
  unknown and does not trigger a guessed fallback. This is user-mediated
  recovery only; it does not reroute existing application streams.
  MMDevice's documented enumerator supports endpoint enumeration, reading
  default endpoints, and registering endpoint notifications; it does not
  expose a public default-endpoint setter ([interface methods](https://learn.microsoft.com/en-us/windows/win32/api/mmdeviceapi/nn-mmdeviceapi-immdeviceenumerator), [device events](https://learn.microsoft.com/en-us/windows/win32/coreaudio/device-events)). Windows stream switching is
  performed by client applications that implement the Core Audio stream
  routing notifications ([stream routing](https://learn.microsoft.com/en-us/windows/win32/coreaudio/getting-the-default-device-endpoint-for-stream-routing)). These links are user-triggered recovery aids, not
  route enforcement or an automatic override.
  When the endpoint inventory exceeds the snapshot limit, graph observations
  now retain previously seen endpoint state and suppress removal/default-role
  inferences for endpoints outside the visible prefix. A later complete
  inventory confirms removals. This prevents a truncated snapshot from
  looking like a hot-plug event; it remains observation only and does not
  enforce `KeepSelectedRoutes` or preserve app playback. Regression coverage
  exercises partial then complete inventories.
- The controller now proxies common graph and Windows endpoint/session/media
  controls to a selected registered node. The Audio page selects a node with an
  API port, identifies Windows graph backends explicitly, and leaves the
  existing PipeWire controls available for non-Windows nodes.
- ControlManager now provides `media.play`, `media.pause`,
  `media.toggle_play_pause`, `media.next`, and `media.previous` actions. These
  proxy the selected node's `/audio/media/command` endpoint using its bearer
  token and log accepted, unsupported, and rejected outcomes without logging
  credentials. Bindings can use `app:<application_id>` to resolve a fresh
  session inventory, preferring the current matching session and otherwise
  choosing a deterministic match; literal GSMTC `session_id` values remain
  supported but are transient. Control surfaces select the target with the
  dedicated `session` binding field, shared with `media.seek`; the older
  command `value` selector remains supported for existing configs. They can
  target `@active` or a registered node ID. Command support remains
  per-session and is reported by Windows.
- ControlManager and opt-in remote widget descriptors also expose
  `audio.endpoint.volume`, `audio.endpoint.mute`,
  `audio.endpoint.toggle_mute`, and matching `audio.stream.*` actions through
  the existing node Core Audio control APIs. Actions require an explicit node
  target and endpoint/session selector; volume is normalized to `0..1`, mute
  requires a boolean, and toggle reads current state before writing. Unsupported
  or stale object controls return their per-object errors to widget callers.
  These actions change volume/mute only. Route matrix edits remain saved intent
  and do not apply routing or change Windows defaults.
- Remote widget descriptors and ControlManager now also expose saved
  `audio.route.enable`/`audio.route.disable` controls and mix-bus master gain/
  mute actions. They address stable route/bus IDs and use serialized node-side
  partial writes that change only the named fields. Route enable clears the
  route's experimental auto-reconcile opt-in when set, and enable/disable never
  starts an experimental relay. Bus actions return `saved_only: true`; both
  route and bus actions retain `applies_routes: false` until a backend realizes
  the graph.
- PipeWire/PulseAudio nodes now expose the common `AudioGraph` contract using
  their existing read-only inventory. The adapter reports stream targets and
  current defaults, but does not invent realized graph links or claim stored
  route intents/default policies are enforced.
- Windows graph polling compares successive endpoint IDs and OS default
  endpoint IDs plus endpoint active state in the running node process. A
  Windows-only MMDevice notification worker now separately receives native
  endpoint-added/removed/state and default-role callbacks on its own COM MTA
  thread. Its graph status reports registration availability or startup error,
  up to 128 recent callbacks since the previous graph read, and a cumulative
  dropped-event count since service start. The Audio page summarizes the latest
  five callbacks with endpoint ID, direction/role, and active state when
  Windows supplies those values. Snapshot comparison deltas remain
  polling-based; native callback events are distinguishable in the common
  graph. These observations do not prevent Windows from changing defaults or
  enforce `KeepSelectedRoutes`. The first polling snapshot establishes a
  baseline, and restarting the node resets it. Runtime callback behavior still
  requires Windows validation.
- The default-off experimental route reconciler now listens for native
  MMDevice endpoint add/remove/state and default-role callbacks, so those events
  wake a fresh sequential reconciliation cycle promptly instead of waiting for
  the next three-second timer tick. A single pending wake is retained and
  repeated events coalesce; the three-second tick remains a fallback for missed
  events and other state changes. This only refreshes route eligibility and
  relay ownership for opted-in experimental relays. It does not enforce
  `KeepSelectedRoutes`, apply saved routes, or prevent Windows from changing its
  default device, and callback behavior still requires Windows runtime
  qualification.
- A bounded Windows process-loopback capture spike targets a PID and includes
  that process's descendants (target process tree). The module declares and
  checks Windows build 20348 as its minimum supported build. It is an isolated
  capture path that does not implement graph routing. It has not yet been
  validated on a Windows host.
- A separate bounded WASAPI endpoint-loopback primitive can capture one
  explicitly resolved active render endpoint in shared mode. It accepts either
  the graph's stable `windows.wasapi:` endpoint ID or its raw MMDevice ID,
  validates known PCM/IEEE-float formats (and a concrete matching channel mask
  for extensible multichannel formats), caps the queue at eight packets and
  each packet at 8192 frames/1 MiB, and carries silent flags plus capture QPC
  positions. It drops on backpressure, detects endpoint invalidation through
  WASAPI errors, and joins on cancellation. Endpoint loopback includes every
  stream using that endpoint and cannot isolate an app; it is not connected to
  route APIs and does not realize a route. A virtual render endpoint driver is
  still required for apps to select an Ozma-controlled source, and Windows
  runtime behavior remains unvalidated.
- A separate Windows WASAPI render consumer now accepts those bounded capture
  chunks for an explicitly selected endpoint. It negotiates shared-mode format
  conversion against that endpoint's mix format and bounds render-buffer waits
  and packet drops. It is not wired into a route API and does not mute or
  reassign source sessions; using it alone would duplicate source playback.
  It remains separate from the opt-in source mute lease below; end-to-end
  routing remains unimplemented.
- An opt-in Windows process relay API now joins process-tree loopback capture,
  the refreshing source-session mute lease, and WASAPI rendering to one
  explicitly selected endpoint. It is limited to four active transient-PID
  relays, supports start/list/stop, and monitors render and mute-lease worker
  termination. After worker initialization, status reports
  `experimental_waiting_for_source_audio` if no process-loopback packets arrive
  within two seconds, or `experimental_waiting_for_render` when packets arrive
  but no render frames have yet been submitted. Submitted frames transition to
  `experimental_rendering_unverified`; this is not confirmation of acoustic
  output. Status also distinguishes startup, failure, and stop; it never reports
  `applies_routes: true` or a healthy/applied graph route. The PID is not
  persisted. Dropping the manager signals and joins
  remaining relay supervisors so graceful node shutdown waits for renderer,
  capture, and best-effort mute restoration; abrupt process termination still
  cannot guarantee OS-level restoration. Starts are serialized by a separate
  gate and publish a bounded `experimental_starting` reservation before slow
  worker initialization, leaving list/stop responsive and counting reservations
  against PID and active-relay limits. Stop during initialization queues
  cancellation; startup checks it between stages and either cleans up/restores
  before removing the reservation or hands the queued signal to the supervisor.
  A stop response received before worker startup may therefore still report the
  starting state while cancellation cleanup is underway.
- The relay starts capture, then mutes matching sessions, then starts rendering.
  Its UI labels the relay experimental and states that the nominal 500 ms
  session polling interval can allow duplicate audio. Whether source mute also
  silences process-loopback capture is unknown until Windows runtime testing.
  Frame counts mean `ReleaseBuffer` succeeded, not that audio was audible.
- Enabled saved app→output route rows can now launch this experimental relay as
  a convenience: the app Plumb's stable `application_id` resolves to current
  render streams/PIDs, and the output Plumb's stable device ID resolves to a
  currently active endpoint. The UI shows missing app/endpoint/PID, relay state
  and submitted/dropped frame counts, another active relay on the PID, and the
  four-relay limit. Starting from a saved row still uses a transient PID; the
  durable intent remains saved and unapplied.
- Experimental relay diagnostics now count received process-loopback packets
  and frames plus packets marked silent by Core Audio, alongside submitted and
  dropped render frames. Packet flags are counted without inspecting their
  samples. For supported PCM only, a separate peak meter inspects the mapped,
  gained, and muted relay packet before WASAPI conversion/submission; this is
  not an endpoint or acoustic measurement. Successful WASAPI buffer
  submission is also not confirmation of acoustic output. Relay status reports
  the initial mute-lease session count and the live number of sessions tracked
  for mute upkeep/restoration. These counts do not prove that every source
  session was discovered or continuously muted.
- The experimental saved-route relay supports an optional persisted per-route
  channel map (1–8 output channels selecting zero-based source channels).
  The map length is the output channel count (1–8); each entry selects an
  available zero-based source channel (0–7). Duplicate selections copy a
  source channel and unselected inputs are omitted; there is no summing/downmix.
  Mapped rendering is enabled only when the map length matches the endpoint
  mix channel count and WASAPI reports a concrete valid speaker mask. Ozma
  builds a matching PCM WAVEFORMATEXTENSIBLE description and preserves shared
  mode rate conversion. The Audio editor uses generic channel numbers and
  describes source-buffer remapping; it does not infer Windows speaker names or
  reconfigure the endpoint layout. Map changes
  stop automatic owners before persisting, while active manually started owners
  reject the edit; reconciliation treats map drift as requiring stop/restart.
  This remains experimental (`experimental: true`, `applies_routes: false`)
  and does not claim that the saved route is realized.
- Relay telemetry includes capture QPC timestamps, capture-to-submit age, and
  estimated queued output frames alongside packet/frame/drop counters. These
  are transport estimates, not acoustic latency or proof of audible output.
- The Audio page now turns relay status into concise operator guidance for
  startup, missing source packets, capture without render submissions, failed
  and stopped states, and nonzero renderer/fan-out drops. It repeats the key
  warnings that accepted WASAPI buffers do not prove audible output and
  best-effort source muting can still allow duplicate playback. The guidance
  uses existing status/counters and does not assert route realization or
  diagnose endpoint acoustics. UI type-check/build validation is required;
  live Windows and physical-device qualification remain separate gates.
- The experimental relay reports a lock-free two-second hold of the maximum
  normalized PCM peak in the shared output renderer and mirrors it to each
  owner sharing that output. The Audio page displays dBFS and labels the meter
  as relay PCM before WASAPI conversion/submission. Unsupported sample
  representations do not reach a renderer and therefore do not produce a
  meter. This does not measure endpoint electrical or acoustic output.
- `ozma-audio` now exports a pure saved-route preflight planner over an intent
  document and a supplied common graph. It reports disabled, invalid or
  unsupported app matchers, missing/ambiguous app streams or endpoints,
  inactive endpoints, unsupported routing capability, incomplete truncated
  inventories, and ready-but-unapplied routes. It matches application Plumbs
  by exact stable application identity (`exe:` image path or package AUMID) to
  render/source streams. On the Windows WASAPI graph it can resolve a full
  `executable_path` when no explicit `application_id` is stored. Device Plumbs
  match only by exact stable ID to sink endpoints; names are not guessed.
  Runtime session/process and endpoint backend handles are
  returned only when each match is unique in a complete inventory. This
  assessment performs no audio mutation and never starts an experimental
  relay; `ready_but_unapplied` is not an applied route.
- The node exposes that planner through read-only `GET
  /audio/routing-preflight`, which loads the configured saved intent and
  assesses it against a fresh bounded graph snapshot. Normal route status stays
  `unsupported_capability` while Windows lacks generic route application. A
  separate experimental-relay eligibility result is available only when the
  process-loopback runtime is supported and one exact enabled application and
  active output resolve in a complete inventory with an active source stream
  and transient PID. This eligibility permits an attempt only; it does not
  change normal route status or imply `applies_routes`.
- A route-scoped `POST /audio/routing-intent/{route_id}/experimental-relay`
  accepts only the durable route ID. The node reloads the intent, takes a fresh
  graph snapshot, recomputes eligibility, requires exactly one matching route
  and preflight result, then resolves the transient PID and endpoint backend ID
  itself. For this route-scoped path, preflight additionally requires an
  `exe:<full Windows image path>` identity. Process-loopback opens the selected
  process handle, queries its image path on that same handle, and compares a
  case-insensitive, slash-normalized path before activating capture, then
  confirms that process is still running. Capture keeps that handle open
  through the relay. The route-scoped mute lease independently opens the root
  process, verifies the same executable identity before process-tree/session
  enumeration, and rechecks that handle immediately before its first mute
  operation. The lease also polls that retained handle before every membership
  refresh and after each process/session enumeration, before applying refreshed
  mutes; an exited root or wait error ends the lease and triggers restoration.
  This prevents a later poll from following a reused root PID, but does not
  make process-tree snapshots and session controls atomic with identity checks.
  Descendant processes are not individually pinned or verified, the root may
  exit after the final check and before a mute call, and newly created sessions
  can still play during enumeration-to-mute and next-poll intervals. The response carries
  `experimental: true`, `applies_routes: false`,
  the fresh preflight result, and relay status. Relay status keeps its generated
  transient relay `route_id` distinct from an optional durable `saved_route_id`
  association set by route-scoped starts; generic PID starts have no saved
  route ID. A manual button creates manual-origin relays; the separate route
  opt-in creates automatic-origin relays. Graph refreshes and matrix toggles do
  not start relays, while the explicit auto-reconcile checkbox does. The generic
  transient-PID relay endpoint remains for compatibility. This relay still
  does not apply the durable route and remains subject to the documented
  duplication and acoustic-output limitations.
- Relay internals represent one verified source as a `ProcessCaptureGroup`:
  one process-loopback capture feeds a bounded nonblocking dispatcher, one
  mute lease is held for that source, and each distinct endpoint renderer has
  an independent bounded queue. Multiple route owners can share the same
  `(PID, exe application_id)` group, including owners for the same endpoint;
  they retain independent relay IDs and statuses. Stopping one owner detaches
  only that owner, stopping a shared endpoint renderer only after its last
  owner leaves, and restoring the source mute lease only after the last group
  output leaves. A slow output increments its own fan-out-drop counter instead
  of blocking other outputs; renderer failure retires that endpoint's owners,
  while capture/dispatcher/mute failure stops the whole group. Generic raw-PID
  starts remain isolated and cannot join a verified group. Group/endpoint
  output caps and an operation gate bound resources and serialize attach versus
  stop. This is still an experimental relay rather than a realized saved route:
  `routing:false` and `applies_routes:false` remain explicit. Teardown stops
  renderers, then dispatcher/capture, then restores the source mute lease.
- Intent schema v4 adds per-route `gain_millidb` (-60000 to +12000, or -60 to
  +12 dB) and `muted`, defaulting old v1/v2/v3 routes to unity and unmuted.
  Authenticated route controls persist these values and update active relay
  output controls at packet boundaries. Scaling accepts only identified PCM or
  IEEE-float representations (including exact extensible SubFormat GUIDs),
  validates channel/block alignment, and clamps integer/float output. Owners
  sharing one endpoint renderer must use identical controls; incompatible live
  updates are rejected. These settings affect only the experimental relay and
  do not claim that a saved Windows route is applied.
- Ozma ControlManager and remote widgets expose saved-route gain/mute actions
  with a stable saved route ID selector. Normalized fader values `0..1` map to
  `-60..+12 dB`; mute toggles read the persisted intent before writing. The
  node control API accepts partial gain or mute updates to avoid overwriting
  the other field. These actions still report `experimental: true` and
  `applies_routes: false`, including when they also update an active relay.
- Ozma widgets and physical control bindings can select a saved route's output with the
  explicit `audio.route.output` action. The descriptor names both the stable
  route ID and the destination Plumb ID. The node checks that the saved Plumb
  is a physical/virtual sink, that its stable endpoint appears exactly once in
  a complete current inventory, and that the endpoint is active. Changing the
  destination stops associated automatic experimental relays before saving;
  the reconciler may start an opted-in relay again on its next fresh cycle.
  Any active manual relay causes a conflict and remains untouched. The action
  changes saved intent only: it reports `applies_routes: false` and does not
  promise duplicate-free playback.
- Ozma widgets and physical control bindings can set a route's static channel
  map with `audio.route.channel_map`. The declared map contains 1–8 integer
  source channel indices in the range `0..7`; invocation values cannot replace
  it. The action uses the existing route-controls endpoint, which stops
  associated automatic relays before persistence and rejects an active manual
  relay without changing it. The map updates saved intent and reports
  `applies_routes: false`.
- Read-only `GET /audio/routing-reconciliation-preview` evaluates fresh
  preflight eligibility against saved route associations and current relay
  status. It reports `would_start`, `would_stop`, `would_update_controls`,
  `unchanged`, or `blocked`,
  including associated relays whose saved route was deleted. The pure evaluator
  accounts for per-route opt-in, manual versus automatic relay origin, current
  PID/endpoint match, active relay conflicts, and relay capacity. The Windows
  Audio page shows a default-off opt-in; enabling it also enables the saved
  route. Manual relay stops can be restarted at the next three-second cycle
  until the route opt-in is turned off. Only automatic-origin relays associated
  with opted-in routes are started/stopped; deleted-route cleanup likewise
  ignores manual relays. Target changes stop first and are reconsidered on the
  following cycle. Global or route-specific incomplete inventory blocks starts
  and destructive cleanup. The worker uses fresh intent, graph, preflight, and
  relay status for each sequential cycle, while normal route capability remains
  unsupported and `applies_routes: false` remains explicit. On shutdown the node
  gives the worker a 60-second cooperative window, signals automatic relay
  cancellation if startup exceeds that window, then continues awaiting in-flight
  blocking startup so it can stop a newly created relay. This is a soft target,
  not a hard shutdown bound: a stuck Windows/COM call can delay final shutdown.
  Start failures retry per route with exponential backoff from 3 seconds up to
  60 seconds, and repeated cycle errors are logged at most every 30 seconds.
  The three-second normal poll means opt-out/disable cleanup is eventual and can
  be delayed by a current blocking start. The preview endpoint
  remains read-only and does not itself start/stop workers. This experimental
  mode does not satisfy the Windows host no-duplicate qualification gate.
- A bounded Windows discovery primitive now snapshots the current target
  process tree and matches active render sessions by PID. It caps process,
  endpoint, and session counts and is not wired to routing. It does not mute
  sessions, restore prior controls, or track child processes/sessions created
  after its snapshot; it therefore provides no duplicate-audio guarantee.
- An internal Windows mute-lease primitive now snapshots active render sessions
  for a target process tree, saves each session's mute state, and mutes
  transactionally. It leaves master volume untouched, rolls back earlier mute
  changes if acquisition fails, offers explicit fallible restoration, and
  restores mute best-effort on drop. COM sessions stay on the lease worker
  thread. While active, it polls the bounded process tree and render-session set
  every 500 ms, mutes new matching sessions, and restores sessions that leave
  the matched set. A refresh failure triggers best-effort restoration of the
  full lease and terminates the worker. Polling leaves a process/session
  creation-to-mute window: the nominal interval is 500 ms, and the delay can be
  longer if enumeration or OS control calls stall. For verified leases, the
  original root handle is checked before and after each refresh to avoid
  following a reused root PID; raw-PID leases retain their existing behavior.
  This is not wired as routing and does not guarantee duplicate prevention. It
  has not been validated on a Windows host.
- On active render endpoints present when a mute lease starts, the lease also
  registers the documented Core Audio session-created notification. The COM
  callback only queues one bounded refresh signal; enumeration, process identity
  checks, mute updates, and restoration remain on the lease's MTA worker.
  Registration is best-effort and the 500 ms poll remains as fallback,
  including for endpoints added after registration. A new session can still
  begin playback before its callback is processed and muted, so this reduces
  discovery delay without providing a no-duplicate guarantee. Windows runtime
  timing and callback behavior still require host validation. See Microsoft's
  [registration requirements](https://learn.microsoft.com/en-us/windows/win32/api/audiopolicy/nf-audiopolicy-iaudiosessionmanager2-registersessionnotification)
  and [callback threading](https://learn.microsoft.com/en-us/windows/win32/api/audiopolicy/nf-audiopolicy-iaudiosessionnotification-onsessioncreated).

The following implementation and live-validation gates remain open. Software
features already implemented are described in the completed-work record above;
items below identify what is still missing or still needs an audio-equipped
Windows host.

- Automatic saved-route realization and normal route application. An
  explicitly started experimental relay can take multiple active stable
  `exe:` sources, process them through a saved multi-source bus graph, and
  render the mix to the bus route's selected endpoint. The controller reports
  relay and bus state, and the UI exposes start/stop actions. This relay is not
  automatic policy enforcement and does not imply that arbitrary stored routes
  are applied. It supports bounded linear source-rate conversion only for
  source-to-bus rates between 1:2 and 2:1; this path remains unqualified on a
  Windows host. Virtual capture outputs and a no-duplicate guarantee remain
  unsupported.
  The relay acquires a verified process-tree session mute lease before starting
  process-loopback capture; the lease restores prior mute state at teardown.
  This fixes the software startup order and reduces the relay's own
  capture-before-mute overlap. Session discovery and mute updates remain
  asynchronous and are not atomic with playback, so a
  creation-to-mute window remains; the lease does not guarantee duplicate-free
  playback or reassign an app's existing stream. The live
  multi-source relay fans in process captures and renders aligned output
  windows through the saved graph, but startup timing, drift, underruns,
  whether muting affects process-loopback capture, and source restoration still
  require live Windows qualification before this can be reported as an applied
  route. Microsoft's
  [`AUDCLNT_STREAMOPTIONS_POST_VOLUME_LOOPBACK` documentation](https://learn.microsoft.com/en-us/windows/win32/api/audioclient/ne-audioclient-audclnt_streamoptions)
  describes a loopback tap after volume/mute processing when requested; the
  default loopback tap is before that processing. Microsoft's
  [endpoint loopback driver property](https://learn.microsoft.com/en-us/windows-hardware/drivers/audio/ksproperty-audioloopback)
  separately describes tap points before or after endpoint volume/mute for
  endpoint loopback. The
  [Application Loopback sample](https://learn.microsoft.com/en-us/samples/microsoft/windows-classic-samples/applicationloopbackaudio-sample/)
  describes capture scoped to a process tree and not tied to one physical
  endpoint. These documents do not specify whether muting a source render
  session preserves this process-loopback capture, so only a live host test can
  answer that for the supported Windows path. Process-loopback startup waits up
  to 12 seconds; on timeout it requests cancellation and detaches the capture
  worker so relay startup can restore the mute lease. A later return from a
  stalled native call observes cancellation and stops capture before
  publishing a successful startup. Core Audio mute and restore calls are
  synchronous and have no hard deadline, so an OS call that itself stalls can
  still delay startup cleanup or source restoration.
- Live Windows validation of GSMTC session enumeration, metadata, playback
  state, command availability, seek behavior, and session-to-stream association.
  The node already enumerates sessions and exposes these controls in software;
  hosted CI does not establish behavior with real media applications.
- Enforcement of `Follow Windows default` or `Keep my routes` during default
  changes and hot-plug events.
- A virtual audio driver, its signed installation lifecycle, or clean install,
  update, rollback, and removal behavior.
  The driver evaluation now distinguishes package staging/removal commands
  from a tested rollback: Microsoft documents that `pnputil /add-driver`
  with `/install` does not force a lower-ranked package, while
  `pnputil /delete-driver` with `/uninstall` removes the package and `/force`
  can remove one still in use.
  Retaining and restoring a known-good package therefore needs an installer-
  supported recovery path tested against endpoint IDs, loaded version, reboot,
  and Driver Store inventory. The cited command behavior is public Windows
  documentation, not evidence for any Ozma or vendor installer; no driver
  lifecycle code can be qualified until a candidate package and installer
  exist. See the [driver rollback constraint](windows-audio-driver-evaluation.md#installer-rollback-constraint).
- Live Windows validation of hot-plug/default-change observations, endpoint
  notification behavior, native speaker-layout writes on representative
  hardware, relay runtime and acoustic output, latency, drift, sleep/resume, and
  application compatibility.
- Applied routing for either backend, including reliable realization reporting
  and enforcement of stored route/default policy.

The manual Windows workflow, including `cargo test -p ozma-audio`, the Windows
agent/node checks, focused mute-lease and endpoint-loopback tests, and release
ZIP/MSI packaging, passed on commit `e050047` in
[run 46949016294](https://github.com/ozmalabs/ozma/actions/runs/46949016294).
This validates compilation, focused tests, and packaging; it does not replace
the live Windows host, hardware, duplicate-playback, or driver lifecycle gates
below.

For live-host work, first capture a read-only baseline with
[`tools/collect-windows-audio-qualification.ps1`](../../tools/collect-windows-audio-qualification.ps1)
and retain its JSON report alongside the Ozma build and hardware/test notes.
The collector records OS/build and architecture, render/capture endpoint
identity and state, shared-mode mix formats, default endpoints by Windows role,
and Windows signed-driver inventory metadata. See the
[capture guide](../../tools/windows-audio-qualification-capture.md) for its
scope and invocation. This inventory is preparation for qualification, not
evidence of acoustic output, routing, hot-plug recovery, latency, drift,
sleep/resume, application compatibility, driver Code Integrity acceptance,
or install/update/rollback/removal behavior.

The milestone exit gates below remain unchanged. In particular, the existing
Milestone 0 routing/no-duplicate proof and subsequent service, driver, and
release gates still apply.

## Milestone 0 — Prove the Windows audio path

Build a small Windows-only technical spike before committing to a driver or
making broad API changes.

- Enumerate render and capture endpoints with stable IDs, names, state,
  supported formats, channel layouts, and default roles.
- Capture system loopback and per-process loopback where supported. Identify
  whether the original stream can be muted or reassigned reliably enough to
  avoid duplicate audio when Ozma processes and re-renders it.
- Play to a selected physical endpoint and measure round-trip latency, device
  removal recovery, and clock drift for two output devices.
- Validate Windows media-session discovery and transport behavior with real
  media applications; the GSMTC enumeration, metadata, playback-state, command,
  timeline, and artwork paths are implemented, but their live Windows behavior
  remains unqualified (see the open validation gates above).
- Evaluate a maintained signed Sysvad-derived virtual audio driver for the
  needed render and capture endpoints. Record its license, signature chain,
  supported Windows versions, channel limits, installation privileges,
  update path, and redistribution terms.
- The reusable candidates reviewed so far do not clear the combined signing,
  redistribution, and lifecycle requirements. A scoped Sysvad-derived driver
  cost and effort estimate is documented in the [driver evaluation fallback
  cost model](windows-audio-driver-evaluation.md#custom-sysvad-derived-driver-cost-model--planning-estimate).
  That estimate is planning evidence only; it is not approval to build a driver
  or purchase signing services. Driver go/no-go and install lifecycle gates
  remain open.
- Probe `IAudioChannelConfig` on representative physical devices. Separate
  endpoint configuration controls from channel mapping Ozma can perform in
  software.

**Exit gate:** demonstrate one source app routed through Ozma to a physical
output and to a virtual capture endpoint, with no duplicate playback; capture
one app independently of another; recover from endpoint removal; and document
which apps and driver paths cannot be controlled. If the candidate driver
cannot meet requirements or cannot be redistributed, estimate a Sysvad-derived
Ozma driver and its Microsoft signing/release costs before proceeding.

## Milestone 1 — Define the backend-neutral control contract

Extend the routing graph and controller API before making the page Windows-
specific.

- Model endpoint, application stream, virtual endpoint, route, mix bus,
  channel map, and media session as distinct objects with durable Ozma IDs and
  transient runtime IDs.
- Report backend capabilities per endpoint and per stream: route, capture,
  playback, volume, mute, channel configuration, media metadata, and available
  transport commands.
- Represent desired routes separately from runtime realization, including
  active, absent, blocked, degraded, and unsupported states with reason codes.
- Add an explicit default-device policy: follow Windows, or keep the selected
  outputs and per-app routes. Store endpoint identity robustly and handle
  endpoint re-enumeration without losing the user's selection.
- Version the API contract and keep PipeWire graph responses compatible while
  the UI migrates to the common model.

**Exit gate:** the same controller/UI data model can describe a PipeWire graph
and a mocked Windows graph without backend-specific branching in the route
editor.

## Milestone 2 — Implement the Windows audio service

Implement the service behind the contract using native Windows audio APIs.
Keep the existing PipeWire adapter unchanged.

- Put the reusable graph and route policy in `ozma-audio`; keep Windows COM,
  WASAPI, and WinRT bindings in a Windows-only module or a small companion
  crate if that gives cleaner dependency and packaging boundaries.
- Use MMDevice APIs for endpoint discovery, endpoint state, default-role
  notifications, and device lifecycle. Keep COM callback work bounded and
  transfer state changes onto the service's async control loop.
- Use WASAPI shared-mode clients for capture and render. Add process-loopback
  capture where supported, session volume/mute controls, format conversion,
  bounded buffers, and explicit latency reporting.
- Implement graph mixing, gains, mute/solo, channel mapping, and filter stages
  in user mode. Do not put routing policy or the UI in the kernel driver.
- Preserve routes as app streams start, stop, and restart. Use executable/app
  identity plus user overrides instead of transient session IDs.
- Do not change the system default endpoint as a side effect of choosing a
  route. Any action that changes Windows defaults must be explicit and
  reversible.

**Exit gate:** the service can enumerate, observe, capture, mix, render, and
reconcile desired routes without the dashboard or PowerShell audio modules.

## Milestone 3 — Add virtual endpoints and installer lifecycle

- Integrate the signed candidate driver behind a versioned installer
  component, if Milestone 0 validates its functionality, signature, license,
  and redistribution terms.
- Expose stable Ozma render and capture endpoints to ordinary Windows apps.
  Verify sample rates, channel counts, shared-mode formats, reconnect, sleep,
  upgrade, rollback, and uninstall behavior.
- If no candidate meets the requirements, make the go/no-go decision for a
  Sysvad-derived Ozma driver. Keep it minimal: endpoint transport only; all
  graph management remains in user mode. Include Microsoft signing and driver
  support as release requirements.
- Make driver status visible to Ozma. Missing, blocked, or incompatible
  drivers must produce an actionable state; never claim app-to-app routing is
  active when the required endpoint is unavailable.
- Preserve endpoint IDs and user settings across driver updates wherever the
  Windows driver model permits.

**Exit gate:** a clean Windows installation can install, use, upgrade, and
remove the endpoint component without manual test-signing or instructions to
disable Windows security.

## Milestone 4 — Ship the Ozma mixer and routing UI

Replace the PipeWire-only assumptions in the Audio page with the common graph
contract.

- Show active and saved application Plumbs, physical/virtual devices, network
endpoints, stream activity, format, latency, and capability limitations.
- Let users create and rename buses and routes, connect one source to multiple
destinations, set per-route gain/mute, and choose channel mappings.
- Provide a simple default view and an editable graph/matrix view; expose
  detailed controls only when the user opens a Stream, route, bus, or device.
- Add per-app route persistence and easy assignment for apps that are not
currently playing. Show when the app has to be launched or configured to use
an Ozma endpoint.
- Add `Follow Windows default` and `Keep my routes` policies with a visible
current physical destination. Show a hot-plug change and let the user override
it; do not silently redirect a pinned route.
- Reuse Ozma's existing widget/control-surface model for mute, volume, route,
  bus, monitor, and media actions instead of hardcoding a single console
  layout.

**Exit gate:** a user can build and save a multi-app, multi-output mix in Ozma,
restart the apps and Ozma, and see the same route intent restored.

## Milestone 5 — Add endpoint configuration and media controls

- Surface supported device formats, channel layouts, and device controls from
  Windows. Use native controls when supported; otherwise offer software
  channel mapping and label it clearly as graph processing.
- Provide a speaker setup flow that tests channel order and lets users save a
  layout per endpoint. Do not write undocumented registry settings or imply
  that software remapping reconfigured hardware.
- Associate Global System Media Transport Controls sessions with application
  Plumbs using app identity. Show title, artist, artwork when available,
  playback state, and timeline.
- Expose only supported media commands (play/pause, previous/next, seek, etc.)
  and report command acceptance. A missing controllable session must not hide
  the application's audio route.
- Make media actions available to Ozma widgets and external control surfaces.

**Exit gate:** media metadata and controls work for cooperating players, and
unsupported sessions or speaker-layout operations have clear per-capability
status.

## Milestone 6 — Reliability and release qualification

- Exercise endpoint hot-plug, Bluetooth profile changes, HDMI/display changes,
  USB interfaces, default-role changes, sleep/resume, app restarts, and driver
  restart while preserving selected route policy.
- Validate common desktop apps, browsers, conferencing apps, games, DAWs, and
  applications that use exclusive or vendor-specific audio paths. Document
  limitations and recovery steps.
- Measure latency, drift, CPU, memory, and underruns across common sample
  rates, channel layouts, and simultaneous routes. Add bounded buffering and
  fail-safe behavior so a service or plugin failure does not leave a silent
  route appearing healthy.
- Qualify driver signing, installer elevation prompts, clean install, update,
  rollback, removal, and Windows security configurations. Keep a supported
  driver version matrix and release notes.
- Keep media transport control optional and isolate it from real-time audio
  so a stalled media session cannot interrupt playback.

## Recommended first release slice

Target a useful MVP before advanced DAW features:

1. Endpoint and app-session discovery with capability reporting.
2. Persistent per-app routing to physical devices, plus an Ozma virtual render
   and capture endpoint for generic app-to-app paths.
3. A simple custom Ozma mixer with multiple outputs, gain, mute, and meters.
4. Follow-default versus keep-route hot-plug policy.
5. Basic Windows media session metadata and play/pause/next/previous where
   supported.

Defer VST hosting, ASIO device aggregation, sample-accurate inter-device sync,
and room correction on Windows until the core route and driver lifecycle are
stable. Keep the graph schema capable of representing them so the MVP does not
lock Ozma into a fixed bus layout.

## Main risks and decisions

| Risk or decision | Plan |
|---|---|
| Driver signing, license, and maintenance burden | Validate reusable signed driver first; gate custom driver work on real gaps and a funded signing/release plan. |
| Capturing and replaying app audio can duplicate sound or add latency | Prove source muting/reassignment and latency in Milestone 0; prefer routing into virtual endpoints where possible. |
| Windows default-device behavior may change on hot-plug | Store explicit user policy, observe endpoint events, and use the Ozma virtual endpoint as an opt-in stable default. |
| App support varies, especially exclusive/vendor audio paths | Report capabilities and route status per stream; expose manual endpoint choice or unsupported state rather than pretending full control. |
| Physical speaker configuration is driver-specific | Use supported Windows endpoint controls and fall back to explicit Ozma software mapping. |
| Media control support varies by application | Treat sessions and individual commands as optional capabilities associated with, but distinct from, audio routes. |
| Real-time audio must remain stable while control/UI changes | Keep real-time graph work independent from controller, media session, and widget event loops. |
