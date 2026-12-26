# ozma-media-desktop

Native graphical presentation (M4) for Ozma media. It is a Python 3 / Tk
desktop surface over the **existing Rust `ozma-media-native` CLI**, which
remains the only playback owner (lease, mpv, intent reducer, progress). This
directory adds no playback backend and does not modify the native crate or the
shared `ozma-media-intent` spec.

```
ozma-media-desktop/
  ozma_media_desktop/
    declarations.py   # loads/validates ../ozma-media-intent/spec declarations
    widget_ir.py      # Widget IR v1 projection + validation against Ozma schema
    native_process.py # worker-thread subprocess owner (one-shot catalog + REPL)
    login.py          # getpass login helper -> new private 0600 token file
    app.py            # Tk presentation, track pickers, reconnect, keyboard navigation, observed status
    cli.py            # python3 -m ozma_media_desktop entry point
  tests/
    fake_native.py        # temporary fake CLI used by GUI tests
    fake_controller.py    # loopback fake controller used by the actual-CLI test
    test_declarations.py  # real spec joins, fail-closed mutations, Widget IR
    test_login.py         # login helper/TLS/redirect/token-file security
    test_native_process.py
    test_gui_xvfb.py      # Tk end-to-end tests under Xvfb (direct + HLS)
    test_picker_recovery.py  # display-free Tcl selection and Stop regressions
    test_actual_cli.py    # release native CLI + headless mpv + loopback fake
    test_packaged_service.py # real Tk + release CLI + packaged service + HLS
```

## Requirements

- Python 3.10+ with Tk (`tkinter`, Tk 8.6 here) and the `jsonschema` package
  (used to validate the Widget IR projection against the repository schema).
- The existing native binary. Resolution order is `--native-bin`,
  `OZMA_MEDIA_NATIVE_BIN`, `PATH`, the sibling release build
  `../ozma-media-native/target/release/ozma-media-native` (produced by
  `make media-client`), then the sibling debug build. No new playback backend
  is added.
- `mpv` for real playback (`ffmpeg`/`ffprobe` only for tests and demo media).

## Run

From this directory (`ozma-integration-20261218/ozma-media-desktop`):

```sh
chmod 600 ~/.config/ozma/media.token
python3 -m ozma_media_desktop \
  --base-url http://127.0.0.1:7382 \
  --token-file ~/.config/ozma/media.token \
  [--destination local] [--state-dir ~/.local/state/ozma-media] [--headless]
```

Create a token file without printing the password or token:

```sh
# Prompts for the password with getpass; writes a NEW mode-0600 token file and
# refuses to overwrite an existing file. Never accepts a token/password value.
python3 -m ozma_media_desktop --login \
  --base-url http://127.0.0.1:17480 --username media-owner \
  --token-out ~/.config/ozma/media.token

# Then launch using that new token file
python3 -m ozma_media_desktop \
  --base-url http://127.0.0.1:17480 --token-file ~/.config/ozma/media.token
```

Other invocations:

```sh
# Validate declarations, Widget IR and optional config; prints JSON summary
python3 -m ozma_media_desktop --check \
  [--base-url http://127.0.0.1:7382 --token-file ~/.config/ozma/media.token]

# Validate and emit the projected Widget IR export (stdout with "-")
python3 -m ozma_media_desktop --dump-widget-ir /tmp/ozma-media-widget-ir.json

# Use a specific spec directory / schema copy
python3 -m ozma_media_desktop --spec-dir ../ozma-media-intent/spec \
  --widget-schema ../sdk/spec/schemas/display/ir-v1.schema.json ...
```

`--native-bin`, `--state-dir`, `--destination`, `--mpv`, `--headless` are
forwarded explicitly to the native CLI. `--headless` asks the native owner for
mpv null video/audio outputs (used by the tests and headless setups).

## Authentication and secret handling

