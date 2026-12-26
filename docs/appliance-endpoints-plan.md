# TVs, smart displays and room appliances: implementation plan

**Draft · 26 December 2026.** Integration work under the [active roadmap](project-plan.md#work-packages).
Review baseline: runtime `a982fedeb`, SDK submodule `549db9b`; local work in
progress was present. Record clean revisions again for every acceptance run.
See [execution evidence](#execution-evidence) for partial results. Names A0–A8 are local test references; use
the parent work-package IDs in PRs and reports.

## Execution evidence

TV Home, app handoff and discovery changes follow the [viewer experience
review](tv-home-experience.md#review-process). The [executable DAG](tv-home-review.drawio)
is part of appliance CI. Keep launch acknowledgement distinct from verified
foreground, viewer endorsement and physical endpoint qualification.

**TV implementation decision:** use the [native Rust appliance client](../ozma-appliance-native/README.md)
for the Hisense. Keep the browser as the virtual touch peer and a protocol
reference. The existing VIDAA Browser tile cannot load a native executable.
Qualify native packaging, ABI, graphics, input, exit and recovery independently
before changing the launcher. The generic receiver uses the existing Display
session, definition and screen registration contracts. The timer is one
application provider. An isolated X11 run switched from the controller's
`panel-status` to a library layout and returned a bound interaction without
restarting. Physical VIDAA qualification is still pending.

**27 December · local qualification.** The same window negotiated a scene,
waited for its PNG and removed it on a delta. Both KVMA builds displayed a
synthetic H.264 stream from a pinned loopback node under Xvfb. The desktop
build also composited and removed a PNG over that stream. The portable
viewer requires FFmpeg and supports video and optional key input only.
Synthetic media playback used a private PCM sink. The ARMv7 build with the
portable viewer passed alvidaa validation, requires GLIBC through 2.30 and
rendered `examples/rich.json` under QEMU. No supervisor installation, hardware
playback, panel signalling, physical control or microphone trial was performed.

At `8d879ae9d` with SDK `549db9b`, 56 appliance Python tests passed locally,
including Firefox HTTPS/WSS pairing, expiry and revocation. The 21 browser
adapter JS tests and [synthetic catalogue](../web/display/appliance-catalog-demo/README.md)
Firefox check also passed. Use the [timer instructions](../web/display/appliances/README.md)
for Playwright and Firefox setup. From the runtime root, run:

```sh
python -m pytest -q tests/test_appliance*.py tests/unit/test_appliance*.py controller/tests/test_appliance*.py
node --test web/display/appliance-*.test.mjs
python web/display/appliance-catalog-demo/check_firefox.py
```

| Case | Demonstrated | Open |
|---|---|---|
| A0 | [Synthetic profiles](../tests/fixtures/appliances/inventory/profiles.json), lifecycle and permission replay | Live discovery and admission |
| A1–A2 | Firefox touch and remote contexts, display-only input refusal, SQLite recovery and expiry; CI job added | CI run, physical remote and touch device, independent Pi isolation |
| A3 | Mock catalogue and scoped HA observer, withdrawal and image fallback | Firmware bindings, real sensor and foreground readback |
| A4–A5 | Simulated capture and [two listeners extending one journaled timer](../controller/tests/test_appliance_room.py) with lost receipt, revocation and stale timer | Consented hardware, speech recogniser and speaker effects |
| A6 | [CPU tone detection and contention](evidence/appliance-inference.md) | Measured appliance inference and W1 placement |
| A7 | [Three generated playback fixtures](evidence/appliance-playback.md) | Receiver output, panel signalling and remaining matrix |
| A8 | [Simulated lifecycle](../tests/unit/test_appliance_lifecycle.py) | Physical recovery and stock controls |

## First demonstration

**Deployment constraint:** the TV is the room endpoint. Run the entire TV
acceptance suite with the Raspberry Pi 5 powered down or isolated. The TV may
use authorised network services directly. No Pi bridge, HDMI source, audio
reference, microphone, app host or fallback is required. Reserve the Pi for
dedicated Ozma testing in a separate scope. Its absence must never select a
different room's microphone. If TV capture is unavailable, report that limit.

Start a room timer on a touch display. Show the same timer on a TV, extend
it once with the remote, disconnect the TV and cancel on the touch display.
Reconnect: the cancelled timer stays cancelled. Repeat with push-to-talk and
two listening terminals. A single request causes one effect and one reply.
If neither microphone is available the first demonstration still works.

This exercises the difference between **one application**, **two presentations**
and **several independently admitted input and output routes**. Keep the timer
on its original host. A speaker-only fixture consumes the expiry announcement;
a display-only fixture has no input grant. Neither needs to emulate a TV.

## Where the work belongs

| Roadmap owner | Reuse | Deliver here |
|---|---|---|
| R1/R2, F1/F4, D1 | [Hardware inventory](host-hardware-capability-plan.md), [device database](routing/device-database.md), [aperture policy](aperture-policy.md) | Compound appliance identity, independent evidence and grants for each operation, expiry and withdrawal |
| P1/P3, F2/F3 | [Endpoint methods](routing/endpoints.md), [display adapters](display-device-adapters.md), [remote UI recovery](remote-ui-ir-plan.md), [Android](android-app-plan.md) | One remote and one touch adapter; qualify scene recovery separately from input |
| P1/W2 | [Application bindings](apps-architecture.md), [display execution](display-platform-execution-plan.md), [remote scenes](remote-scene-integration.md) | One interactive composition, adaptive layout and shared state. W2 execution on two hosts needs separate package, isolation and lifecycle evidence |
| F5/I1/I2 | [Temporal intents](temporal-intents.md), [voice acceptance](voice-intent-attention-gap-review.md), [HA coverage](home-assistant-mesh-coverage.md) | Addressing, deduplication, repair, permitted observations and delivery receipts |
| P4/S3 | [Audio routes](routing/audio.md), [media fulfilment](media-fulfilment-plan.md), [format matrix](media-format-transform-matrix.md) | Per-path microphone and receiver results, including what actually reached the panel |
| D1/W1, P4 | [Capacity](routing/capacity.md), [thermal limits](routing/thermal.md), [privacy](privacy.md) | Operation-specific inference offers, placement and contention tests; W1 owns admission, leases and release |

Preserve the [project dependencies](project-plan.md#delivery-milestones), including
S1 before scoped S3 playback, F2/N1 for P3 and W1/F4 for W2. Start fixtures at
M0. Use M1 consent and recovery evidence before controlled live routes. Seek
M2 qualification per named endpoint, M3 for managed changes and leases, M4 for
additional models. A successful demo cannot promote an entire package.

## Implementation boundaries

* The graph represents the physical set once. Attach display, speaker, input,
  capture, playback and inference providers separately. A remote microphone,
  built-in array and nearby satellite have distinct identities and lifetimes.
  Room membership helps resolve “here”; it supplies no authority. Keep app
  instance, viewer, output audience, input focus and active route distinct.
* Start with the [browser renderer](../web/display/README.md) and existing
  Display protobuf. Select a declared `DisplayMethod` and supported actions:
  composed UI (tier 1), native widgets (2), typed data (3) or upstream pixels
  (0). Evaluate fallback against disclosure and input policy again. Keep
  platform keys, lifecycle and vendor launch handles inside the adapter.
* Keep application state and action checks at the owner. Route speech through
  the existing [conversation](../controller/voice_conversation.py) and
  [intent](../controller/voice_intent.py) paths. Reconcile controller changes
  against the active migration branch before adding any provider methods.
  Portable contract gaps go to [SDK adoption](project-plan.md#sdk-adoption-map)
  with a failing fixture, reviewed tag and downstream pin. Keep lab-only
  observations out of the wire format.

## Build order and acceptance

### Shared application and adapters

- [x] **A0 · R1/F1/D1/F4 — inventory and replay.** Check in synthetic profiles
  for a VIDAA remote, touch panel and audio-only satellite. For each operation
  record model/firmware, adapter revision, source, observation age, availability
  by foreground/background/standby, permission and evidence level. Replay
  reconnect, firmware change, duplicate discovery, removal and revoked access.
  A stale observation cannot activate a route. Distinguish unknown, unavailable,
  unsupported and denied. Redact local identifiers, account data and artwork.
- [ ] **A1 · P1/F5 — first PR after A0.** Build one interactive timer definition,
  fake clock, owner and action journal. Run two browser clients with remote
  and touch input. Exercise `DisplayDefinition`, `DataUpdate`, `ActionInvoke`
  and `InteractionEvent`; map one physical gesture to one action. Replay a
  duplicate, stale definition, lost acknowledgement and owner restart. Assert
  one extension, one expiry at most, no replay after cancellation. Check both
  rendered state and the owner journal. Make this a hardware-free CI test.
- [ ] **A2 · P1/P3/F2 — after A1.** Present the same definition on a Hisense
  65U7SAU and one named Android tablet or Linux touch panel. Record the second
  target's model, OS and runtime before claiming coverage. Test D-pad focus,
  OK/Back/Home, held keys, touch, text scaling, visible focus and accessible
  labels. Drop a patch, restart the controller and suspend one client. Recover
  a full definition and current state; require renewed input admission where
  expired. The other client keeps working. No queued offline commands.
- [ ] **A3 · D1/P3/I1 — after A2.** Add an allowlisted vendor app catalogue,
  local icon fallback and one launch/return action. Separate catalogue presence,
  installation, launch acknowledgement and observed foreground app. Test a
  removed app, broken image, network outage and stock Home escape. Separately
  bind one read-only HA entity, rename it and revoke access; clear stale or
  private content on both screens and on audience change. Keep HA actuation
  behind I1's reversible-scene gate.

### Voice and inference

- [ ] **A4 · F4/F5/P4 — fixtures after A0, live after A2 and capture consent.**
  Start with push-to-talk. Identify the actual source and echo reference for
  each speaker route. Show capture state, stop on release, mute, grant loss,
  focus loss or timeout, and verify no subsequent samples leave the source.
  Test silence, speech over playback, overlapping speakers, remote disconnect
  and muted hardware. Keep button input usable. No retained household audio.
- [ ] **A5 · F5/I2 — after A4.** Bind “extend it here” to a visible timer and
  one occurrence. With two terminals hearing the request, choose a permitted
  responder before dispatch; ask when ambiguous. Test two genuinely separate
  commands, “stop talking”, cancellation and “the other room” before and after
  dispatch. Reconcile unknown effects before retry. Change audience mid-turn;
  withhold private replies. Exercise quiet hours and expiry on the speaker
  fixture. Report duplicates, wrong effects, repair turns and time to stop.
- [ ] **A6 · D1/W1/P4 — independent after A0; A4 for real audio.** Benchmark a
  consented, labelled test corpus on a CPU reference and any supported appliance
  provider. Distinguish fixed event output, compatible model execution and
  general compute. Bind each offer to operation, input format, model/version
  if known, locality, lifetime and measured limits. A binary name, NPU or
  marketing feature alone establishes none of these. An inaccessible provider
  stays unavailable; exercise that branch with a simulator.

  Compare idle and concurrent playback: event precision/recall, false triggers
  per hour, p50/p95 latency, memory, dropped frames, thermal throttling and
  energy where measurable. Set budgets and corpus before each run. Reject
  incompatible models, expired leases and overloaded providers. For local-only
  input, verify zero audio egress even on failure; remote processing needs a
  separate grant. Release resources on stop and restart. A classified event
  is an observation; require independent policy for notification or action.
  Defer always-on listening until explicit opt-in, mute, deletion, standby
  power and false-trigger tests pass on that source.

### Playback and rollout

- [ ] **A7 · P4/S3 — receiver fixtures after A0, joined playback after A2 and
  parent gates.** Compare native Media, browser, HDMI receiver and approved
  server transform paths with the same authorised clips. Start with SDR,
  HDR10 and [Dolby Vision Profile 5](routing/dolby-vision-profile5-qualification.md).
  Run HDMI comparisons separately in the lab; only TV-local receivers count
  for the standalone TV result, including when a server transforms the stream.
  Record container, codec/profile, audio, subtitles, selected transformation,
  seek/resume, sync, actual receiver output and independent panel indication.
  Distinguish native DV, converted HDR10 and SDR. Stream labels and pixel
  comparison cannot close the existing HDR signalling gap. Reject an invalid
  route; offer a verified fallback without widening the audience.
- [ ] **A8 · R3/P1/P3 — per feature after its tests.** Run controller loss,
  network loss, standby/wake, cold boot, app return, update and rollback on
  each named device. With the Pi absent verify boot, remote, audio, app return,
  direct media access and all claimed voice paths. Then remove the controller
  and verify stock controls, inputs and independently hosted apps still work.
  Keep a standalone native app as the initial TV target. Gate native
  launcher replacement, overlays, game streaming and alternate renderers on
  separate [scene and input](remote-scene-integration.md) evidence. Repeat
  affected checks after firmware changes.

## Evidence to attach to each work package

Use one row per operation and route: `case | parent ID | runtime/SDK/provider
refs | model/firmware | audience/grant | preconditions | expected | observed
effect | recovery | evidence level | residual | next owner`. Include the
replay command or manual steps and sanitised trace. Use **draft → fixture →
isolated live → named target → release-qualified**. Record blocked tests and
unavailable measurements explicitly. Publish only the passing combinations;
a display can ship with microphone, inference or native playback disabled.
