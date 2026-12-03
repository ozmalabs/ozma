# Local intent model provenance

- Model: Xenova/all-MiniLM-L6-v2
- Immutable revision: cb3d680149bf9a3209564e1b27ab3bb355b65707
- Source model: sentence-transformers/all-MiniLM-L6-v2
- Model license: Apache-2.0; included as LICENSE (Sentence Transformers v3.4.1)
- Runtime: onnxruntime-web 1.22.0, using the default SIMD-threaded WASM-only artifacts (not the larger JSEP/WebGPU/WebNN build). Both runtime files are SHA-256 checked against the package contents.
- Quantization: upstream ONNX int8 artifact; no local quantization/conversion.
- Fetch/build: run `npm ci` then `npm run fetch:intent-model`; this script verifies SHA-256 before writing assets.
- Inference is configured for local WASM only. Prompts are not sent to a service.

The model artifact is pinned and checksum-verified. A 2026-12-03 browser smoke on a Ryzen 9 5900X Linux workstation measured 1.14 s cold preview, 5.6 ms warm median, 24 concurrent calls in 157 ms, and an approximate 248 MB renderer/browser-process-tree PSS increase. This is one high-end workstation measurement using a hand-authored phrase smoke set, not a supported-device benchmark or calibrated quality study.
