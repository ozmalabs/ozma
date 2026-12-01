# Phase 4 — node RPA report

Status: real RPA primitives, a bounded script subset, Tesseract-confirmed BIOS
setup entry with bitmap-screen fallback, and OCR-driven USB boot-order
automation are implemented in `ozma-node`. Bitmap BIOS text regions remain
unsupported by general screen reads and text waits. No OCR text, input event,
or screenshot is fabricated.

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
| `GET /api/v1/rpa/screen` | Implemented (Tesseract) | actual OCR text and frame metadata; `?regions=true` opts into measured TSV line boxes; bitmap BIOS mode remains unsupported |
| `POST /api/v1/rpa/click` | Implemented for coordinates | validated absolute pointer motion and button press/release through `SharedSink` |
| `POST /api/v1/rpa/click_text` | Implemented (Tesseract) | matches a case-insensitive substring in measured line boxes and clicks the box center through `SharedSink` |
| `POST /api/v1/rpa/click_element` | Implemented | matches a non-occluded scene element by id/label, or uses OCR line regions when no scene is available, then clicks its center through `SharedSink` |
| `POST /api/v1/rpa/wait_for_text` | Implemented (Tesseract) | bounded case-insensitive polling of real captured frames; BIOS bitmap OCR mode remains unsupported |
| `POST /api/v1/rpa/wait_for_any_text` | Implemented (Tesseract) | bounded candidate list; returns the first matching candidate in caller order and actual frame metadata |
| `POST /api/v1/rpa/script` | Implemented (bounded subset) | accepts up to 64 commands/16 KiB/1024 typed characters: `key`, `type`, `click`, `click_text`, `click_element`, `wait`, `wait_for_text`, `wait_for_any_text`, `screenshot`, `ocr`, and `set_boot_usb`; cumulative waits are capped at 60 s; filesystem writes are excluded |
| `POST /api/v1/rpa/enter_bios` | Implemented (bounded detection) | repeats a validated key within a 60-second bound and confirms common setup markers with Tesseract or configured bitmap/pixel/contrast markers |
| `POST /api/v1/rpa/set_boot_usb` | Implemented (OCR-driven) | navigates BIOS boot-order menus using HID key events and Tesseract; typed 503 when input, capture, or OCR is unavailable |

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
- This coordinate route does not infer a target. Use `click_text` for OCR text
  matches or `/api/v1/rpa/click_element` for scene element id/label matching
  (with OCR fallback when no scene is available).

### Element click

`POST /api/v1/rpa/click_element`

```json
{"id": "submit-btn"}
{"label": "Submit Order", "role": "button", "button": "left"}
```

- Requires an input sink and a captured scene from a configured provider or a
  pushed scene; when no scene is available, it can build a scene from Tesseract
  line regions if OCR is configured.
- Matches by id or case-insensitive label, with an optional role filter; the
  target must be visible and non-occluded. It clicks the measured element
  center. Missing selectors return 400, missing targets 404, and unavailable
  scene/OCR or input backends return typed 503 errors.

### Wait for text

`POST /api/v1/rpa/wait_for_text`

```json
{"text": "login:", "timeout": 20, "interval": 1, "mode": "auto"}
```

- Captures real frames and runs the configured Tesseract binary repeatedly.
  Matching is case-insensitive and checks for a substring in OCR output.
- `timeout` is bounded to 0–60 seconds; `interval` is bounded to 0.1–5 seconds.
  The controller proxy allows up to 65 seconds for the bounded node operation.
- `auto` and `gui` use Tesseract. `mode: "bios"` remains unsupported here and
  returns a typed 400; the bitmap marker fallback is specific to `enter_bios`.
- Returns `found:false` on timeout and the actual OCR text and frame metadata
  when found. Missing Tesseract and capture/OCR failures stay typed errors.

### Read screen

`GET /api/v1/rpa/screen?mode=auto&console=Console_0&regions=true`

- Uses Tesseract on one real captured frame and returns `text`, `full_text`,
  dimensions, and source identity. By default `text_regions` is empty to
  preserve the existing plain-text path; `regions=true` returns measured line
  boxes from Tesseract TSV output.
- `mode=auto|gui` selects the Tesseract path. `mode=bios` is rejected; bitmap
  BIOS OCR and bitmap BIOS text regions are not provided by this route.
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
  - `RPA_IMPLEMENTED_SURFACES` with `supported:true` for implemented RPA
    endpoints, including `rpa.click_element`, `rpa.set_boot_usb`, and the
    bounded `rpa.script` subset;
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
for either bounded 60-second operation. It also proxies `click_text`,
`click_element`, `enter_bios`, `set_boot_usb`, and the bounded script route.
`POST /api/v1/nodes/{id}/rpa/click_element` requires controller write scope,
validates that the request is a JSON object, then forwards it to the node; typed
node errors pass through.

Focused controller compatibility tests in `ozma-node/src/controller_compat.rs`
include `rpa_click_element_matches_by_id_and_label_and_handles_missing`,
`rpa_click_element_returns_503_without_input_sink_or_scene`,
`rpa_script_executes_click_element_against_scene_provider_and_input_sink`,
`rpa_script_supports_wait_for_any_text_screenshot_ocr_and_set_boot_usb`,
`rpa_set_boot_usb_navigates_bios_boot_order_and_saves`,
`rpa_set_boot_usb_returns_503_when_backends_unconfigured`, and
`rpa_enter_bios_uses_bitmap_fallback_when_ocr_unavailable`. These tests use
fake capture/input/OCR backends; they do not establish live firmware
compatibility. Controller forwarding, write-scope enforcement, malformed-body
rejection, and typed error passthrough are covered by
`test_rpa_click_element_proxy_forwards_body_and_preserves_typed_errors`,
`test_rpa_click_element_rejects_malformed_or_non_object_json`,
`test_rpa_click_element_requires_write_scope`, and the click_element entry in
`PROXY_CASES`.

## Remaining gaps

- **Script engine:** only the bounded command subset is ported. Screenshot file
  writes, unknown commands, and arbitrary script execution remain unsupported;
  BIOS boot-order automation is available through the bounded `set_boot_usb`
  command. Scripts are capped at 64 commands and 16 KiB, with 1024 typed
  characters and 60 seconds cumulative wait.
- **Text waits/click:** `wait_for_text` and `wait_for_any_text` poll Tesseract
  with hard timeout, input-size, and interval bounds. `click_text` uses TSV word
  boxes merged into line regions. Bitmap BIOS mode remains unsupported for the
  wait endpoints. `click_element` supports scene id/label matching and OCR
  fallback; it does not provide general OS-wide element discovery.
- **Screen read:** Tesseract text and optional measured TSV line boxes are
  available. Bitmap/VGA-font BIOS OCR and bitmap BIOS text boxes remain
  unavailable for screen reads.
- **BIOS automation:** `enter_bios` confirms common setup markers using
  Tesseract and can fall back to configured bitmap/pixel/contrast markers.
  `set_boot_usb` navigates BIOS boot-order menus with OCR/HID and is heuristic;
  success depends on the firmware UI matching the supported navigation logic.
- **OCR portability:** requires `tesseract` plus `eng` traineddata on the node.
  Nodes without it report `rpa.ocr-unavailable`.
- **Registration capabilities:** the mDNS/registration capability list still
  describes the node at a coarse level; the detailed implemented/unsupported
  split is advertised through `/api/v1/connection.controller_surfaces`.