- The bearer credential is read by `ozma-media-native` from a **private token
  file** passed with `--token-file`. This UI only checks the file's metadata:
  regular file, owned by the current user, mode with no group/other bits
  (e.g. `0600`), non-empty. It refuses to start otherwise and never reads the
  token contents itself.
- No token value is accepted as an argument or environment variable by this
  app. `OZMA_MEDIA_TOKEN`, `OZMA_MEDIA_TOKEN_FILE`, `OZMA_MEDIA_URL`,
  `OZMA_MEDIA_STATE_DIR`, `OZMA_MEDIA_DESTINATION`, `OZMA_MEDIA_HEADLESS` and
  `OZMA_MPV` are stripped from the child environment; every setting is passed
  explicitly so the token file is the only authority. The token file path
  appears in child argv, never its contents.
- The GUI writes **no persistent UI state and no secrets**. The only files
  created are the native CLI's own `owner-id` / `progress.json` under its
  state directory (native `0700`/`0600` rules) when the native CLI runs.
- Base URLs must be `http`/`https` origins without credentials, query,
  fragment or path prefix; plaintext `http` is allowed only for explicit
  loopback hosts (`localhost`, `127.0.0.0/8`, `::1`), other origins require
  verified HTTPS. Redirects/TLS/proxy security also remain enforced by the
  native client.
- The login helper (`ozma_media_desktop/login.py`, `--login`) prompts for the
  password with `getpass.getpass`, sends `POST /api/v1/auth/token` directly
  over `http.client` (no redirect following, no environment proxy, standard
  verified TLS context for HTTPS, loopback-only plaintext HTTP) and creates
  the token file with `O_EXCL` + `O_NOFOLLOW` and mode `0600` after a
  pre-check. Existing files, directories and symlinks are refused; a failed
  write removes only the newly created file. It prints only the destination
  path, username and origin (never password or token) and never accepts a
  password/token as an argument.
- The controller origin is shown; tokens, lease tokens and lease session
  secrets are never placed in widget text, event payloads or logs. The tests
  scan argv, child environment, logs, UI state and temp files for the token.

## Declarations drive the transport controls

At startup `declarations.py` reads and validates the real documents:

- `../ozma-media-intent/spec/media-application-ir.json`
- `../ozma-media-intent/spec/media-interface-intent.json`

Validation rejects duplicate JSON keys, schema/profile/application revision
mismatches, missing or renamed stable task IDs, ambiguous interface tasks or
controls, and mismatched permission, confirmation, `updates`, phase, mode,
role, activation, cadence, argument metadata or feedback contract
(`media-playback-owner`, confirmed, 5000 ms, monotonic). The five transport
controls are generated from these bindings; their display order, labels and
keyboard shortcuts are presentation metadata keyed by stable task id:

| stable task id | declared control | interface task | activation | declared args | reducer bound | shortcut |
|---|---|---|---|---|---|---|
| `media.play` | `control.play` | `task.play` | discrete | `offer_id`, `position_ms` | yes (op 3) | Alt+1 |
| `media.pause` | `control.pause` | `task.pause` | discrete | — | yes (op 4) | Alt+2 |
| `media.resume` | `control.resume` | `task.resume` | discrete | `offer_id`, `position_ms` | **no** (host task) | Alt+3 |
| `media.seek` | `control.seek` | `task.seek` | absolute | `position_ms` | yes (op 5) | Alt+4 |
| `media.stop` | `control.stop` | `task.stop` | discrete | — | yes (op 6) | Alt+5 |

`media.resume` is declared in the shared spec but intentionally not aliased in
the Rust reducer; the desktop dispatches it to the native REPL `resume`
command. The catalog/detail tasks (`media.library`, `media.browse`,
`media.search`, `media.details`, `media.track.select`) are validated and
projected too; `media.browse`, `media.search` and `media.details` drive the
host catalog flow. Mutating the declarations (for example a valid revision
bump) changes the projected source hash and revision; breaking the contract
fails closed before any window is created.

### Mapping to the native CLI

