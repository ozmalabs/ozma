# W6 integration parity ledger

This directory is the integration ledger between the real W6 browser site and
the two native GTK Rust views (`--mode native` and `--mode package`). It only
writes under `w6/ledger`; `../../fixture.py`, `../../index.html`,
`../../verify.py` and the sibling `../view` tree are consumed unmodified.

## Run

Browser side only (works before `w6-view` exists):

```sh
python3 ledger.py --browser-only --output results/browser-only.json
```

Full integration when the sibling release binary exists:

```sh
python3 ledger.py --output results/integration.json
# or explicitly:
python3 ledger.py --binary ../view/target/release/w6-view --executable /path/to/chrome
```

The full run never builds, waits for, or polls `../view`. If
`../view/target/release/w6-view` is missing it exits 2 immediately and points at
`--browser-only`. Chromium defaults to the newest complete cached Playwright
Chromium build under `~/.cache/ms-playwright` (the older local chromium-1208
build intermittently closed during the W6 workflow); `--executable` overrides
it, and Playwright's bundled default is used if no cached build is found.

`ledger.py` prints a JSON report to stdout and a short summary to stderr. Exit
status is 0 only when every check passes. `--output` also writes the report.

## What is compared

### Real Chromium site

- Starts `fixture.make_server()` unmodified and drives the real `index.html`
  through Playwright Chromium, with the same five-step workflow as
  `verify.py`: open A, `older`, `events`, `b`, cached return to `a`.
- Server effects are the filtered request log checked against
  `verify.PATHS` (assets, `/` and `/favicon.ico` excluded, exactly as
  `verify.check_requests`). Each native mode gets its own fresh fixture server
  and must make exactly the same request sequence.
- Snapshots are checked against `verify.EXPECTED` (rows, revision, author,
  text, channel, sequence, next cursor). The browser DOM does not expose
  `seq`/`next`/`tenant`, so those are compared through the fixture responses
  and `verify.EXPECTED`; this boundary is recorded in `browser_limits`.
- Focus, selection and anchor: each state records `document.activeElement`,
  the `aria-pressed=true` channel, the first visible scroll row and its offset
  (the same 55 px capped list used by `verify.py` keeps row 3 anchored across
  `older`, `events`, and cached return), plus scroll geometry and rendered rows.
- Browser accessibility: CDP `Accessibility.enable` and
  `Accessibility.getFullAXTree` are projected into buttons (name, pressed,
  disabled, focused), heading, named `navigation`/`main` landmarks, status
  text and `aria-live=polite`, list, listitem text, and focused AX nodes.
- Browser handoff check: at the confirmed end state a fresh focused `Enter` on
  Apply events must add only `/events?channel=a&after=3`, leave rows unchanged,
  and produce exactly one status update. No earlier input is replayed.

### Native GTK views via JSONL

Each mode is launched as:

```text
w6-view --mode native|package --port N
```

The ledger sends the agreed stdin lines and validates the one flushed JSON
reply per line:

```json
{"action":"a"|"b"|"older"|"events"|"disable"|"handoff"|"restore"|"quit"}
{"ok":bool,"snapshot":Snapshot|null,"focus":string,"anchor":id|null,"handoff":bool,"error":string|null}
```

The probe checks:

- No stdout greeting and no automatic read before the first input line (it
  waits 450 ms with the first line unsent and fails if any stdout appears).
- `a`, `older`, `events`, `b`, cached `a` produce `verify.EXPECTED` snapshots
  with the exact `verify.PATHS` server effects and `handoff=false`.
- Reply schema and types for every line, including `quit`.
- `focus` is compared (after normalising button labels/IDs and `body`/`none`)
  with Chromium's active element; `anchor` is compared with Chromium's visible
  anchor row (3 in every state); snapshot channel is compared with the
  `aria-pressed` selection.
- Safe handoff/restore/no replay:
  - `handoff` returns `ok=true`, `handoff=true`, and carries the last confirmed
    snapshot with no server request.
  - `restore` returns `ok=true`, `handoff=false`, and the same last confirmed
    snapshot with no server request.
  - cached `b`/`a` after restore still return cached snapshots with no server
    request.
  - `disable` returns `ok=true`, `handoff=true`, `snapshot=null`; subsequent
    `a`/`older`/`events`/`b` are denied (`ok=false`, `snapshot=null`,
    `handoff=true`, non-empty `error`) with no requests. This is the no-input
    replay check after disable.
  - the process replies to `quit`, exits 0, and emits no extra stdout.

### Independent AT-SPI observation

Each mode runs under a clean `dbus-run-session -- xvfb-run -a /usr/bin/python3`
session. `native_probe.py` uses system `gi.repository.Atspi` (not GTK's own
state or the JSONL reply) to locate the view by process id, dump the
accessible tree after each action, and project roles, names, states, buttons,
labels/status text, lists/items and focused nodes.

Compared with the Chromium CDP projection:

- Button names and order; disabled states; pressed/checked channel state
  (when exposed by AT-SPI; otherwise listed as missing).
- Heading, status text, and each row's accessibility text; structured
  list/listitem equality when present, otherwise label text fallback is
  checked and the missing list role is reported.
- Landmark accessible names when exposed; focused AT-SPI control against the
  protocol `focus` when exposed.
