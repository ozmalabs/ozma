# Home Assistant mesh coverage plan

**Product target:** Ozma and the SDK must cover all Home Assistant resources
and processes for the declared baseline. This is an explicit coverage and
workflow-parity commitment. Users can keep Home Assistant as an execution
provider where it is the best path, or move a workflow to qualified native
mesh execution. Report bridged and standalone coverage separately. No full
coverage or alpha support claim follows from this plan.

The [SDK Home Assistant profile](../../../sdk/spec/prose/profiles/home-assistant.md)
defines the shared semantics. Start from the upstream
[Core 2026.12.0 tag](https://github.com/home-assistant/core/releases/tag/2026.12.0),
commit `7574142344f54a1d052918c7ecb7c5172f2a7dcb`, reviewed 2026-12-06.
The non-truncated upstream commit tree contains **1,600 direct component
manifests** under `homeassistant/components/<domain>/manifest.json`. This
counts component manifests, including internal/platform components. It is
not a count of features, public integrations, or supported Ozma adapters.
The [generated source inventory](../../home-assistant-source-inventory.json) also
pins the frontend version required by Core (`20261125.4`), Supervisor
`2026.12.0`, the official apps repository, the documentation catalogue and
the Android and iOS companion releases.
It indexes component manifests, action descriptions, config flows and
blueprints, plus frontend source files, Supervisor API modules, official app
configs, catalogue pages and companion app manifests. Run
`python3 tools/home_assistant_inventory.py --check` from the runtime checkout
to verify the snapshot against its pins. The generator accepts `GH_TOKEN` if
GitHub's anonymous API limit is exhausted.
Literal catalogue slug differences are review inputs; they do not classify
integrations as missing or unsupported. Individual operations, mobile app
workflows and deployment-specific resources still need separate enumeration.

To reproduce the Core manifest baseline from an upstream checkout containing
the pinned commit:

```bash
git -C /path/to/home-assistant-core ls-tree -r --name-only \
  7574142344f54a1d052918c7ecb7c5172f2a7dcb -- homeassistant/components/ \
  | awk -F/ 'NF == 4 && $4 == "manifest.json" { print $3 }' | LC_ALL=C sort
```

## Coverage inventory

| Surface | What to enumerate and exercise |
|---|---|
| [Integration catalogue](https://www.home-assistant.io/integrations/) and pinned Core source | Every manifest domain; its entity platforms, discoverable/configurable entries, actions/events, options, diagnostics, dependencies, supported device or tenant variants, examples and qualifications. Reconcile the docs catalogue with source-only or internal components rather than silently dropping either. |
| [Entities and device registry](https://contributors.home-assistant.io/core/integrations/device-registry/), [REST](https://contributors.home-assistant.io/core/internals/rest-api/) and [WebSocket](https://contributors.home-assistant.io/core/internals/websocket-api/) | Registries, areas/floors/labels, target selectors, identity, state and availability, events, service actions and permissions. APIs have different authority and coverage; where an operation is missing, inventory the provider-side entry point or report the gap. |
| [Automations](https://www.home-assistant.io/docs/automation/), [scripts](https://www.home-assistant.io/docs/automation/building-blocks/), [scenes](https://www.home-assistant.io/docs/scene/) and [blueprints](https://www.home-assistant.io/docs/blueprint/) | All built-in trigger, condition and action families, scripts/scene semantics, templates, helpers, blueprint inputs, execution modes, traces, reload/restart and migrations. Include integrations that contribute their own operations. |
| [Dashboards](https://www.home-assistant.io/dashboards/), [voice](https://www.home-assistant.io/voice_control/) and companion apps | Built-in cards and views, rendering and interaction, Assist/pipelines, notification actions, device registration, presence and supported mobile inputs. Qualify background, offline and shared-display paths where applicable. |
| [Recorder](https://www.home-assistant.io/integrations/recorder/), [backup](https://www.home-assistant.io/integrations/backup/) and [installation](https://www.home-assistant.io/installation/) | Logbook, history/statistics, energy and long-term storage, backups and restore, discovery, onboarding, authentication, updates and supported deployment modes. Include Supervisor/app lifecycle where the selected installation supports it. |
| Custom integrations, cards, apps and project-specific YAML | An open ecosystem has no finite upstream list. Inventory everything actually installed in each declared deployment. Preserve native artifacts and delegate or execute them only where qualified; show per-item gaps, even if the base release inventory is complete. |

Maintain one record per scoped item or independently qualifiable operation:
`upstream_ref`, `kind`, `id`, `parent`, `operation`, `bindings`, `dependencies`,
`fidelity`, `disposition`, `evidence`, and `gap`. Count an item covered only
when its required operations are qualified. Count inventory completeness,
workflow coverage through any eligible route, and Home Assistant–independent
coverage separately. Include blocked, unsupported and unknown items in the
coverage denominator. Keep out-of-baseline entries visible in a separate
inventory rather than treating them as passed.

## First provider slice: entity observation

From the Ozma runtime checkout with controller dependencies installed, set
`OZMA_HA_TOKEN` to a Home Assistant credential and run:

```bash
python -m controller.home_assistant_observer \
  --origin https://home-assistant.example \
  --instance home --entity input_boolean.example --watch
```

Repeat `--entity` to choose additional exact entity IDs. The observer
requests a scoped initial snapshot and incremental changes over one Home
Assistant WebSocket subscription. It emits newline-delimited JSON containing
the configured instance, selected entity IDs, state and timestamps; it omits
attributes and context. It emits `disconnected` when observations become
stale, then a replacement snapshot on reconnect. It does not backfill missed
events. Omit `--watch` for a one-shot snapshot. A loopback URL may use HTTP;
other origins require HTTPS and redirects are refused.

This slice ends at the JSON stream. Mesh ingestion, registry identity and
renames, per-recipient controls, writes and workflow migration remain open.
An absent entity is not classified as unauthorized, nonexistent or renamed.

Add `--format sdk-draft` to emit the [SDK scoped observation draft](../../../sdk/spec/prose/profiles/home-assistant.md#scoped-entity-observation-draft-1)
as newline-delimited JSON. The default output is the legacy format. The CLI
binds `instance` and entity scope to local configuration, preserves the
reported provider version, and emits no registry identity. Each accepted
snapshot opens the next generation (starting at 1 per CLI process). A lost
connection invalidates only its established generation; failed startup or
reconnect attempts that never produced a snapshot emit no record and do not
consume a generation. A new snapshot replaces the old baseline. One-shot mode
emits only the snapshot and exits; consumers should treat EOF as loss of the
stream, and discard earlier stream state when attaching to a new CLI process.

To validate actual CLI output from the simulated provider against a checkout
containing the SDK draft schema, install `jsonschema` and `rfc3339-validator`
alongside the runtime test dependencies, then run from the runtime checkout:

```bash
OZMA_SDK_ROOT=/path/to/ozma-sdk python -m pytest -q \
  controller/tests/test_home_assistant_observer.py -k sdk_draft_cli
```

The stream is an ingress projection for a configured subscription. Its
instance value does not authenticate the provider or authorize a recipient.
Mesh ingestion, per-recipient authority, registry retrieval and rename
correlation still require a qualified runtime path.

Live evidence (2026-12-06): tested against Core `2026.12.0` in the Home
Assistant Container image, using two `input_boolean` helpers. Verified the
scoped snapshot, filtering of the unselected helper, omission of private
attributes, `unavailable` state, removal and reappearance, a severed
connection followed by a fresh snapshot, and rejection of an invalid token.
The test harness used the instance owner's credential to arrange the test
states. This did not verify permission denial for an individual entity or
qualify any Home Assistant write by Ozma.

## Build sequence

1. **Capture the upstream baseline and a real installation.** Produce a
   reproducible inventory from the pinned source and catalogue. Snapshot the
   deployed config and standard registries with scoped credentials, including
   installed custom resources. Diff additions, removals and semantic changes
   on each upstream baseline update.
2. **Qualify a live bridge.** Establish scoped discovery, snapshot plus live
   observation, safe reconnect and selected writes with readback. Exercise
   multiple instances, a rename, an offline entity and denied scopes. Use the
   Home Assistant adapter as a provider in the mesh, not a broad proxy token.
3. **Qualify workflows and move execution deliberately.** Reconcile templates,
   timers, scenes, group behaviour, scripts and supported state and event
   sources. Compare traces without running both writers; migrate an automation
   only after explicit ownership transfer. Include cancel, rollback, restart,
   missed events and unavailable providers in acceptance.
4. **Close coverage across all surfaces.** Build adapter and native fixtures
   from inventory gaps. Extend through UI, voice, notification, history,
   administration and installation cases, including recovery. Track a named
   owner and evidence per gap before accepting the baseline. An ESPHome entity
   adapter and Home Assistant dashboard imports are useful starting points;
   neither establishes a general live Home Assistant bridge today.

## First workflow milestone: Ozma microphone or satellite → Home Assistant

Use an Ozma-native microphone or satellite and the user's existing Home
Assistant installation. Ozma captures speech, transcribes it, resolves the
intent, applies policy, and speaks the result. Home Assistant executes selected
actions and scripts and remains the authority for its entities. The first
milestone uses standard Home Assistant APIs; it requires no Assist pipeline,
custom integration, automation migration, or audio/transcript transfer to Home
Assistant.

```text
Ozma mic/satellite → Ozma speech-to-text → deterministic matcher / inference
                   → typed intent → target resolution + policy
                   → Home Assistant action or script → state readback → Ozma speech
```

Use push-to-talk first to qualify the whole workflow before adding wake words.
The terminal uses ALSA capture, the existing local NeMo service, and Wyoming
Piper. It uses a short utterance boundary without the meeting transcription
retention or cloud fallback. Bind future enrolled inputs to an allowed location
and scope. Device identity does not prove who spoke.

Resolve configured phrases and aliases deterministically. If there is no
match, inference may propose a typed intent with slots from the enabled
catalogue. Both routes use the same deterministic slot, target, and policy
checks. Inference cannot call Home Assistant directly, invent a service or
entity ID, or override a denial. Ask a clarifying question if the target or
meaning is ambiguous; apply any required confirmation to the resolved action
before dispatch.

Start with one Home Assistant instance, one named light, and one existing
user-selected script. “Is the desk lamp on?” reads the bound entity; “Turn on
the desk lamp” calls `light.turn_on` and checks the resulting state. A paraphrase
such as “I could use some light at my desk” exercises inference against the same
configured intent. “Start focus lighting” invokes a pre-bound Home Assistant
script with a declared state check. Ozma owns the voice workflow; Home Assistant
continues to own and run the script. Pin the provider instance and allowed
operations and targets in Ozma. Use a dedicated Home Assistant credential with
the least available privileges; document any wider provider authority and
enforce the narrower binding at Ozma's dispatch boundary.

| Deliverable | Acceptance |
|---|---|
| Native capture and spoken response | Run the commands from an enrolled Ozma microphone or satellite and hear the result at the configured Ozma output. Record device, language, and speech providers. Text fixtures qualify intent handling but do not qualify voice. |
| Deterministic and inferred intent resolution | Show a configured phrase and an inference-only paraphrase resolving to the same operation and target. Exercise inference unavailable, ambiguous or unbound targets, and a denied request. Explicit phrases still work without inference. No provider write occurs while resolving or clarifying. |
| Scoped provider calls and readback | On the selected Core release, read the lamp, set its state, and run the existing script. Check the configured state independently and distinguish provider acceptance from observed state. Test unavailable state, revoked access, and a reply lost after dispatch. Deduplicate at Ozma when a caller can retry the same invocation; reconcile using readback where meaningful and never replay an uncertain script invocation automatically. |

### Execution stages

| Stage | Work and exit criteria |
|---|---|
| 1. Native speech | Add a push-to-talk terminal and a recorded WAV input for repeatable qualification. On `queen`, use the NeMo Nemotron ASR and Wyoming Piper services documented in `~/code/setup/services/`. Generate and inspect a reply WAV before testing a microphone and speaker. |
| 2. Intent resolution | Match exact configured phrases first; test an unmatched paraphrase using the local Qwen4 action endpoint. Both paths select only a configured binding. Exercise ambiguous input and inference failure without sending a provider action. |
| 3. Provider operations | Bind one entity read, one light-on action and one script with an explicit readback target. Use an isolated Home Assistant Core fixture for test writes. Qualify lost-reply and revocation behavior without changing household devices. |
| 4. Stitched acceptance | Run recorded utterances through the same Ozma entry point used by a microphone. Check independent Home Assistant state and the actual Piper responses. Qualify live microphone/speaker and separately enrolled satellites on available hardware; report each separately. |

### Running the terminal workflow

Run from the Ozma checkout with controller dependencies installed. Install
`arecord` and `aplay` for physical capture/playback. The terminal runs one
utterance per invocation; its local operator and configuration define the
allowed voice scope. Do not expose it as an unauthenticated shared-microphone
service. Use `OZMA_HA_TOKEN` for the Home Assistant credential and, if needed,
`OZMA_VOICE_INFERENCE_KEY` for the inference credential. The config contains
only endpoints, audio device names and allowlisted workflow bindings. Example
for the local services on `queen` (replace entity IDs with your test entities):

```json
{
  "home_assistant_origin": "http://127.0.0.1:8123",
  "nemo_origin": "http://127.0.0.1:18030",
  "piper_voice": "en_US-libritts_r-medium",
  "inference_origin": "http://127.0.0.1:18021/v1",
  "inference_model": "qwen4-35b-a3b",
  "bindings": {
    "lamp-state": {"operation": "read_state", "entity_id": "light.desk_lamp", "phrases": ["Is the desk lamp on?"]},
    "lamp-on": {"operation": "light.turn_on", "entity_id": "light.desk_lamp", "phrases": ["Turn on the desk lamp"]},
    "focus": {"operation": "script.turn_on", "entity_id": "script.focus_lighting", "verify_entity_id": "input_boolean.focus_lighting", "verify_state": "on", "phrases": ["Start focus lighting"]}
  }
}
```

```bash
python -m controller.voice_terminal --config voice.json
python -m controller.voice_terminal --config voice.json --wav utterance.wav --reply-wav reply.wav
```

The recorded input must be 16 kHz mono 16-bit PCM WAV, at most 12 seconds.
Omit `inference_origin` and `inference_model` for exact phrases only. A lost
reply is reconciled through state where possible; the terminal does not retry
writes. A new utterance starts a new invocation. Persistent cross-session
deduplication, ambient wake words, and enrolled remote satellites are later
runtime work.

Live evidence (2026-12-10, `queen`): Piper-generated input WAVs went through
NeMo Nemotron ASR and the terminal entry point against an isolated Home
Assistant Container instance (`2026.11.2`). Independently checked the software
light read and write and the existing test script's readback. Piper produced a
response WAV for each turn, including an unbound phrase and a rejected
credential. The live Qwen coding gateway separately classified synthetic inputs
as match, no-match and clarification. The stitched paraphrase through the
dedicated action gateway remains unqualified: the Qwen services stopped and
the action port refused connections. The terminal reported the resolution
failure and the isolated light stayed off. No physical microphone or speaker
was exercised. The local setup repository identifies the CachyOS desktop with
a Rubix22 and the lounge
Pi 5 with a ReSpeaker HAT as distinct hardware qualification targets. Test the
desktop microphone and speaker first; qualify enrollment, room context, and
playback on the Pi separately.

The entity observer above provides read-only state evidence; it is not voice
ingress or a write adapter. The reverse direction
([Home Assistant Assist → Ozma](../../../sdk/spec/prose/profiles/home-assistant.md#optional-home-assistant-assist-ingress))
is a separate compatibility path.

### Jellyfin playback on an Ozma virtual display

The same voice terminal accepts “Play *movie title* on the virtual display.”
The deterministic path extracts only the title, searches Jellyfin's movie
library, and selects an exact normalized match. If multiple movies share the
title, add the release year. The command always uses the single display in its
configuration. With the local inference endpoint enabled, a description with
no exact title match can be resolved from up to ten Jellyfin candidates using
titles, release years, summaries, tags, and genres. Qwen can select only a
returned candidate; neither the utterance nor inference supplies a stream URL
or chooses a different display. If the library search does not surface the
movie, ask for its title.

Install Xvfb, xauth, and mpv. Start the private, video-only display receiver
in its own terminal or service and keep it running while playing:

```bash
python -m controller.voice_display --directory "$XDG_RUNTIME_DIR/ozma-movies"
```

Add this to the voice terminal's JSON config (use the actual absolute socket
path printed on startup). Home Assistant configuration is optional for this
workflow. Supply `OZMA_JELLYFIN_API_KEY` in the environment; use a dedicated
Jellyfin user credential and its `user_id` if library access should be scoped
to that user.

```json
{
  "nemo_origin": "http://127.0.0.1:18030",
  "jellyfin": {
    "origin": "http://127.0.0.1:8096",
    "display_socket": "/run/user/1000/ozma-movies/mpv.sock"
  }
}
```

Keep the receiver directory private: access to its mpv socket grants control
of playback. The Xvfb display uses an Xauthority cookie and does not listen on
TCP. Read the display number from the `display` file and use the adjacent
`Xauthority` file when attaching a local capture or viewer. Autostart, audio
routing, and display streaming to another Ozma client are not part of this
receiver.

Live evidence on `queen`: a recorded utterance for “Play The Secret Life of Bees
on the virtual display” went through real NeMo, Jellyfin `12.0.0`, mpv and
Piper. mpv decoded 1920×1080 video, advanced the playback clock, and drew into
its fullscreen window on the 1280×720 Xvfb display. This used recorded speech
input and a saved Piper reply.
With `inference_origin` set to the dedicated Qwen4 action gateway, “Play the
Firefly movie on the virtual display” selected and played *Serenity* (2005)
from Jellyfin search results without a title alias.

#### Request a missing movie through Seerr

Add `"seerr": {"origin": "http://127.0.0.1:5055", "user_id": 2}` alongside
`jellyfin`, replacing the example ID with the Seerr user who will own requests.
Supply the credential as `OZMA_SEERR_API_KEY`. Run the voice terminal
interactively: live microphone mode accepts a separate spoken “yes”; with
`--wav`, answer at the keyboard. A movie request is never submitted on the
initial voice turn. Existing requests can be watched without submitting a
duplicate. Seerr decides whether approval is needed and handles downloads.

Say “Play Local Hero on the virtual display.” On a Jellyfin miss, Ozma finds an
exact Seerr title, gives the year, and asks whether to request it. If multiple
movies share the title, say the release year. After an explicit “yes,” Ozma
watches for the movie's TMDB ID in Jellyfin, announces that it is available,
and asks before playing it. Say “Play Local Hero on the virtual display **when
available**” to opt in to playback as soon as the watcher sees it; the initial
download still requires confirmation.

With foreground-only configuration, closing the terminal stops watching
without canceling the Seerr request. To recover watches, configure a private
`pending_movies` database and start the terminal with `--resume-watches`.
The default poll interval is 30 seconds and the watcher times
out after 24 hours (`seerr.poll_seconds`, `seerr.watch_seconds`). Watching
tracks library availability, not download percentage. On `queen`, live NeMo,
Jellyfin and Seerr `3.5.1` verified the *Local Hero* (1983) offer and decline;
the confirmed request and availability transitions are exercised by tests.

The foreground [effect graph](../../../controller/workflow_effects.py) composes
generic `confirm`, `invoke`, `wait`, `notify`, and `finish` nodes. Seerr
binds the request operation, Jellyfin binds the availability check, and the
voice terminal binds the notification and confirmation surface. A `notify`
node can follow any condition or operation and can carry a fixed message or
the last operation's result. The same graph executor can notify when another
provider's condition becomes true, without any media dependencies. The optional
`workflow_journal` records updates; `pending_movies` stores recovery state.
The SDK defines [the shared `notify` effect for timers, alarms and provider
events](../../../sdk/spec/prose/core/attention.md#the-notify-graph-effect).

#### Watching now: intent and status policy

“Play this movie” requests **now** under the SDK's [general timing classification](../../../sdk/spec/prose/core/temporal-intent.md#classifying-timing-across-domains).
The starting policy classifies fulfillment by 10 minutes as **now**, after
10 through 30 minutes as **a bit later**, and after 30 minutes as **a different
time**. Measure from the original admitted play request, applying any explicit
timing, user preferences, or mesh defaults. Play immediately if possible. A
movie explicitly requested “when available” can use a separately approved
continuation.

| Evidence or milestone | Example status |
|---|---|
| Confirmed source search with no eligible result and an outstanding request | “I couldn't find a source for *Local Hero* right now. Your request is still queued; I'll let you know if it becomes available.” |
| A download is active, with a fresh estimate outside the preferred window | “The download has started. It may take another 20–25 minutes, plus time for Jellyfin to add it. Want to watch something else while it downloads?” |
| Request accepted, but source or ETA unknown | “The request is in. I don't have a reliable time for when it'll be ready.” |
| The latest useful time passes | “*Local Hero* wasn't ready in time. The request is still outstanding.” Only say that last part if the provider confirms it. |
| Provider definitively rejects or ends the request | State that it failed and whether any request remains. A provider timeout does not establish failure or cancellation. |

Set `seerr.radarr_origin` and `OZMA_RADARR_API_KEY` for Radarr queue estimates
and blockers alongside Jellyfin availability. A missing queue entry does not
establish that Radarr searched for sources and found none. A queue entry is
not proof that the movie will import successfully; don't present download ETA
as a playable ETA. Keep the immediate viewing deadline separate from the
download request and any watcher expiry. After the viewing window, offer
playback on readiness unless a still-valid explicit continuation authorizes
autoplay. Exercise no source, no estimate, an ETA crossing the window, an
expired viewing intent with an outstanding request, a permanent rejection,
and late readiness. Suppress repeated status updates with no material change.

**Research basis.** [Krishnan and Sitaraman, 2013](https://people.cs.umass.edu/~ramesh/Site/PUBLICATIONS_files/imc208-krishnan.pdf)
found viewer abandonment rose with video startup delays measured in seconds;
that is evidence for immediate playback expectations, not for how long someone
will wait for media acquisition. [Nielsen's response-time guidance](https://www.nngroup.com/articles/response-times-3-important-limits/)
supports giving feedback during longer interactive operations rather than
holding the conversation open silently.
[Hui and Tse, 1996](https://doi.org/10.1177/002224299606000206) found that
the usefulness of waiting-duration and queue information varied with wait
length. This supports reporting decision-relevant status and useful estimates
instead of a fixed stream of progress messages. For the shared defaults and
cross-activity calibration, see the SDK policy above.

### Frigate: last person detected

An Ozma terminal can ask Frigate for the latest retained person detection on a
configured camera. Add a `frigate` binding to the [voice terminal configuration](#running-the-terminal-workflow):

```json
{
  "nemo_origin": "http://127.0.0.1:18030",
  "frigate": {
    "origin": "http://127.0.0.1:5000",
    "timezone": "Australia/Melbourne",
    "queries": [{
      "camera": "door",
      "location": "on the door camera",
      "phrases": ["When was the last time someone was at the door?"]
    }]
  }
}
```

Use Frigate's unauthenticated endpoint only over loopback. For an authenticated
HTTPS origin, pass the bearer credential via `OZMA_FRIGATE_TOKEN`. Keep these
bindings on terminals authorized to disclose camera activity. The read-only
query returns the newest event's start time, without footage or identities.
An optional `zone` narrows the results by event membership; the timestamp
remains the start of the camera event, not a zone-entry timestamp. The `door`
camera on `queen` has no configured zone.

For live viewing, add `display_socket` to the Frigate binding and configure a
`views` entry with `{"name":"front door","camera":"door","phrases":["Show the front door on the virtual display"]}`.
Ozma uses metadata before opening camera streams: go2rtc's advertised video
track details, Frigate's detector dimensions for the matching detect input,
and optional `stream_metadata` declarations on the view (keyed by stream
name, with `codec`, `width`, `height`, and optional `bitrate`). For example,
`"stream_metadata": {"door": {"codec":"hevc", "width":2560, "height":1440}}`.
If metadata needed for selection is missing, `probe_missing_metadata` in the
Frigate configuration allows `ffprobe` as a fallback (default `true`); set
it to `false` to only use known metadata. On `queen`, go2rtc advertises HEVC
but does not advertise the main door stream's dimensions, so declare them to
select that stream without probing. Ozma uses the same selection policy as Jellyfin movie playback,
where version metadata comes from `PlaybackInfo`. Ozma checks the local mpv
decoder list, then prefers the smallest sufficient source for the requested
height. If no eligible version meets that height, it can use a lower one and
say so. If playback cannot be confirmed, it tries the next eligible version.
Set `video_height` (default 720), `video_codec`, and `video_max_bitrate` (bits
per second) at the top level of the voice config. A codec or bitrate cap is
a constraint; a source with unknown bitrate cannot satisfy a cap. This path selects existing representations;
it does not currently request a new transcode from Jellyfin or Frigate.
Use `stream` in place of `camera` only to pin a specific restream. The local
RTSP origin defaults to `rtsp://127.0.0.1:8554`; spoken input cannot supply a URL.
Use a private display authorized for camera viewing. The command replaces any
current playback on that display and confirms after mpv reports video output.
On `queen`, the spoken command was verified with the main `door` feed
(2560×1440 source).

## Build sequence

1. **Capture the upstream baseline and a real installation.** Produce a
   reproducible inventory from the pinned source and catalogue. Snapshot the
   deployed config and standard registries with scoped credentials, including
   installed custom resources. Diff additions, removals and semantic changes
   on each upstream baseline update.
2. **Deliver the first Ozma-native voice workflow.** Qualify the Ozma mic,
   deterministic and inference paths, and the minimum Home Assistant provider
   bindings above on a real installation. Complete inventory coverage is not a
   prerequisite.
3. **Qualify the Home Assistant provider bridge.** Establish scoped discovery,
   snapshot plus live observation, safe reconnect and selected writes with
   readback. Exercise multiple instances, a rename, an offline entity and denied
   scopes. Use the Home Assistant adapter as a provider in the mesh, not a broad
   proxy token.
   For Ozma workflows that must invoke Home Assistant, qualify explicit action
   or structured intent bindings per operation.
4. **Qualify workflows and move execution deliberately.** Reconcile templates,
   timers, scenes, group behaviour, scripts and supported state and event
   sources. Compare traces without running both writers; migrate an automation
   only after explicit ownership transfer. Include cancel, rollback, restart,
   missed events and unavailable providers in acceptance.
5. **Close coverage across all surfaces.** Build adapter and native fixtures
   from inventory gaps. Extend through UI, additional voice paths, notification,
   history, administration and installation cases, including recovery. Track a
   named owner and evidence per gap before accepting the baseline. An ESPHome
   entity adapter and Home Assistant dashboard imports are useful starting
   points; neither establishes a general live Home Assistant bridge today.
