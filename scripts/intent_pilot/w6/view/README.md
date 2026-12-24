# w6-view · interactive W6 channel view

Hand-written (`--mode native`) and package-driven (`--mode package`) interactive
channel view for the unmodified W6 fixture in [`../../fixture.py`](../../fixture.py).
It is an isolated Cargo workspace (`[workspace]`) and reuses the existing
[`../../rust`](../../rust) library for request building, package validation,
bounded session state, event application and response decoding, plus the
[`../../view`](../../view) renderer for the anchored two-row viewport.

The window is a real native GTK 3 window built through direct Rust C FFI
(`libgtk-3.so.0`, `libgdk-3.so.0`, `libatk-1.0.so.0`, `libglib-2.0.so.0`,
`libgobject-2.0.so.0`). No GTK development headers, pkg-config files or Rust
GUI crates are required.

```sh
cargo test --offline --manifest-path w6/view/Cargo.toml
cargo build --offline --release --manifest-path w6/view/Cargo.toml
# binary: w6/view/target/release/w6-view
python3 fixture.py --port 8765
DISPLAY=:0 w6/view/target/release/w6-view --mode native --port 8765
```

## Launch and stdin JSON-lines protocol

```sh
target/release/w6-view --mode native|package --port N
```

- There is no startup network read and no stdout greeting. The initial window
  says `Ready. Select a channel.`; the first `a` or `b` opens that channel.
- stdin: one JSON object per line, blank lines ignored:
  `{"action":"a"|"b"|"older"|"events"|"disable"|"handoff"|"restore"|"quit"}`.
  Unknown fields, unknown actions and malformed JSON still get one error reply.
- stdout: exactly one flushed JSON line per action line, in input order:
  ```json
  {"ok":true,"snapshot":{"tenant":"demo","channel":"a","seq":0,"rows":[...],"next":"older"},"focus":"body","anchor":3,"handoff":false,"error":null}
  ```
  `snapshot` is the shared `intent_pilot::model::Snapshot` or `null`. `anchor`
  is the anchored message ID or `null`. `focus` is the accessible name of the
  widget that actually holds GTK focus, or `"body"` when GTK focus really rests
  on the focusable page-body container (no button focused), never a fake value.
  `handoff` is true while the native view is handed off or disabled. A
  successful action's reply is written only after the GTK widget/focus update
  has run on the main thread.
- GUI clicks and keyboard shortcuts never write protocol lines.

### Actions and lifecycle

| Action | Requests | State / reply |
|---|---|---|
| `a`, `b` | `/history?channel=…` only on a cache miss for that channel | Opens latest; cached channels switch with no request like the browser. Uncached async loads end with `focus:"body"`; a cached switch ends with real keyboard focus on the `Channel a`/`Channel b` toggle (`focus:"Channel a"`/`"Channel b"`), matching the browser's focused button on synchronous cached return. |
| `older` | `/history?channel=…&cursor=older` when `next` is present | Prepends older rows; anchor row and screen offset preserved by the shared renderer. The async request disables controls and ends with `focus:"body"` (browser disabled-button behavior); pagination exhaustion disables `Load older`. Exhausted older returns `ok:false` with no request. |
| `events` | `/events?channel=…&after=<seq>` | Validates the whole batch, then applies edit/delete/add atomically and increments `seq`. Anchor/selection survive edits; a deleted selected row falls back to the anchor. Async completion ends with `focus:"body"`. |
| `handoff` | none | Safe handoff: cancels an in-flight request, clears visible content, sets `handoff:true`, returns `snapshot:null`, `anchor:null`, and focuses `Restore native view`. Further reads are refused without requests. |
| `restore` | after `handoff`: one `/history?channel=<previous>` revalidation; after `disable`: none | From handoff, discards stale cache and fetches a fresh latest snapshot for the previously loaded channel (async completion ends with `focus:"body"`). From disable, returns an empty active shell with real focus on the `Channel a` toggle. |
| `disable` | none | Sets disabled state, clears session cache, viewport anchors and selection, returns `ok:true`, `snapshot:null`, `anchor:null`, `handoff:true`, focus `Restore native view`. Reads are refused until `restore`. |
| `quit` | none | Replies with the current state (`ok:true`) and exits 0. Closing the window or stdin EOF exits without a protocol line. |

Package mode uses `SitePackage::target` and `SitePackage::check_response` from
the shared Rust library for the same three declared operations
(`history.open`, `history.older`, `events.poll`); native mode hand-writes the
same literal endpoints and direct typed decoding. Both use the shared
`Session` cache and limits, `HttpFetcher` (loopback only, redirects rejected,
bounded body) and parsers against the unmodified W6 fixture.

