# Resident pure-function host (D6/D8/D9): `truncateStart`

This directory isolates the published diff layout helper
`truncateStart` from
`/tmp/opencode/claude-code-bench/mods/diff/hooks/views/layout/truncate-start/truncate-start.ts`
at Claude Code revision `c0b4966359f4063b7c3fbf190e8fa3aa31c10c60`.
It is an owned compatible pure-function host: `truncate.mjs` implements the
same width tables and `truncateStart` behavior without importing the upstream
module, and `native/` is an owned Rust Node-API addon.

No kernel, Claude CLI, upstream checkout or test suite file was modified.
The upstream entry hash is `2911afe9…67bdb` (matches the kernel report); the
kernel generated hash `29109813…9f248` is unchanged; `git -C
/tmp/opencode/claude-code-bench status --porcelain` was empty.

## What was built

- `truncate.mjs`: owned JS `cellWidth`, `chargedWidth`, `truncateStart`.
  Matches upstream JS strings including unpaired UTF-16 surrogates and
  non-integer/NaN/Infinity budgets.
- `native/src/lib.rs`: dependency-free Rust cdylib exporting Node-API
  `napi_register_module_v1`:
  - `truncate(text, cells)` — N-API UTF-16 string input, new JS string output.
  - `truncateBorrowed(input: Uint8Array, cells, output: Uint8Array)` — borrows
    the input typed buffer in place; returns `>=0` bytes written to `output`,
    `-1` for invalid UTF-8/capacity, or `<= -2` for a borrowed result of
    length `-value - 2`.
  - `truncateShared(data, offsets, cells, output, outOffsets, outLengths,
    dataLengths)` — one batch call over shared UTF-8/typed-array
    representations, with the same borrowed/owned result encoding.
- `worker.mjs`: line-delimited JSON worker for `run` / `reset` / `state` /
  `mutate` / `shutdown`; module/addon acquisition is measured before the
  `ready` frame. Persistent sessions keep the process and explicitly reset
  session state and reused native buffers.
- `reference.mjs`, `parity.mjs`, `microbench.mjs`, `workload.mjs`.
- `run.py`: orchestrates reference generation, esbuild bundling of the
  upstream TS closure for Node, parity checks, microbenchmarks, fresh/persistent
  sessions, PSS sampling, isolation probes, and evidence output.
- `lint.py`: style/toolchain checks plus evidence invariant validation.
- `evidence/report.json`, `reference.json`, `parity-{node,bun}.json`,
  `microbench-{node,bun}.json`, `lint.json`.

## Parity, isolation and reset

The runner generates the same 512-case saved workload as the kernel
experiment (seed `0x5c6`, output bytes 23,035; dump digest
`99cdcb303b5d461928380d76d8970a36050b974c2f6ff3dfef0637878b5fc132`) plus an
unseen 512-case workload (seed `0x98133`, digest `8eef5c9f…5fa47`).
The unmodified upstream TS via Bun and the esbuild bundle via Node produced
byte-identical dumps for both workloads.

Parity vectors contain 1,364 normal cases (both workloads, boundary code
points, emoji/fullwidth/combining marks, random strings including lone
surrogates) and 48 unsupported-budget cases.

| Check | Node | Bun |
|---|---:|---:|
| Owned JS matches upstream (normal) | 1,364 / 1,364 | 1,364 / 1,364 |
| Native string / borrowed / shared matches (valid scalar + supported budget) | 1,263 / 1,263 each | 1,263 / 1,263 each |
| Lone-surrogate cases: owned matches, native rejects | 101 / 101 | 101 / 101 |
| Unsupported budgets: owned matches, native rejects | 48 / 48 | 48 / 48 |
| Invalid UTF-8 / short output / shared invalid UTF-8 rejected | yes | yes |
| Saved & unseen workload digests match owned/native/reference | yes | yes |
| Node-API addon supported | yes | yes |

All six configs (`node-js`, `node-native-string`, `node-native-shared`,
`bun-js`, `bun-native-string`, `bun-native-shared`) passed fresh vs persistent
digest parity. Isolation probes per config verified: fresh baseline state is
clean; `mutate` makes a marker, call count, scratch buffers and (native-shared)
held output observably dirty; `state` observes that mutation; `reset` restores
the exact fresh baseline; a post-reset run matches the reference digest and
`reset` is clean. For native-shared, the reused output buffer's tail is zero
on every session and after reset, and all warm/cold runs report `tail_zero`.

## Session timing and memory

The tables below describe the initial run. The current [evidence](evidence/report.json)
was refreshed after adding ordinary ArrayBuffer and non-overlap checks. Its
fresh / persistent medians (ms) are Node JS 70.56 / 21.99, string 51.90 / 10.48,
batch 44.81 / 4.22; Bun JS 47.74 / 16.84, string 61.35 / 10.87, batch
49.36 / 3.56. Shared here means synchronous views within a trusted process;
concurrent writes and SharedArrayBuffer are outside the contract.

Medians over 5 fresh sessions and 5 warmed persistent cycles (saved/unseen
alternating), milliseconds unless noted. Fresh total includes process
startup, module/addon acquisition, workload run/digest pass, shutdown and exit.
Persistent cycle includes run/digest and explicit reset plus pipe round trips;
`cold` is the first persistent session (before warm timings). PSS is sampled
from Linux `/proc/<pid>/smaps_rollup`; idle PSS is after acquisition and
settling.

