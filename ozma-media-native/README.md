# ozma-media-native

Standalone native Rust terminal client for Ozma media. It is its own Cargo
`[workspace]` and depends on the shared intent reducer at
`../ozma-media-intent`.

## What it does

- Authenticated `browse`, `search`, `select`, and `tracks` against the existing
  `/api/v1/media/catalog/*`, `/api/v1/media/offers/*`, and
  `/api/v1/media/progress` endpoints.
- Real playback through `mpv` JSON IPC with a headless option
  (`--vo=null --ao=null`) for terminals/tests without a display.
- Destination handling: `local`, `default`, and `auto` are default labels;
  any other `--destination` must be an exact entry in mpv's
  `audio-device-list`. The client sets mpv's `audio-device` property, confirms
  the readback before opening a lease, re-confirms after playback starts, and
  rejects unknown/unconfirmable destinations before any lease or playback.
  During playback, an actual mpv output-device change or lost mpv IPC feedback
  invalidates the session and lease rather than silently retargeting audio.
- Exclusive service-owner playback lease integration:
  `POST /api/v1/media/playback/open` with a stable per-player `owner_id`,
  `encoder_id` (`direct` or the HLS session id), and `destination_id`.
  `POST /api/v1/media/playback/event` carries strictly increasing sequences
  from 1, 20-second heartbeats scheduled independently of control/observation
  events (only heartbeats renew the lease), and terminal
  `ended`/`failed`/`closed`/`lost` events. Lease expiry and heartbeat renewal
  are measured conservatively from request send time, and late or blocking
  responses cannot authorize an expired lease. Response generation/sequence
  receipts are verified. Lease loss or an unconfirmed transient close stops
  mpv immediately, refuses further controls, and neither claims a clean close
  nor writes a stale final progress snapshot. After a confirmed release, final
  progress is saved before the HLS session is deleted (including explicit stop
  and Drop teardown), and progress-save failures are surfaced to callers or
  recorded as session warnings.
- Shared `ozma-media-intent` reducer wrapper: bind uses strictly increasing
  generation with sequence 0 (one reducer per terminal player, reused across
  sessions); every other dispatch consumes the next sequence. Refused
  dispatches are errors.
- Active runtime I2 admission gate: every transport effect (including the
  initial mpv load, startup seek/resume, pause, seek, and resume) calls the
  shared `ozma_media_intent::admit_playback` over exact flat UTF-8 JSON built
  from the live binding, actual confirmed receipt sequence, healthy lease,
  mpv IPC/status feedback and confirmed output device. Initial ready/seq0
  permits play; playing/paused require a confirmed positive sequence. Stale or
  wrong feedback is refused before any mpv effect. Safety stop and teardown
  are never blocked by the gate, and mpv is launched with default key/media
  bindings disabled so direct player controls do not bypass admission.
- Direct and HLS playback (optional audio/subtitle stream selection for HLS).
  HLS creation sends `Prefer: respond-async`, retains legacy 200/201 session
  responses, and for 202 polls only the exact same-origin
  `/api/v1/media/hls-jobs/<id>` status path with bounded backoff/deadline and
  no duplicate submit. Controller progress persistence plus a private local fallback store scoped
  to the exact controller origin and authenticated viewer principal, and
  automatic resume from controller/provider/scoped-local progress.
- Exact edition selection: `--edition ID` passes the edition to
  `/offers/select` and rejects any response naming another work or edition;
  `play` also verifies the selected offer's edition before creating HLS or a
  lease.
- Track listing from `/api/v1/media/offers/{offer_id}/tracks`.

## Security properties

- The controller bearer token is read from `--token-file`, `--token-stdin`, or
  `OZMA_MEDIA_TOKEN` (never a `--token` argv value), kept in memory, redacted
  from `Debug`, and never written to state files or logs.
- The lease token is returned by `playback/open`, kept only in memory, redacted
  from `Debug`, and never placed in argv, logs, or state files.
