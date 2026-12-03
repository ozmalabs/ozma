# Setup intent preview

The Setup page now uses a local MiniLM sentence encoder to rank only the
built-in routing intent catalog entries that are also present in the live
`GET /api/v1/routing/intents` response. Its fixed examples are limited to
`control`, `preview`, `observe`, and `desktop`; model text cannot create an
intent, route, device ID, or action. Missing assets, initialization errors, and
inference errors use the existing local rule preview.

The preview applies an explicit conservative acceptance rule: cosine
similarity must be at least **0.48**, and the winning candidate must exceed the
runner-up by at least **0.055**. Below either threshold, it reports uncertainty
and makes no intent suggestion. These are initial engineering thresholds, not
empirically calibrated confidence probabilities; calibration against a
representative alpha phrase set and target hardware remains outstanding.
Device mentions are resolved separately and deterministically: a complete,
case-insensitive graph device name must occur as a phrase in the input, and it
must match exactly one current graph device. No fuzzy match, invented ID, or
device auto-selection is performed.

Typing does not change the selected goal or computer, check route feasibility,
request permissions, or start a session. The input is debounced. Inference uses
the local ONNX model and locally served WASM runtime; it makes no external
requests and does not send prompt text to a server. Static same-origin asset
requests are needed to load the packaged files.

## Reproducible packaging

From `controller/ui` after checkout, run:

```sh
npm ci
npm run fetch:intent-model
npm run build
```

`fetch:intent-model` downloads from immutable model revision
`cb3d680149bf9a3209564e1b27ab3bb355b65707`, verifies SHA-256 for every model
file, and copies the ONNX Runtime WASM files from the exact `onnxruntime-web`
version pinned in `package-lock.json`. The build's `prebuild` validation checks
required files and hashes, so a release build fails clearly if packaging was
skipped or files changed. `verify:intent-assets` runs that validation alone.
No runtime CDN or remote-model fallback is configured.

Current checked-in artifact sizes:

| Artifact | Size |
| --- | ---: |
| `model_int8.onnx` | 22,972,370 bytes |
| `vocab.txt` | 231,508 bytes |
| ONNX Runtime WASM SIMD threaded (WASM only) | 11,210,254 bytes |
| ONNX Runtime loader | 20,856 bytes |

Model SHA-256:
`afdb6f1a0e45b715d0bb9b11772f032c399babd23bfc31fed1c170afc848bdb1`.
The WASM runtime SHA-256 is
`71aef04959c5c1b6de461b6538e2058e306610034a85aad2742d0c7fd4533fe4`; its
loader SHA-256 is
`30dd851d9c00622940500f71ddd2ff8820c5cb65270816080175b958705385a8`.
Model, tokenizer vocabulary, and license provenance are recorded alongside
the assets under `controller/ui/public/models/intent/all-MiniLM-L6-v2/`.
The upstream model is Apache-2.0 licensed. The runtime package is
`onnxruntime-web` 1.22.0.

The WASM-only SIMD-threaded runtime is used because the preview selects only
the WASM execution provider; this avoids packaging the larger JSEP build. The
production build emits an approximately 11.2 MB WASM runtime rather than the
21.9 MB JSEP runtime.

**Developer workstation smoke (2026-12-03):** On a Linux system with an AMD
Ryzen 9 5900X, headless Chromium measured about 1.14 seconds for model startup
and the first preview, 5.6 ms warm median, and 8.1 ms warm p95. A hand-authored
set of eight obvious intent phrases and four unsupported phrases produced the
expected result for all 12; 24 concurrent preview calls completed in 157 ms.
The Chromium renderer/browser process-tree PSS increased by about 248 MB from
a blank page to the loaded model preview. This is an approximate, browser-wide
measurement on a high-end workstation, not an attribution to model weights or
a supported-device result.

Target alpha hardware, first-load time, memory, a representative phrase set,
output quality, and confidence-threshold calibration still need validation.