- Catalog/tracks: one-shot `ozma-media-native ... --json browse`, `--json continue-watching`,
  `--json search <query> --mode substring`,
  `--json select <work_id> --edition <edition_id>`, and
  `--json tracks <offer_id>`. Tracks queries run concurrently on their own
  worker so a slow stale query never blocks a newer exact-edition selection;
  the GUI validates request id, exact selected offer/work/edition, and the
  response `offer_id` before populating the audio/subtitle pickers.
- Playback: one long-lived `ozma-media-native ... --json repl` child. Commands
  sent on stdin are `play <work_id> --edition <edition_id>` (plus `--hls`,
  `--audio N`, `--subtitle N` when HLS is enabled with indices, and
  `--no-resume` when "Start from beginning" is checked), `pause`, `resume`,
  `seek <seconds>`, `stop`, `status`, and `stop` + `quit` on close.
- The UI parses the owner's printed status (`state`, `position_ms`/`duration_ms`,
  `media`, `transport`, `lease`, `intent`, `warning`, `error`) into an observed
  status model. The parser tolerates added fields such as `audio_device=` and
  values containing spaces. Position/state displayed is always the last
  observed owner status; a pending request is shown separately and is never
  treated as confirmation. Terminal observations settle pending requests.

## Widget IR projection and limits

`widget_ir.py` projects all ten declared controls and the declared
`content.playback-status` entity (11 widgets) into **Ozma Widget IR v1**
documents and validates every document against
`../sdk/spec/schemas/display/ir-v1.schema.json` (title "Ozma Widget IR v1")
using `jsonschema` (`Draft202012Validator`) plus semantic checks (unique
widget ids, unique action keys). Startup and `--check` / `--dump-widget-ir`
fail closed if validation fails.

Each control projection has `id`, `kind: "custom"`, `binding.metric` (a
synthetic command-intent metric under `org.ozma.media.command.*`), `actions[]`
whose `key` is the **stable declared task id** (e.g. `media.play`),
`permissions` from the declared task, declared argument metadata in
`actions[0].params`, accessibility label/description/role/shortcut, layout
zone, and a synthesized `source` (`format`, `version`, `source_hash` = SHA-256
of the loaded declaration texts, `parsed` ids). The status projection is
`kind: "status"`, role `transport-status`, source `media-playback-owner`,
binding metric `org.ozma.media.playback.state`. Full declared binding details
(task/interface/control ids, feedback object, activation, cadence,
confirmation, `reducer_bound`, shortcut and Tk binding) are preserved under
`extensions["org.ozma.media.desktop/1"]`.

