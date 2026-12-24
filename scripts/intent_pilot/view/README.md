# intent-pilot-view

Small standalone replay renderer for the synthetic channel snapshots emitted by
the pilot Rust CLI. It is an isolated Cargo workspace (`[workspace]`) with only
`serde_json` as a dependency and no terminal library: frames are plain,
human-readable ASCII with all untrusted text escaped.

```sh
cargo test --offline --manifest-path view/Cargo.toml
cargo build --offline --manifest-path view/Cargo.toml
cargo run --offline --manifest-path view/Cargo.toml -- --height 3 < snapshots.json
```

Input is a JSON array of full snapshots on stdin:

```json
[
  {
    "tenant": "demo",
    "channel": "a",
    "seq": 0,
    "rows": [
      {"id": 3, "revision": 1, "author": "Ada", "text": "a-3"},
      {"id": 4, "revision": 1, "author": "Ada", "text": "a-4"}
    ],
    "next": "older"
  }
]
```

Every frame is printed in input order:

```text
=== frame 1/2 | tenant=demo channel=a seq=0 | visible 1-2 of 2 | anchor=3 | next=older
[3#1] Ada: a-3
[4#1] Ada: a-4
```

`[id#revision] author: text` identifies each visible row. The header reports the
visible slice out of the total rows, the remembered anchor row, and the next
cursor (`-` when absent).

## Native pager

`src/bin/pager.rs` keeps the line JSON protocol on stdin/stdout by default. It
also provides `--terminal` (keyboard terminal view) and, when built with the
isolated `graphical` feature, `--graphical` (native X11 window). The graphical
feature links only system `libX11` through C FFI; the default build has no
native dependency.

```sh
cargo build --offline --features graphical --bin pager
DISPLAY=:0 ./target/debug/pager --graphical --total 5 --page 2
```

Graphical mode prints the initial pager state and then one JSON state line for
every change, flushed to stdout:

```json
{"page":2,"total":5,"status":"Page 2 of 5","prev_disabled":false,"next_disabled":false,"callback":null,"mode":"native"}
{"page":3,"total":5,"status":"Page 3 of 5","prev_disabled":false,"next_disabled":false,"callback":3,"mode":"native"}
```

Controls:

- Next: `n`/`j`/`l`/Right/Space/Enter, mouse `Next` button, wheel down.
- Previous: `p`/`k`/`h`/Left, mouse `Previous` button, wheel up.
- Disable: `d` or mouse `Disable` button; paints engine mode, prints
  `{"mode":"engine"}`, and exits.
- Close: `q`/Escape, mouse `Close` button, or the window-manager close button.

On X11 hosts without a desktop, verify headlessly with Xvfb:

```sh
cargo test --offline --features graphical
```

`tests/graphical.rs` starts a private Xvfb display and drives keyboard and
mouse events through X11, checking emitted state lines, boundary suppression,
disable, and all close paths. A Wayland-only session needs XWayland (`DISPLAY`)
for the current X11 backend.

## Viewport rules

- `--height N` bounds the visible rows (1-1024, default 8). Validation failures
  exit non-zero and print nothing to stdout.
- A channel's state is keyed by `(tenant, channel)`. Its first snapshot starts
  at the newest page: the last `N` rows.
- If a channel is at the bottom and the new snapshot keeps the old rows as a
  prefix (edits and/or appended rows), it stays at the bottom so new rows are
  shown.
- Otherwise the viewport is anchored to the remembered row and its screen
  position. This covers prepended older rows, edits and removals.
- If the anchored row disappears, the nearest surviving row after it in the
  old order becomes the anchor, else the nearest surviving row before it.
- The viewport is clamped to a full page when enough rows exist, so the anchor
  may shift down at the bottom boundary rather than leaving blank space.
- Per-channel state is retained when switching channels and restored on return.

## Safe text

Author, text, tenant, channel and cursor are escaped before printing:

- `\`, `\n`, `\r`, `\t` become `\\`, `\n`, `\r`, `\t`.
- C0/C1 controls, DEL, bidi controls, zero-width characters, line/paragraph
  separators, variation selectors and tag characters become `\u{XXXX}`.
- Ordinary printable Unicode is preserved. Each row always occupies one line.
