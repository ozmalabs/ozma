# Local intent model provenance

- Model: Xenova/all-MiniLM-L6-v2
- Immutable revision: cb3d680149bf9a3209564e1b27ab3bb355b65707
- Source model: sentence-transformers/all-MiniLM-L6-v2
- Model license: Apache-2.0; included as LICENSE (Sentence Transformers v3.4.1)
- Runtime: onnxruntime-web 1.22.0, installed from the exact package version in package-lock.json.
- Quantization: upstream ONNX int8 artifact; no local quantization/conversion.
- Fetch/build: run `npm ci` then `npm run fetch:intent-model`; this script verifies SHA-256 before writing assets.
- Inference is configured for local WASM only. Prompts are not sent to a service.

The model artifact is pinned and checksum-verified. Browser startup, latency, memory, and output-quality calibration have not been measured on target hardware.