- Restored state after `restore`, and whether controls are disabled after
  `disable` if the window remains accessible.
- `native` and `package` replies must match each other, and their AT-SPI
  semantic projections must match each other.

## Honest observables and boundaries

`passed` means every hard check passed. `complete` additionally requires
`missing_observables` to be empty. Missing observables are reported, not
silently treated as matches. In particular:

- Browser CDP exposes `role=status` plus `aria-live=polite`/`atomic`; AT-SPI has
  no asserted equivalent for live-region announcement metadata. If the GTK
  view uses a plain label rather than a status/notification role, the missing
  status role is listed while the status text itself is still compared.
- A GTK view may not expose heading/list/listitem/pressed or landmark semantics
  explicitly. When text or state is still available, content parity is
  checked and the absent semantic role/state is listed as a missing observable.
  If the semantic role is present but disagrees, it is a failed check.
- Focus in Chromium moves to `body` while a focused button is disabled during
  an async request; the ledger records that actual observable rather than a
  logical target. A native view reporting a different focused control fails
  `focus_vs_browser`.
- AT-SPI extraction depends on the toolkit bridge registering the application
  in the private D-Bus session. If the application is not registered, the
  ledger fails `atspi.available` and records the missing tree.
- `browser_limits` records the DOM/AX observables that do not exist in the
  W6 page (sequence, next cursor, tenant; listitem accessible names are empty
  in CDP and text is reconstructed from StaticText children).
- This ledger checks observable UI/accessibility/request parity and the
  bounded handoff/disable protocol. It does not measure memory, latency, pixels,
  or production safety, and it does not replay offline bodies.

## Separate handoff bridge

`handoff.py` is independent of `ledger.py` and bridges an actual Rust `disable`
reply to a fresh Chromium full navigation:

```sh
# Browser-side self-test (no w6-view needed):
python3 handoff.py --browser-only --output results/handoff-browser.json

# Real Rust handoff, both modes and channels b/a; --confirm-handoff is the
# explicit operator confirmation. It never builds, waits for, or polls w6-view:
python3 handoff.py --confirm-handoff --output results/handoff-integration.json
```

On `disable` the real view returns `ok=true`, `handoff=true`, `snapshot=null`;
the old snapshot is discarded (only the expected tenant/channel is kept). No
browser page is created until explicit confirmation (`confirm(False)` and
`--confirm-handoff` absent are refused). After confirmation, a fresh page in
the same persistent Chromium profile performs a full `page.goto` on the
verified trusted loopback origin (`http://127.0.0.1:<port>` only; other
origins/paths are rejected before navigation and aborted in-page). The actual
`/history` response's `tenant` and `channel` are compared with the expected
entity; only those derived fields are kept, never response bodies or headers.

- Matching entity: focus the safe read-only Messages list (`#rows`); fresh
  `Tab` reaches `Load older` with zero requests, fresh `Enter` issues exactly
  `/history?channel=<expected>&cursor=older`, with the interaction response
  also checked for tenant/channel. The fresh full navigation returns initial
  2-row state, not the Rust view's older 4-row/edited state.
- Mismatched tenant or channel: focus the body as a safe shell fallback;
  fresh `Enter` and `Space` cause zero requests and no state change.
- Integration covers `native` and `package` modes for both selected channel
  `b` and `a`, using an older mutated Rust state before re-enabling and
  `/?initial=b` for the fresh `b` navigation. Server counts are checked per
  native phase, navigation, and fresh keyboard interaction; no old input is
  replayed. Reports store only derived metadata, counts, and request paths.

Browser-only self-test result (`results/handoff-browser.json`): Chromium
159.0.8154.6, 64 checks passed (match a/b, mismatched tenant/channel fallback,
untrusted origin rejection, confirmation gate, same persistent profile).
Integration against the real sibling binary is not run here.

## Real integration result

Reproduced against the real sibling `w6-view` in both modes with the fixture
workflow and independent AT-SPI. The corrected ledger now checks request
phases separately (`open`/`older`/`events`/`b`/`return`, `handoff`, fresh
`restore` revalidation of `/history?channel=a`, `restored_b` fetch, cached
`restored_a`, `disable`, denied reads), compares native shell lifecycle buttons
separately from the four web action buttons, and uses AT-SPI list-item
accessible names (normalized row text) rather than concatenating visible
labels. `results/integration.json` remains redacted to check names and `ok`
only, with no raw bodies/AX trees/headers.

Current result: **486 checks passed, 0 failed, 10 missing observables**.
The GTK body focus, heading and checked channel controls resolved the
[earlier discrepancies](DEFICITS.md). Live-region announcement semantics
remain unverified in five states per mode. `complete` remains false.

## Current result

Browser-only run on this host (`results/browser-only.json`): Chromium
**159.0.8154.6** (cached `chromium-1255` full executable), **82 checks passed,
0 failed, 0 missing observables**. It covers all five states, four expected
server request paths, CDP accessibility projection, focus/selection/anchor,
and the fresh post-handoff interaction producing one additional request. The
older bundled Chromium 145 (`chromium-1208`) was also tried and closed during
the workflow; the ledger reported that failure honestly rather than passing.

The real Rust binary also passed all 100 checks in `results/handoff-integration.json`.
