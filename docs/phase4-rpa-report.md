# Phase 4 — node RPA report

Status: real RPA primitives, a bounded script subset, and Tesseract-confirmed
BIOS setup entry are implemented in `ozma-node`; BIOS boot-order automation
remains a typed 501. No OCR text, input event, or screenshot is fabricated.

## Summary

The Python hardware node (`node/rpa.py` + `node/node.py:380-445`) has a full
node-local RPA engine: frame grab, bitmap/Tesseract OCR, HID key/type/click,
`wait_for_text`, script execution, and BIOS presets. The Rust node already had
the underlying primitives (capture registry/console broker, JPEG encoder, shared
input sink, layout-aware typing), so this change wires an honest subset of the
controller's `/api/v1/rpa/*` surface to them.

| Endpoint | State | Backing primitive |
|---|---|---|
| `POST /api/v1/rpa/type` | Implemented | `SharedSink` + `keyboard_layout` mapping |
| `POST /api/v1/rpa/key` | Implemented | `SharedSink` + HID usage mapping |
| `GET /api/v1/rpa/screenshot` | Implemented | capture registry / console broker + JPEG encoder |
| `POST /api/v1/rpa/screenshot` | Implemented | same as GET |
| `POST /api/v1/rpa/ocr` | Implemented when `tesseract` is installed | captured frame + `tesseract` CLI |
| `GET /api/v1/rpa/screen` | Implemented (Tesseract) | actual OCR text and frame metadata; `?regions=true` opts into measured TSV line boxes; bitmap BIOS OCR remains unsupported |
| `POST /api/v1/rpa/click` | Implemented for coordinates | validated absolute pointer motion and button press/release through `SharedSink`; element targeting remains unsupported |
| `POST /api/v1/rpa/click_text` | Implemented (Tesseract) | matches a case-insensitive substring in measured line boxes and clicks the box center through `SharedSink` |
| `POST /api/v1/rpa/wait_for_text` | Implemented (Tesseract) | bounded case-insensitive polling of real captured frames; BIOS bitmap OCR mode remains unsupported |
| `POST /api/v1/rpa/wait_for_any_text` | Implemented (Tesseract) | bounded candidate list; returns the first matching candidate in caller order and actual frame metadata |
| `POST /api/v1/rpa/script` | Implemented (bounded subset) | accepts up to 64 local commands/16 KiB/1024 typed characters: `key`, `type`, `click`, `click_text`, `wait`, and `wait_for_text`; cumulative waits are capped at 60 s |
| `POST /api/v1/rpa/enter_bios` | Implemented (Tesseract-confirmed subset) | repeats a validated key within a 60-second bound and succeeds only when Tesseract recognizes common setup markers |
| `POST /api/v1/rpa/set_boot_usb` | Typed 501 | BIOS navigation not ported |

The remaining sub-surfaces keep the existing stable 501 schema
(`ok:false`, `code:"rpa.unsupported"`, `surface`, `capability`, `supported:false`,
`reason`, `error`, `python_reference`, `remediation`).

### Coordinate click

`POST /api/v1/rpa/click`

```json
{"x": 640, "y": 360, "button": 1}
```

- `x` and `y` are display pixels. The route reads a frame if geometry is not
  cached, scales to the normalized absolute pointer range, then reuses the
  input sink's press/release click path.
- `button` uses the normalized mouse codes `1` left (default), `2` right, `4`
  middle, `8` back, or `16` forward.
- Text and element targeting still return the typed unsupported response; this
  endpoint does not run OCR or infer a target.

### Wait for text

`POST /api/v1/rpa/wait_for_text`

```json
{"text": "login:", "timeout": 20, "interval": 1, "mode": "auto"}
```

- Captures real frames and runs the configured Tesseract binary repeatedly.
  Matching is case-insensitive and checks for a substring in OCR output.
- `timeout` is bounded to 0–60 seconds; `interval` is bounded to 0.1–5 seconds.
  The controller proxy allows up to 65 seconds for the bounded node operation.
- `auto` and `gui` use Tesseract. The Python bitmap BIOS reader is not ported;
  `mode: "bios"` returns a typed 400 instead of claiming BIOS OCR support.
- Returns `found:false` on timeout and the actual OCR text and frame metadata
  when found. Missing Tesseract and capture/OCR failures stay typed errors.

### Read screen

`GET /api/v1/rpa/screen?mode=auto&console=Console_0&regions=true`

- Uses Tesseract on one real captured frame and returns `text`, `full_text`,
  dimensions, and source identity. By default `text_regions` is empty to
  preserve the existing plain-text path; `regions=true` returns measured line
  boxes from Tesseract TSV output.
- `mode=auto|gui` selects the Tesseract path. `mode=bios` is rejected because
  the embedded bitmap font matcher is not ported.
- `?console=` selects an advertised console through the same snapshot broker.

## Implemented routes

### Type

`POST /api/v1/rpa/type`

```json
{"text": "Hello!", "delay": 0.03}
```

- Same layout-aware mapping and timing as `/input/type`.
- Validates the whole string before sending anything; unsupported characters,
  dangling dead keys, and over-limit text return 400 and type nothing.
- `delay` is optional and bounded to 100 ms/character.
- No input sink: 503 `input-unavailable` with remediation.
- Response: `{"ok":true,"sink":"...","events":N}` plus `injected:false` for a
  recording-only sink.

### Key

`POST /api/v1/rpa/key`

```json
{"key": "enter"}
{"key": "?", "modifier": 2}
{"key": "c", "modifiers": ["ctrl"]}
{"keys": ["ctrl", "c"]}
```

