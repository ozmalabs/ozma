# CPU intent benchmark · 2026-12-28

See [how people ask for routing changes](research.md) for the 2026-12-29
public corpus analysis, KVM examples and Chromium stream regression tests.

![Dependencies rendered from the executable DAG with Graphviz](dag-preview.png)

`run.py` reads [the draw.io DAG](benchmark.drawio) and executes its topological
order. Inference branches run sequentially to limit contention. [Summary](results.md)
and [per-request traces](results.json) cover all 24 [fixtures](cases.json).
No live graph, device activation, permissions check or production integration.

## ONNX and clause comparison · 2026-12-29

[Traces](edge_results.json) compare classification-only ONNX exports with the
PyTorch API on 58 text/device pairs, then compare native ONNX Runtime with
single-thread WASM in Node. These are label agreement checks, not correctness.

| Variant | Model MB | Changed vs PyTorch | WASM vs native changes | Native / Node peak MiB |
|---|---:|---:|---:|---:|
| FP32 | 284.7 | 0 | 0 | 641 / 1381 |
| MatMul + Gather INT8 | 87.4 | 48 | 45 | 518 / 675 |
| Gather INT8 | 137.5 | 0 | 0 | 472 / 822 |
| FP16 storage | 142.9 | 0 | 0 | 751 / 1347 |
| Compact: Gather INT8 + FP16 storage | 94.1 | 0 | 0 | 710 / 783 |

Reject the MatMul INT8 build. For minimum native peak memory use Gather INT8;
for download size test compact. The latter shifts winning confidence by up to
0.036. Its raw text JS check matched all reference token IDs, label positions
and winning labels at a median 83.8 ms. No browser UI or ARM measurements.

The clause experiment combines a small English splitter, extra grammar cues,
and atomic rejection of incomplete or repeated bindings. It uses exact
single-word device names. Compact + clauses got 24/24 original, 28/30 second
set, 16/20 [transfer](transfer.json), with zero extra HID cases. The transfer
set was written by the same author before these edits. Whole-request compact
got 7/20 there with three extra HID cases. The six misses across all splits
were abstentions. This is preview research; never use it to authorise a route.
Average selective times of 6.83/8.42/9.62 ms include requests skipping the model.

From this directory with the environments below, the following reproduces the
export, evaluation and experimental archive. `INTENT_EDGE` defaults to
`/tmp/opencode/intent-edge`. The ZIP contains data and a checksum manifest;
the host supplies tokenization logic and runtimes. It is unsigned and uninstalled.

```sh
uv pip install --python "$MODEL_PYTHON" onnx==1.24.0 onnxscript==0.7.2 sentencepiece==0.2.3
HF_HUB_OFFLINE=1 OMP_NUM_THREADS=4 "$MODEL_PYTHON" export_edge.py
PYTHONPATH="$PWD/../../../ocelot/.venv-ozma/lib/python3.13/site-packages" "$MODEL_PYTHON" edge_bench.py
npm install --prefix /tmp/opencode/intent-edge-js --ignore-scripts @huggingface/tokenizers@0.3.0
NODE_PATH=/tmp/opencode/intent-edge-js/node_modules node text_wasm.mjs compact
python3 edge_pack.py
```

## Live selective inference follow-up · 2026-12-29

[selective.py](selective.py) runs Ocelot first and actually invokes GLiNER
classification only when a named request has no complete proposal. Both run
in one process. This follow-up uses the same four profiles, adds composition
of video/audio/input cues in the grammar and drops the unused extraction heads
from the request schema. It measures a separate path from the original DAG.

| Set | Scoped lexical | Composed lexical | Live FP32 | Live linear INT8 | Post-hoc guard, both |
|---|---:|---:|---:|---:|---:|
| Original | 20/24 | 22/24 | 24/24 | 24/24 | 24/24 |
| [New wording and names](validation.json) | 18/30 | 20/30 | 21/30 | 22/30 | 23/30 |

The second set is a same-author development check, including two near repeats
of the original failures. Both precisions incorrectly suggested desktop on Cedar
for “Watch Cedar and control Hazel” when Hazel was unknown. FP32 also lost
“without sound”. The separate `guarded` column in [the traces](selective.json)
rechecks the same outputs after adding explicit vetoes for these cases. Both
then abstained on seven valid requests; neither suggested extra HID. These
token rules cover only a few clause forms. Do not use them for authorisation.

