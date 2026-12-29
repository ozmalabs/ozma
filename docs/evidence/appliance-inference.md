# A6 — synthetic CPU reference (fixture)

Replay from the repository root on Linux, without capture, sound output, model downloads or services:

```sh
.venv/bin/python -m pytest -q tests/test_appliance_inference.py
python3 -m scripts.benchmark_appliance_inference
```

The first command passed 11 tests. The second prints the corpus parameters and budgets before running, then the measurements; a budget failure exits nonzero. This is an in-process admission fixture, with one shared Slot per provider, no production W1 integration or published appliance capability.

## Protocol and results

Reference: AMD Ryzen 9 5900X, x86_64 Linux, CPython 3.12.3, standard library only. CPU offer: local `detect-tone`, `goertzel-1000hz` version `1`, mono signed 16-bit little-endian PCM at 16 kHz, 320 samples per frame. Offer lifetime 30 s, lease 20 s capped at offer expiry. Measured scope: one stream at 50 frames/s for 10 s per condition. No higher capacity inferred.

Seed 606; repeat the same 500 generated frames per condition. Each five-frame group contains one 1 kHz positive and four negatives (noise only, 440, 950 and 1050 Hz). Peak sinusoid amplitude drawn from 1500–8000, additive uniform integer noise ±500. Each positive frame counts as one event. Concurrent playback mixes two synthetic tracks in a separate thread to an in-memory discard sink; no acoustic mixing into the input. Idle means no fixture playback worker. No people or captured audio involved.

| Metric | Pre-run budget | Idle | Concurrent playback |
|---|---:|---:|---:|
| TP / FP / FN | descriptive | 100 / 0 / 0 | 100 / 0 / 0 |
| Precision / recall | each ≥0.98 | 1 / 1 | 1 / 1 |
| Observed false triggers/h | 0 | 0 | 0 |
| p50 latency (ms) | ≤2 | 0.1593 | 0.1773 |
| p95 latency (ms) | ≤5 | 0.2815 | 0.7004 |
| Dropped frames | 0 | 0 | 0 |
| Process peak RSS (KiB) | ≤65536 | 55396 | 55396 |
| Playback frames | ≥495 when enabled | — | 500 |
| Python socket audit events | 0 | 0 | 0 |
| Package throttling count Δ | descriptive | unavailable | unavailable |
| Package energy Δ (µJ) | descriptive | unavailable | unavailable |
| Budget result | | pass | pass |

Nearest-rank latency runs from scheduled frame readiness through classification, including scheduling delay, excluding acquisition. Results ≥20 ms late are discarded. RSS is the process high-water mark shared across both runs. The package throttle counter was absent and energy counter unreadable. False triggers/h scales the observed count by 3600/10; this short run cannot establish a long-term rate. The offline audit hook blocks Python socket operations; tests also trap socket creation and DNS during failures. This covers the fixture paths, not system-wide traffic.

## Sanitised cases

| Case | Parent ID | Runtime/SDK/provider refs | Model/firmware | Audience/grant | Preconditions | Expected | Observed effect | Recovery | Evidence level | Residual | Next owner |
|---|---|---|---|---|---|---|---|---|---|---|---|
| detect-tone / CPU idle | D1/W1/P4 | controller/appliance_inference.py, CPU | v1 above | synthetic local only | free slot | meet budgets | pass, observation only | stop releases | fixture | short corpus | W1 |
| detect-tone / CPU concurrent | D1/W1/P4 | scripts/benchmark_appliance_inference.py | v1 above | synthetic local only | mixer active | meet budgets | pass; second lease refused in test | stop/restart invalidates old lease | fixture | no speaker or thermal qualification | W1 |
| detect-tone / appliance | D1 | simulated fixed event, model, general compute | unknown / v1 request / unknown | synthetic local only | inaccessible | deny | unavailable; availability flag alone also insufficient | require verified adapter | fixture | no supported appliance measured | D1 |
| detect-tone / remote | P4 | simulated remote | v1 request | local-only or missing separate grant | no network | deny | denied; even separately granted has no adapter | no fallback | fixture | no live remote route | P4 |
| detect-tone / CPU failure | W1/P4 | tests/test_appliance_inference.py | v1 | revoked or local only | expiry, bad frame or provider error | fail closed | slot released, no socket calls | fresh lease and grant | fixture | no persistent scheduler | W1 |

Operation, format and model/version mismatches fail admission. Notification and action each require their own policy decision; the detector cannot dispatch either. Real audio remains gated on A4 and consent. Always-on listening, hardware playback, appliance benchmarks and release qualification remain out of scope.