- `mpv` receives media only through a loopback-only (`127.0.0.1`) capability
  proxy. The proxy injects the controller bearer server-side and forwards only
  `Range`/`If-Range`; player-supplied `Authorization`/`Cookie` headers are
  ignored. URLs are sent over the private IPC socket, not argv. Credential
  environment variables are stripped from the mpv child.
- Controller URLs reject embedded credentials, query/fragment, and path
  prefixes. Plaintext `http` is accepted only for loopback hosts (`localhost`,
  `127.0.0.0/8`, `::1`); every other origin must use `https`. HTTP redirects
  are never followed; environment proxies are ignored. HTTPS uses standard
  rustls/webpki verification and there is no insecure-TLS switch.
- Media URLs (`content_url`, `master_url`) must be relative or on the exact
  configured controller origin, and only `/api/v1/media/offers/...` or
  `/api/v1/media/hls/...` are proxyable. HLS playlists have controller-origin
  URLs rewritten to the loopback proxy.
- Local state (`owner-id`, `progress.json`) is created with `0700` directories
  and `0600` files.

## Build and test

```sh
cargo test --offline
```

Tests use only loopback controllers and locally generated synthetic clips/HLS
(FFmpeg) with headless real mpv; no live providers are contacted. In addition
to the fake-controller tests, `tests/real_controller.rs` launches the real
production Python controller through `tests/controller_fixture.py` (same
synthetic `ozma-local` scan, temporary SQLite index, named viewer login, and
loopback uvicorn setup as `scripts/qualify_media_intent.py`) and verifies the
actual native CLI binary for direct and HLS playback, pause/seek/resume/stop,
exact edition selection, and persisted progress across client restarts.
Requires `python3` with the controller dependencies, `mpv`, and `ffmpeg` on
`PATH`.

## Usage

```sh
# Credential file should be mode 600; OZMA_MEDIA_URL may also be used.
ozma-media-native --base-url http://127.0.0.1:7382 --token-file ~/.config/ozma/media.token repl

# One-shot catalog commands
ozma-media-native --base-url URL --token-file FILE browse --json
ozma-media-native --base-url URL --token-file FILE continue-watching --json
ozma-media-native --base-url URL --token-file FILE search "Arrival"
ozma-media-native --base-url URL --token-file FILE select movie:tmdb:329865
ozma-media-native --base-url URL --token-file FILE tracks OFFER_ID
```

`continue-watching` is a read-only one-shot command. It lists unfinished
editions and saved times for the current viewer without starting playback.

REPL commands: `browse`, `search`, `select`, `tracks`, `play <work_id>
[--hls] [--audio N] [--subtitle N] [--resume|--no-resume] [--start SECONDS]
[--destination ID]`, `pause`, `resume`, `seek <seconds>`, `stop`, `status`,
`wait <ms>`, `help`, `quit`. `play` resumes from persisted progress by default.

The controller token needs write scope for `play`, `pause`, `resume`, `seek`,
`stop`, progress saves, and playback lease events. For non-loopback
controllers use an `https://` base URL.

## Lease and intent mapping

- `playback/open`: `{offer_id, owner_id, encoder_id, destination_id}` →
  `{session_id, generation, lease_token}`; HTTP 409 conflict is reported and
  any HLS session created for the rejected attempt is closed.
- `playback/event`: `{session_id, generation, lease_token, sequence, event,
  position_ms}`; sequence starts at 1 and increments per dispatch. Heartbeats
  every 20s renew the 60s TTL; `ended`/`failed`/`closed` release cleanly and
  `lost` or any 4xx rejection marks the lease lost. Token is cleared from
  memory on release/loss.
- Intent ops: op1 bind (`generation+1`, sequence 0, reset per binding),
  op2 loss/unbind, 3 request play, 4 pause, 5 seek, 6 stop, 7 playing,
  8 paused, 9 seeked, 10 ended, 11 failed.