**Projection limits** (also exported in the document's `projection_limits`):

- Widget IR v1 has no interactive button, text input, list or slider kind;
  declared controls are projected as `kind: "custom"` with `actions[].key`
  carrying the stable task id, not as rendered native widgets.
- `DataBinding` requires a `metric` and describes observed data dependencies;
  controls have no telemetry metric, so `binding.metric` is a synthetic
  command-intent metric and action params carry declared argument metadata
  rather than executable bindings.
- Widget IR does not define command dispatch, confirmation/deadline
  enforcement, pending versus observed state, focus order or keyboard
  activation; the desktop host and the Rust playback owner enforce those.
- Argument schema is projected from declarations; the desktop validates and
  converts user input (for example position in seconds/`mm:ss` to milliseconds)
  before sending REPL commands to `ozma-media-native`.
- `SourceDocument` is synthesized from the loaded declarations because
  controls have no native widget source document.
- `media.resume` is host-owned (`reducer_bound=false`); the desktop dispatches
  it to the native `resume` command.
- `playback-status` is declared with `value_knowledge: "unknown"`; the desktop
  only displays observed owner status and never treats a pending request as
  confirmation.
- HLS/audio/subtitle playback options (`Use HLS`, audio/subtitle pickers
  populated asynchronously from native `tracks <offer_id> --json`) are host
  presentation inputs forwarded to the native `play` command as `--hls` /
  `--audio N` / `--subtitle N` with burn-in support validated per selected
  track; they are not declared arguments in the shared media interface spec
  and are not part of the projected action argument schema.
- Schema validation proves structural conformance of each projection document
  only; it does not certify the Tk renderer, accessible semantics, or
  physical audio/video output.

## UI behavior and keyboard access

- **Library / search / exact edition**: "Browse library" (`media.browse`) and
  "Search" (`media.search`) fill a keyboard-navigable result list. Results show
  title, year, type, work id and edition id. Selecting a result fills Work ID
  and Exact edition ID. For repeated titles, edition and source appear first.
  Long edition IDs are shortened in the list; the editable field retains the
  full value. Editing either ID clears a conflicting row highlight.
  "Select exact edition" (`media.details`, Alt+E or Enter
  in the list) runs a one-shot exact-edition select and rejects any response
  whose `work_id`/`edition_id` differs from the request. Play always sends the
  exact work and edition to the native owner (`--edition`), which re-selects
  and verifies that exact edition.
- **Continue Watching**: Tab to the button beside Browse library and press Space
  to load the signed-in viewer's unfinished titles and saved times. Press it
  again to refresh. Choose a row and press Enter to resolve the exact edition,
  then Play to resume. Play checks current progress through the native owner;
  the row shows the last fetched time. Check Start from beginning to override.
  Rebuild the native client alongside Tk for this one-shot command.
- **Changing results**: a successful Browse, Search or Continue Watching replaces
  the list and clears the previous Play target and track choices, even when the
  new list is empty. Choose a row or enter both exact IDs to play. Failed list
  requests leave the previous list and target intact. During an exact-edition
  lookup Play waits for the result; after failure retry the selection or choose
  another edition. Pause, Resume, Seek and Stop still control the current player.
- **Transport**: generated buttons Play, Pause, Resume, Seek, Stop. Play uses
  native resume-from-progress unless "Start from beginning" is checked
  (`--no-resume`). Pause requires observed playing; Resume requires observed
  paused; Seek requires observed playing or paused; Stop is always adjacent to
  the observed status and directly reachable while connected. Seek accepts
  seconds (`42`, `12.5`) or clock formats (`1:30`, `01:02:03.5`) and sends
  `seek <seconds>`; Alt+Left / Alt+Right seek ±10 seconds (clamped to duration
  when known).
- **HLS option and graphical track picker**: after a successful exact-edition
  select, the GUI asynchronously runs the existing native
  `tracks <offer_id> --json` and populates the graphical `Audio track (HLS)`
  and `Subtitle burn-in` combobox pickers with language, channel layout,
  codec, default/forced/SDH flags, and burn-in support. A tracks result is
  applied only if its request id and offer/work/edition still match the
  selected exact offer; stale results are discarded, and changing the
  work/edition, offer, or selection clears the old tracks and both selected
  stream indices so no stale index can be sent. Unsupported subtitle burn-in
  tracks are visible with their `hls_burn_in_reason` but selecting or typing
  them is rejected before any owner command. Check "Use HLS" (or `Alt+H`)
  to add `--hls` to the native `play` command; the
  pickers are enabled with HLS. Selected indices are validated against the
  loaded tracks for the current exact offer and forwarded as `--audio N` /
  `--subtitle N`. With HLS off the pickers are disabled and retained text is
  not sent. Observed status shows the HLS `encoder_id` and `hls_session_id`.
  `Refresh tracks` (`Alt+T`) or `Refresh` (`Alt+R`) explicitly re-runs tracks
  for the current offer while preserving a valid selection. Choosing Default
  audio or Off while the refresh is pending overrides that track's previous
  choice. Refresh never replays playback. Stop keeps the current edition and
  picker choices in this window. A new selection or desktop restart clears
  the track choices; Continue Watching restores position only. For alternate
  audio or burned-in subtitles, enable HLS and choose the tracks before Play.
- **Observed status**: large state label (`Idle`, `Playing`, `Paused`,
  `Stopped (closed)`, `Disconnected`, …), observed position/duration text and
  progress bar, and detail lines for intent reducer state/generation/sequence,
  lease state/server state, observed offer/work/edition, transport
  encoder/destination, pending (unconfirmed) request, owner errors/warnings.
  Status is polled by a background worker roughly every 0.3 s; the Tk main
  loop never waits on subprocess I/O.
- **Keyboard / remote**:
  - `Tab` / `Shift+Tab`: cycle through every enabled interactive control in a
    deterministic order (search, buttons, result list, work/edition entries,
    select, transport buttons, seek entry/apply, start-over check, HLS check,
    audio/subtitle pickers, refresh tracks, refresh, reconnect; disabled
    controls are skipped). `Space` activates a focused button/checkbutton;
    `Enter` activates the focused control/entry.
  - Track pickers: `Up`/`Down` cycle supported choices (skipping unsupported
    burn-in subtitles) and `Home`/`End` jump to ends; `<<ComboboxSelected>>`
    validates the choice immediately.
  - `Ctrl+F` focus/select search entry; `Enter` searches.
  - `Alt+B` browse library; `Alt+E` select exact edition.
  - `Alt+1` Play, `Alt+2` Pause, `Alt+3` Resume, `Alt+4` Seek field, `Alt+5`
    Stop; `Alt+Left` / `Alt+Right` seek ±10 s.
  - `Alt+A` audio picker, `Alt+S` subtitle picker, `Alt+H` toggle Use HLS,
    `Alt+T` explicit tracks refresh, `Alt+R` explicit status/tracks refresh,
    `Alt+C` explicit reconnect after owner exit.
  - In the result list: `Up`/`Down`/`Home`/`End` choose a result (fills work
    and edition fields), `Enter` selects that exact edition, double-click also
    works. With several results, choose a row first. With one result and blank
    ID fields, Enter can select it directly. Use Alt+E to check edited IDs.
  - `Ctrl+Q` or the window close button performs the safe close sequence.
- Labels and descriptions are visible text; controls are focusable with clear
  focus rings from the theme, and status/error messages are always-visible
  labels next to the transport controls. (Tk exposes standard focus/button
  semantics but does not provide a screen-reader accessibility API here.)
- **Disconnect and close safety**:
  - All subprocess I/O runs on dedicated threads (catalog worker, REPL
    worker/readers, shutdown closer). The Tk thread only renders and enqueues.
  - If the native owner exits unexpectedly (crash, disconnect), the UI marks
    the owner disconnected, shows the message, clears pending requests,
    disables catalog/transport controls, and keeps the window closable.
    `Reconnect` (`Alt+C`) explicitly starts a fresh native REPL owner without
    replaying any previous play/pause/seek/stop command; it then requests a
    fresh observed status (the new owner reports idle). `Refresh` (`Alt+R`)
    and `Refresh tracks` (`Alt+T`) are explicit user actions too.
  - Closing (button or Ctrl+Q) disables the UI and asks the background closer
    to send `stop` + `quit`, close stdin, wait up to 4 s, then terminate/kill
    the native process group; it then joins the catalog worker (killing any
    in-flight one-shot query) and emits `shutdown_complete`. A 12 s watchdog
    guarantees the window cannot hang; the closer never blocks the Tk loop.
  - Startup errors (bad URL, insecure token file, missing binary/display,
    invalid declarations or Widget IR) exit with a clear error before any
    window is created.

## Real runnable demo (packaged service, default port 17480)

Use a Python environment with the controller dependencies (`httpx`, `fastapi`,
`uvicorn`), Tk and `jsonschema`; `make media-client` builds the release native
binary that the desktop discovers automatically as its fallback. If the
default `python3` only sees those packages through the per-user site directory,
use a project/deployment venv instead (the service's isolated `HOME` hides the
per-user site).

From the repository root (`ozma-integration-20261218`):

```sh
PY=${PY:-python3}
ROOT=$(mktemp -d /tmp/ozma-media-demo.XXXXXX)
PORT=17480

# 1. Create a disposable private service layout (owner password is generated
#    and stored only in the private $ROOT/media.env; or pass --password-stdin).
$PY scripts/ozma_media_service.py setup --root "$ROOT" --port "$PORT"

# 2. Add a synthetic clip below the source root.
ffmpeg -hide_banner -loglevel error \
  -f lavfi -i testsrc2=size=320x180:rate=25 \
  -f lavfi -i sine=frequency=440:sample_rate=48000 \
  -t 10 -c:v libx264 -preset ultrafast -pix_fmt yuv420p \
  -c:a aac -movflags +faststart \
  -y "$ROOT/media/Demo Clip.mp4"

# 3. Scan, start and verify the authenticated service.
$PY scripts/ozma_media_service.py scan --root "$ROOT"
$PY scripts/ozma_media_service.py start --root "$ROOT"
$PY scripts/ozma_media_service.py health --root "$ROOT"

# 4. Create a NEW 0600 token file with the getpass login helper.
#    Enter the owner password from $ROOT/media.env
#    (OZMA_MEDIA_SERVICE_LOGIN_PASSWORD) at the password prompt.
cd ozma-media-desktop
$PY -m ozma_media_desktop --login \
  --base-url "http://127.0.0.1:$PORT" --username media-owner \
  --token-out "$ROOT/desktop.token"

# 5. Launch the Tk desktop against the packaged service.
#    Browse library -> select result -> Select exact edition -> Play.
#    For HLS, enable "Use HLS" and pick the audio track from the graphical
#    picker (the synthetic clip has one audio stream at index 1) before Play.
$PY -m ozma_media_desktop \
  --base-url "http://127.0.0.1:$PORT" \
  --token-file "$ROOT/desktop.token" \
  --state-dir "$ROOT/desktop-state" \
  --headless

# 6. Stop the disposable service (run even after closing the desktop).
cd ..
$PY scripts/ozma_media_service.py stop --root "$ROOT"
rm -rf "$ROOT"
```

The owner password is never printed by setup or the desktop. The login helper
refuses to overwrite `$ROOT/desktop.token`; choose a new path (or remove the
old disposable file) to log in again. The release native binary receives the
token file path only; it never receives the token value in argv.

## Tests

Run from this directory. `xvfb-run` provides the display for Tk tests; the
real-CLI tests require the built native binary, `ffmpeg`/`ffprobe` and `mpv`
(they are skipped with a reason if missing). The packaged-service test also
needs the release native binary and creates a disposable venv in a temp
directory if the active interpreter's packages do not survive the service's
isolated `HOME`. No live providers or external URLs are contacted.

```sh
python3 -m unittest discover -s tests -t . -v          # unit/backend; Tk tests skip without DISPLAY
xvfb-run -a python3 -m unittest discover -s tests -t . -v
```

Coverage:

- `test_declarations.py` (8): real declarations match the on-disk spec;
  generated Widget IR validates against the real `ir-v1` schema; projection
  limits documented; invalid Widget IR rejected; CLI `--check` and
  `--dump-widget-ir`; valid revision change propagates; renamed stable task
  id, missing task, mismatched feedback, duplicate control, duplicate JSON key,
  schema mismatch and stale application revision fail closed.
- `test_login.py` (9): loopback-only plaintext HTTP and verified HTTPS; POST
  credentials; 3xx redirects rejected and never followed; self-signed HTTPS
  rejected before credentials are sent; bad credentials/errors contain no
  secret; new token file is mode `0600` even under umask 0 and never overwrites
  regular files, directories or symlinks; `getpass` prompt and CLI `--login`
  print no password or token and refuse existing destinations before prompting.
- `test_native_process.py` (15): position/clock and stream-index parsing;
  private token file modes/ownership/shape; URL validation; release-then-debug
  native binary discovery; no token value option, env stripped, token not in
  args; status parser (including idle/errors and extra fields); tracks JSON
  validation (offer mismatch rejection, burn-in support/reason, invalid
  payloads); backend REPL play, pause, failed command, tracks worker and
  shutdown; explicit reconnect after owner exit refused while connected and
  successful without replay after exit.
- `test_gui_xvfb.py`: track picker fit at minimum width, full keyboard flow under Xvfb with the temporary fake
  CLI — enabled-control Tab/Shift+Tab traversal, search, Down to the extended
  edition, Enter exact-edition select, Alt+1 Play / Alt+2 Pause / Alt+3
  Resume / Alt+4 Seek / Alt+Right/Left / Alt+5 Stop / Ctrl+Q close; Space
  activation; non-blocking catalog while playback starts; disconnect handling;
  close while playing sends stop+quit; close cancels an in-flight slow catalog;
  mismatch/error visibility; HLS toggle and audio/subtitle indices forwarded as
  `--hls --audio 2 --subtitle 3`, invalid indices blocked, HLS-off not sending
  retained indices; graphical picker populated asynchronously from `tracks
  --json`, keyboard Alt+A/Alt+S arrow navigation, unsupported burn-in rejected
  with reason; stale slow tracks ignored while a new exact offer loads and no
  stale index survives; explicit Reconnect (Alt+C) after owner crash with no
  automatic replay, explicit Refresh/Refresh tracks, post-reconnect keyboard
  navigation; secret hygiene.
- `test_actual_cli.py` (1): the release `ozma-media-native` binary against a
  temporary loopback fake controller with a locally generated synthetic MP4
  and real headless mpv — browse/search, exact-edition select, real `tracks
  --json` picker population, observed play/advancing position, pause, seek
  near 2 s, resume, stop releasing the lease with a `closed` event, progress
  persistence, secret hygiene including `/proc` cmdline/environ, and safe
  close.
- `test_packaged_service.py` (1): real Tk under Xvfb + release native binary +
  real headless mpv + `../scripts/ozma_media_service.py setup/scan/start/
  health/stop` using a disposable root and ephemeral loopback port and a
  synthetic MP4 with two audio tracks and a subtitle track. Exercises the real
  CLI login helper against the service (new 0600 token, no overwrite, no secret
  output), browse, exact-edition select, real `tracks --json` picker
  population (two audio tracks, burn-in-supported subtitle), direct
  playback/pause/seek/resume/stop, service outage, restart of both service and
  desktop with fresh local state, Continue Watching and resumed playback,
  then picker-selected HLS playback from the beginning with `--hls --audio 2
  --subtitle 3` (observed HLS session/encoder and
  advancing position), progress persistence, secret hygiene, safe close, and
  always stops the service in `finally`.

## Scope and known limits

- This is a presentation layer only; playback, mpv, lease protocol, proxy,
  progress and intent reduction stay in `ozma-media-native` /
  `ozma-media-intent` unchanged.
- HLS audio/subtitle choices come from the existing native
  `tracks <offer_id> --json` command for the selected exact offer; the
  pickers show supported burn-in tracks and the controller's
  `hls_burn_in_reason` for unsupported tracks, which are rejected. Whether a
  track is truly burn-in capable still depends on the controller and source
  media (the native owner reports runtime errors visibly). A separate
  `media.library` button is not presented; `Browse library` covers library
  listing, and track selection remains declared/projected but host-only.
- After a native owner disconnect the in-app `Reconnect` button (`Alt+C`)
  starts a fresh owner explicitly; nothing is replayed automatically. No UI
  preferences, window geometry or credentials are persisted.
- Tk/ttk accessibility depends on the platform toolkit; keyboard traversal and
  visible labels are implemented and tested under Xvfb, but no screen-reader
  bridge is claimed. Physical audio/video output is out of scope for the
  headless tests and is not certified here.
- No live provider, controller authentication service or external network is
  contacted; no git commits are made by this work.