## Preemption and delayed-response safety

The stdin reader, HTTP read and GTK main loop are separate threads:

1. On `disable`/`handoff`/`quit`, the **stdin reader thread** acquires the
   publish lock, increments the epoch and records the reason **before** the
   action is queued for GTK/controller processing.
2. Every HTTP read runs on a helper thread. The controller waits in short
   slices and stops waiting as soon as the epoch differs (or a GUI preemption
   is pending). Each action carries the epoch captured when its line was read.
3. Publishing a response (engine state mutation + GTK widget apply) happens
   only while holding the publish lock and only if the epoch is unchanged.
   Disable/handoff bumps the epoch under the same lock, so a late response is
   discarded before it can reach the UI; it never paints and produces no extra
   stdout line.
4. A cancelled pending action still gets its one in-order reply:
   `ok:false`, `snapshot:null`, `anchor:null`, `error` `"disabled"` /
   `"handed off"` / `"cancelled by quit"`; the queued preempting action then
   applies normally. A pipeline of `a` then `disable` replies twice promptly,
   even when the server delays its response.

`tests/preempt.rs` covers both a request already in flight at the delayed
server and a single-write pipelined `a` + `disable` in both modes.

## Accessibility, focus, selection and scroll anchors

Accessible names and roles follow `../../index.html` and its components:

- **Heading:** `Demo channels` is a label with AT-SPI role **heading**
  (`ATK_ROLE_HEADING`), matching `<h1>`.
- **Status:** the status label uses AT-SPI role **status bar**
  (`ATK_ROLE_STATUSBAR`, paired with ARIA `role=status`), its accessible name
  is the exact browser status string, and its accessible description records
  `aria-live=polite; aria-atomic=true; role=status`. GTK 3/ATK 1.x has no
  setter for native live-region/atomic attributes or AT-SPI object attribute
  sets on stock widget accessibles, so those two metadata flags are exposed in
  the description rather than claimed as native AT-SPI live-region state.
- **Ordered browser controls:** buttons appear in the browser's order
  `Channel a`, `Channel b`, `Apply events`, `Load older`. `Channel a` and
  `Channel b` are real `GtkToggleButton`s with AT-SPI role **toggle button**
  and genuine `CHECKED` state matching `aria-pressed` (one checked when a
  channel is active, none while handed off/disabled). `Apply events` and
  `Load older` are push buttons in the `Channels and actions` navigation group
  and `Channel history` main group respectively, with their real disabled
  state while busy or exhausted.
- **Separate shell actions:** `Open full site`, `Disable native view`,
  `Restore native view` and `Quit` live in a separate accessible group named
  `Native view actions`, after the browser controls in traversal order. They
  are not interleaved with the four browser buttons.