On the second set, 19/30 requests triggered 24 model calls. Request mean/p95
was 23.72/59.84 ms FP32 and 16.65/42.97 ms INT8. Times include grammar and
conditional inference, excluding model setup and the post-hoc guard. Single
pass, no streaming load. Warm cache verification and setup took 3.69/3.82 s.
Dynamic INT8 linear layers reduced serialized state from 295.7 to 222.4 MB;
peak process RSS was 1059/1060 MiB. Both paths load the original FP32 weights.
The PyTorch dynamic quantization API is deprecated. No compact installer or
native INT8 package was produced.

From this directory after setting up the environments below:

```sh
PYTHONPATH="$PWD/../../../ocelot/.venv-ozma/lib/python3.13/site-packages" "$MODEL_PYTHON" selective.py
../../../ocelot/.venv-ozma/bin/python -m unittest test_probe
```

## Original DAG findings

The original grammar accepted wrong-device input on both reversed-role Kai
cases and one GLiNER case. After seeing this, we added a second grammar with
token evidence scoped by `while`, one named device per clause and recognition
of `controlling`. We kept the first results. These are exploratory comparisons
on the same data. The clause change is deliberately narrow and cannot establish
safety for other conjunctions, negations, aliases or unsupported constraints.

Scoped lexical rules alone got 20/24. Replaying GLiNER only on unresolved named
requests got 22/24 (14/16 positive, 8/8 abstain), with 10 model calls by request
and 37.8 ms median on that subset. Two mismatches remained: `see and hear`
became preview, and `show ... and let me type` became control only. GLiNER's
`action targets device` relation list was empty throughout. The useful result
here is per-device classification with exact known names. Test new device names,
multiple conjunctions and withheld phrasing before considering packaging.

## Reproduce on Linux

From this directory, use a Python environment with Ocelot's native `substrate_rs`
binding (here `../../../ocelot/.venv-ozma/bin/python`), Node with the controller UI
dependencies and packaged assets installed, and llama.cpp `llama-server` b13743.
Review the LFM Open License for LFM3 before running. First execution downloads
the five pinned packs in `weights.py` and verifies sizes and hashes against
the upstream manifests. Use a private `INTENT_CACHE` directory for reuse.

```sh
uv venv --python 3.13 /tmp/opencode/intent-cpu
export MODEL_PYTHON=/tmp/opencode/intent-cpu/bin/python
uv pip install --python "$MODEL_PYTHON" --torch-backend cpu 'torch==2.16.0' 'gliner2[local]==2.2.2' 'transformers==5.27.1' 'onnxruntime==1.32.0' 'numpy==2.5.5' 'tokenizers==0.23.3' 'psutil==7.2.2'
export LLAMA_SERVER=/tmp/opencode/intent-llama/llama-b13743/llama-server
../../../ocelot/.venv-ozma/bin/python run.py
../../../ocelot/.venv-ozma/bin/python -m unittest test_probe
```

## Reading the scores

- Exact requires every named device's profile to match. `{}` means abstain,
  including unsupported constraints, unknown names and blocked input. The third
  fixture field optionally names the device without HID. Extra HID counts cases
  proposing control or desktop on any target without that expected permission.
- The Rust grammar evaluates a small set of benchmark productions. The lexical
  branch has no upstream model; its raw and final columns are identical. This
  isn't a test of the entire Ocelot agent. The host rejects incomplete proposals.
- Five downloaded models get one question per known device in the request.
  MiniLM uses the original single-target UI logic in Node. GLiNER uses the joint
  schema, GLiClass and Kai use top logits, and both GGUF models use constrained
  JSON with thinking off. This differs from BotPsy's published thinking setup.
- Ryzen 9 5900X, Linux, four inference threads (one for WASM). Warm wall time
  excludes initial request and no-known-device rows. Peak RSS covers the model
  process or llama-server, excluding the separate Ocelot host. Scoped rows reuse
  saved predictions. Replay timing sums branch times with warm models; the near
  zero median reflects skipped calls. No streaming load or ARM measurements.