- Named keys mirror `node/rpa.py` (`enter`, `return`, `esc`, `backspace`, `tab`,
  `space`, `delete`, `insert`, arrows, home/end, page up/down, `f1`..`f12`,
  print-screen, scroll-lock, pause, caps-lock, num-lock, menu, and common
  punctuation names).
- Single printable characters use the selected guest layout, including Shift
  and AltGr requirements.
- `modifier` is the Python node's USB HID boot-keyboard bitmask; `modifiers` and
  `keys` accept names.
- Invalid/ambiguous keys return 400 and send nothing; no sink returns 503
  `input-unavailable`.

### Screenshot

`GET|POST /api/v1/rpa/screenshot[?console=Console_N]`

- Real `image/jpeg` bytes from the active capture source, with
  `Cache-Control: no-store`.
- `?console=` uses the same selection/broker path as `/display/snapshot`; the
  active console uses the shared registry snapshot control, non-active consoles
  use the bounded broker.
- No source is 503 `capture.unavailable`; unknown console is 404; single-head
  conflict is 409; capture/encode timeout is 504/503. Nothing is synthesized.

### OCR

`POST /api/v1/rpa/ocr[?console=Console_N]`

- Captures one real frame, then runs:

  ```text
  tesseract stdin stdout --psm 3 -l eng
  ```

  with the JPEG piped on stdin (no temporary image file).
- Bounds: 16 MiB JPEG, 8192x4096 pixels, 20 s timeout, 1 MiB stdout.
- Response includes the exact engine text plus capture geometry/source:

  ```json
  {
    "ok": true,
    "available": true,
    "engine": "tesseract",
    "text": "exact engine output",
    "full_text": "exact engine output",
    "width": 1920,
    "height": 1080,
    "source_id": "...",
    "source_name": "...",
    "text_regions": []
  }
  ```

- Empty screen -> empty `text`/`full_text` and empty `text_regions`. The default
  response preserves exact plain-text OCR; `?regions=true` opts into bounded
  TSV line boxes.
- No tesseract: 503 `rpa.ocr-unavailable`.
- Oversized frame: 413 `rpa.ocr-frame-too-large`.
- Timeout: 504 `rpa.ocr-timeout`.
- Process/output failure: 502 `rpa.ocr-failed` / `rpa.ocr-output-too-large`.
- No frame source: the same typed capture errors as screenshot.

## Authorization and capability advertisement

- All implemented RPA routes live in `controller_compat::rpa_router`, merged
  into `compat_router` **before** the node API bearer guard, matching the
  existing `/input/*`, `/power/*`, and `/codec` behaviour. They remain
  bearer-guarded.
- `GET /api/v1/connection.controller_surfaces` now lists both:
  - `RPA_IMPLEMENTED_SURFACES` with `supported:true` for `rpa.type`, `rpa.key`,
    `rpa.click`, `rpa.wait_for_text`, `rpa.screen`, `rpa.screenshot`, and
    `rpa.ocr`;
  - `CONTROLLER_ONLY_SURFACES` with `supported:false` for the remaining RPA
    fallback and the other controller-only surfaces.
- The controller proxy passes typed RPA errors through and gives screen OCR a
  30-second timeout and text waiting a 65-second timeout.

## Tests and verification

Rust:

```bash
cargo test -p ozma-node --lib
cargo check -p ozma-node --all-targets
rustfmt --edition 2021 --check ozma-node/src/rpa.rs \
  ozma-node/src/controller_compat.rs ozma-node/src/lib.rs
```

Focused tests added:

- `rpa_type_route_dispatches_layout_aware_events_through_the_sink`
- `rpa_key_route_supports_named_keys_characters_and_combos`
- `rpa_screenshot_returns_real_jpeg_and_honours_console_selection`
- `rpa_ocr_returns_exactly_the_engine_text` (fake CLI, no tesseract needed)
- `rpa_ocr_runs_installed_tesseract_over_a_real_frame` (skips if absent)
- `rpa_ocr_without_tesseract_is_a_typed_503`
- `controller_only_surfaces_are_advertised_and_return_typed_501s` (updated)
- `legacy_routes_are_typed_501s_with_remediation` (updated)
- `input_codec_and_audio_routes_are_merged_behind_the_bearer_guard` (updated)
- `rpa::tests::*` for key/modifier mapping, event ordering, absent OCR, and
  oversized-frame rejection.

The controller proxy exposes both text wait endpoints and allows 65 seconds
for either bounded 60-second operation. It also proxies `click_text` directly.
The current worktree additions have not been tested.

## Remaining gaps

- **Script engine:** only the bounded command subset is ported. Screenshot file
  writes, BIOS automation, unknown commands, and arbitrary script execution
  remain unsupported; scripts are capped at 64 commands and 16 KiB.
- **Text waits/click:** `wait_for_text` and `wait_for_any_text` poll Tesseract
  with hard timeout, input-size, and interval bounds. `click_text` uses TSV word
  boxes merged into line regions; bitmap BIOS text boxes and element targeting
  remain unavailable.
- **Screen read:** Tesseract text and optional measured TSV line boxes are
  available. Bitmap/VGA-font BIOS OCR and BIOS text boxes remain unavailable.
- **BIOS automation:** `enter_bios` only confirms common setup markers using
  Tesseract; it cannot see bitmap BIOS screens. `set_boot_usb` remains an
  unsupported heuristic navigation workflow.
- **OCR portability:** requires `tesseract` plus `eng` traineddata on the node.
  Nodes without it report `rpa.ocr-unavailable`.
- **Registration capabilities:** the mDNS/registration capability list still
  describes the node at a coarse level; the detailed implemented/unsupported
  split is advertised through `/api/v1/connection.controller_surfaces`.
