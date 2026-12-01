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
| ONNX Runtime WASM SIMD threaded JSEP | 21,872,216 bytes |
| ONNX Runtime JSEP loader | 44,677 bytes |

Model SHA-256:
`afdb6f1a0e45b715d0bb9b11772f032c399babd23bfc31fed1c170afc848bdb1`.
Model, tokenizer vocabulary, and license provenance are recorded alongside
the assets under `controller/ui/public/models/intent/all-MiniLM-L6-v2/`.
The upstream model is Apache-2.0 licensed. The runtime package is
`onnxruntime-web` 1.22.0.

The production build currently emits a 465.36 kB Setup page chunk (127.54 kB
gzip) and a 21,872.22 kB JSEP WASM asset (5,137.01 kB gzip). This build output
is a packaging measurement, not a browser latency or target-device benchmark.
First-load time, per-preview latency, memory use, output quality, and threshold
calibration still need measurement on the supported alpha hardware and
representative phrases.