- **Messages and rows:** the list is named `Messages` with AT-SPI role **list**.
  Each row is a selectable list item with AT-SPI role **list item** and an
  empty accessible name (like the browser's AX listitems); its child label
  carries the content text exactly once as `author: text` (for example
  `Ada: a-3` or `Ada: a-3-edited`), using escaped inert text. The message ID
  and revision are exposed in the row description (`message 3 revision 1`),
  not appended to the visible/accessible content text. Selection is a genuine
  GtkListBox selection exposed as AT-SPI `SELECTED`, remembered per channel by
  message ID across channel switches and cached returns, and falls back to the
  anchor when the selected row is deleted.
- **Landmarks/groups:** accessible names `Channels and actions`,
  `Channel history`, `Native view actions`, heading `Demo channels`, window
  frame `Ozma W6 Channel View`.

### Real focus semantics (matching Chromium where observed)

Focus is never reported without the corresponding GTK/AT-SPI focus. The
protocol value `"body"` is implemented by actually focusing the focusable body
container (`GtkBox`, AT-SPI role filler) and clearing any button focus, so
AT-SPI shows the focused body container rather than a focused button.

| Situation | Browser active focus | Native GTK view |
|---|---|---|
| Load / initial empty shell | `body` | body container focused; protocol `"body"` |
| Async uncached `a`/`b` load | focused button is disabled while busy, so activeElement moves to `body` and stays there | controls disabled during fetch, focus on body container; protocol `"body"` |
| Async `older` (even after button becomes disabled) | `body` | body container focused; protocol `"body"` |
| Async `events` | `body` | body container focused; protocol `"body"` |
| Cached channel return (`a` after `b`) | synchronous branch does not disable buttons, so focused `#a` stays active | `Channel a` toggle really receives GTK/AT-SPI focus; protocol `"Channel a"` |
| Handoff / disable | full navigation/engine shell | safe shell control `Restore native view` really focused; protocol `"Restore native view"` |
| Restore after disable | not a native step | `Channel a` toggle really focused; protocol `"Channel a"` |

Keyboard usability is preserved while the body container holds focus: global
shortcuts without Ctrl/Alt/Super are `a`, `b`, `o` (older), `e` (events),
`h` (handoff), `d` (disable), `r` (restore), `q` (quit); `Tab`/`Shift-Tab`
traverse enabled controls in browser-first order (body -> Channel a -> Channel b
-> Apply events -> Messages -> Load older -> shell actions), skipping disabled
controls; buttons activate with Space/Enter. GTK also supplies AT-SPI actions
for every control.

### Intentional differences / limitations

- Chromium's `document.activeElement` becomes `body` when a focused button is
  disabled. GTK has no DOM `body`; the view focuses a real focusable body
  container instead. Protocol focus normalizes to `body`, and AT-SPI shows a
  focused filler, not a button. This is a real control/container focus, not a
  forged reply.
- The browser has only four buttons; the native view adds four shell actions
  in their own group for safe keyboard handoff/disable/restore/quit. The first
  four buttons in AT-SPI order match the browser exactly.
- GTK 3 ATK exposes status via role `status bar`, name, and description
  metadata but cannot set native `live`/`atomic` announcement attributes on a
  stock accessible; assistive technologies that require those flags must read
  the description or use the status role. No live-region claim is faked.
- Visible row text is `author: text` (matching the fixture DOM and AX text);
  the terminal replay renderer's `[id#rev]` prefix is not part of the W6 page
  or this window. ID/revision remain available in the row description.
- During handoff/disable the safe shell keeps `Restore native view` and `Quit`
  enabled for keyboard escape while browser controls are disabled; this is
  intentional for safe recovery.
- Handoff/restore protocol semantics are documented in the action table above
  and are separate from accessibility parity.

`tests/graphical.rs` runs `tests/atspi_check.py` under a private Xvfb and
`dbus-run-session`; it checks the heading role, status role/metadata, toggle
checked state, ordered browser controls and separate shell group, exact row
text, real focus states (body on load/async loads, Channel a on cached return),
Tab/Return keyboard usability, AT-SPI click actions, per-channel selection and
request logs in both modes.

## Readiness, paint and host limits

- **Readiness:** the window is shown before the reader starts. There is no
  stdout ready event; automation should wait for the window (or simply write
  an action, since replies are synchronous with widget update). Missing
  `DISPLAY` or an unavailable GTK runtime fails with exit code 2, no stdout and
  a stderr message.
- **Paint:** a reply is sent after GTK has rebuilt the widgets, grabbed focus,
  processed pending draws (`gdk_window_process_all_updates`) and flushed and
  synced the X display (`gdk_display_flush` / `gdk_display_sync`). That
  confirms the X11 client's draw state, not physical display scanout or a
  compositor presentation timestamp; under Xvfb there is no window manager or
  compositor, and screen capture/AT-SPI propagation can still lag a reply by
  one main-loop turn. The GTK window uses the system theme; this is not a
  pixel-identical copy of the browser styling.
- **Platform:** GTK 3 X11 via `DISPLAY` (`libgtk-3.so.0`, version 3.24 here).
  A Wayland-only session needs XWayland; the FFI links the GTK 3 X11/GDK 3
  runtime libraries. `dbus-run-session` plus an AT-SPI bus is required for the
  accessibility test, not for the view itself.
- **No full-site navigation:** `handoff` only performs the native safe handoff
  (cancel request, hide content, mark handoff, focus the safe restore control).
  Opening the ordinary W6 page in a browser profile is the caller's/model's
  responsibility; this binary never loads the page, never uses a web engine and
  never replays a gesture on restore.
- **Unsupported in v0:** writes/compose/send, notifications, private endpoint
  replay, background polling, reconnect/heartbeat resumption, tenants or
  channels beyond the W6 fixture scope (`demo`, `a`, `b`), media/canvas/rich
  editors, deferred/lazy chunk discovery, package-file overrides (the package
  is the one compiled into `../../rust`), offline replay mode, TLS/auth,
  non-loopback hosts, and row selection via the stdin protocol (selection is a
  GUI/AT-SPI interaction preserved across actions). `restore` after handoff
  revalidates by request rather than trusting cached content; `a`/`b` cache
  hits issue no request, matching the browser fixture.
- **Scope:** no files outside `w6/view` are modified; no commits were made.