| Config | Fresh total | Startup ready | Persistent cycle | Cold cycle | Run round trip (pers / fresh) | Reset | Idle PSS KiB | Peak PSS KiB | Fresh PSS KiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| node-js | 70.27 | 29.92 | 21.76 | 32.51 | 21.56 / 33.01 | 0.23 | 39,205 | 49,698 | 48,292 |
| node-native-string | 54.36 | 29.69 | 12.10 | 16.19 | 11.85 / 16.80 | 0.25 | 39,624 | 49,160 | 45,246 |
| node-native-shared | 47.36 | 31.82 | 4.24 | 6.89 | 3.88 / 7.91 | 0.22 | 39,625 | 45,961 | 44,195 |
| bun-js | 46.40 | 15.16 | 17.62 | 29.45 | 17.44 / 29.12 | 0.17 | 22,358 | 46,394 | 44,938 |
| bun-native-string | 60.97 | 37.84 | 11.68 | 14.22 | 11.44 / 16.27 | 0.14 | 32,314 | 52,030 | 43,351 |
| bun-native-shared | 54.37 | 39.32 | 3.46 | 6.56 | 3.15 / 7.86 | 0.19 | 32,319 | 42,547 | 36,710 |

Acquisition findings: Bun starts faster on the JS host (~15 ms ready vs
Node ~30 ms here), but Node loads the Node-API addon in ~1 ms while Bun takes
~23–24 ms (`worker.acquire.addon_ms`; microbench `addon_require_ms` ~0.93 ms
Node vs ~23 ms Bun). Node-API loading also raised Bun RSS by ~10.3 MiB in the
microbench snapshot versus ~0.38 MiB for Node. Fresh process totals therefore
include a substantial per-session acquisition cost; persistent amortizes it
over sessions. Raw per-session samples and worker-reported `load_ms`,
`run_ms`, `digest_ms` and `total_ms` are retained in `evidence/report.json`.

## Shared representation costs and in-process microbench

Workload: 512 saved cases, 40,769 UTF-8 text bytes, nominal JS UTF-16
representation 69,616 bytes, own output bytes 23,035 (101 borrowed/fits, 411
owned/truncated). Shared buffers held in the addon host: 95,895 bytes
(data buffer with framing + cells/offsets/lengths/output/result arrays) and 512
typed-array views. Building/parsing it took ~1.20 ms Node / ~0.66 ms Bun
(parse+string decode), 0.31 / 0.075 ms for views, 0.27 / 0.12 ms to encode
strings to a contiguous UTF-8 copy. Approximate RSS deltas from the
representation snapshot were 0.19 MiB Node / 0.38 MiB Bun; heap-used delta
~0.30 MiB Node. These are runtime-reported snapshots, not allocation traces.

In-process median ns/op (`repeat=64`, 5 passes after warmup):

| Arm | Node ns/op | Bun ns/op |
|---|---:|---:|
| owned JS strings | 1,188 | 924 |
| native string API | 501 | 569 |
| native borrowed typed buffer (per call) | 228 | 291 |
| native borrowed + JS decode | 422 | 485 |
| native shared batch | 153 | 144 |

Byte-accounting model per op from this workload:

- JS owned: 0 input copy; fitting results reuse the original string identity,
  truncated results allocate one string (~31.60 result bytes/op).
- Native string API: N-API copies ~135.97 UTF-16 input bytes/op and creates a
  ~44.99-byte UTF-8 JS string/op; identity is not preserved.
- Native borrowed / shared batch: 0 input bytes copied per call (borrowed
  in place); only truncated results write out (~31.60 bytes/op); fitting
  results are returned as a negative length and copy nothing. Decoding to JS
  strings costs ~44.99 decoded bytes/op.
- The shared batch API amortizes JS-to-native crossing: ~153/144 ns/op vs
  ~228/291 ns/op for per-call borrowed on this workload.

## Reproduction

From the workspace root (defaults already point at the supplied paths):

```sh
python3 ozma/scripts/intent_pilot/claude_bench/resident/run.py
python3 ozma/scripts/intent_pilot/claude_bench/resident/lint.py
```

`run.py` builds the Rust addon offline into `/tmp/opencode` (no crate
dependencies), bundles the upstream TS closure with the supplied esbuild into
a temporary directory, runs the checks, and writes `resident/evidence/*.json`.
Useful overrides: `--upstream`, `--node`, `--bun`, `--esbuild`, `--addon-dir`,
`--target-dir`, `--evidence`, `--skip-build`. `lint.py` runs
`py_compile`, `ruff`, `node --check`, `cargo fmt --check`, `cargo clippy -D
warnings`, `cargo test`, upstream git cleanliness, and evidence invariants.
Final `lint.json`: `all_ok: true`.

## Limits

- The native addon contract is valid UTF-8 / Unicode scalar text and a
  nonnegative integer uint32 cell budget. Lone UTF-16 surrogates and
  negative/NaN/Infinity/fractional/out-of-range budgets are rejected by the
  native methods rather than silently replaced; the owned JS module matches
  upstream on those excluded domains.
- Native string results are always fresh JS strings (no identity preservation);
  borrowed/shared buffer APIs require callers to own and interpret shared
  byte buffers and lifetime bounds.
- This is only the pure `truncateStart` helper and its width tables, outside
  the diff CLI, rendering, hook validation, policy modules, upstream test
  suite, and browser/DOM hosts.
- Fresh sessions pay cold-runtime/JIT startup per process; persistent warm
  sessions are warmed by the cold session and pay explicit reset plus pipe
  round trips. Medians do not isolate JIT warmup from process reuse.
- PSS is sampled approximately every 1 ms and short peaks may be missed;
  worker memory/heap counters are runtime-reported approximations. Shared
  representation copy figures are nominal byte accounting, not allocator
  traces; the addon has no allocation counter.
- Node-API support is demonstrated on this host's Node 20.5.1 and Bun 1.5.0
  only; no other runtime, architecture or wasm claim is made.
- Single-host measurements with raw samples saved; no cross-host statistical
  claim is made.
