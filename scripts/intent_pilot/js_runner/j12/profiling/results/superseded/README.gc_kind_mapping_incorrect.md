# J12 profiling of the embedded Node 24 Copilot 1.0.63 terminal

This directory contains the **profiling-only** part of J12. It does not
implement a memory-relief policy, change native backing, edit prompts or
compaction, or claim a timing or throughput result. All evidence is aggregate
and sanitized; no raw heap snapshot, raw CPU profile, JS source text, filesystem
path or prompt text is saved.

The actual application path is the unchanged official `npm-loader` entry run by
the embedded Node 24 host, with optional native packages omitted. The PTY root
is the loader process; it spawns the actual embedded-Node application child
(the official direct entry) for the terminal session. Both processes are
instrumented and separated in the evidence; verification and primary profiling
attribution use the **application child**.

## Files

| Path | Purpose |
| --- | --- |
| `preload.cjs` | Opt-in preload (`J12_PROFILE_OPT_IN=1`) using local Node APIs only: `perf_hooks` `PerformanceObserver('gc')`, `v8` heap and heap-space statistics, `process.memoryUsage()` external/array-buffer memory, `monitorEventLoopDelay`, and local in-process `node:inspector` `Session.connect()` CPU profiler. Reduces raw profiles immediately to fixed categories, family labels and numeric call-frame positions. |
| `run_profile.py` | Orchestrator. Loads the unchanged `../../session/newer/pty_engine24.py`, re-executes itself in `unshare -Urn` with loopback only, injects the preload via `NODE_OPTIONS` into the actual PTY child, writes private pid-scoped probe aggregates in a temporary directory, verifies the loader and application child, deletes temporary files, builds and sanitizes the report. |
| `tests/fixtures/workload_app.js` | Synthetic fixture with prompt/source sentinels and controlled JSON, string, regex, array, buffer, crypto and GC work. |
| `tests/test_profiling.py` | 11 tests: inert opt-in control, active-probe verification in the correct process, pid-scoped probe files, sanitizer negative controls, generated-report parity/process/memory/CPU/pin checks. Runs in a private user/network namespace. |
| `results/j12_profiling_report.json` | Sanitized report from 32 default turns and 32 `--optimize-for-size` turns, each with 1000 synthetic lines per reply. |
| `results/tests.txt` | Test run output (`11 tests`, `OK`). |

Nothing outside this directory was edited. The unchanged sibling
`session/newer/pty_engine24.py` and the installed official package tree are
hash-pinned before and after the run.

## Reproduction

The prerequisites are the same as the sibling `session/newer` harness: Linux
x86-64, Python 3 with `pexpect` and `psutil`, util-linux `unshare` with
unprivileged user/network namespaces, the existing embedded Node 24 `ozma-js`
host, and the official Copilot 1.0.63 package installed with optional packages
omitted.

```sh
cd ozma/scripts/intent_pilot/js_runner/j12/profiling
python3 run_profile.py --turns 32 --lines 1000 --sample-ms 200 --segment-ms 500
python3 tests/test_profiling.py
```

`run_profile.py` validates package file hashes, package version/tree integrity,
engine version and the runner/preload hashes; creates disposable homes under
`unshare -Urn`; uses the synthetic loopback Anthropic Messages model from
`pty_engine24.py`; uses session-only folder confirmation and no tool grants;
sends `/exit`; requires clean exit, exact markers and request/response
accounting; removes private temporary files; and refuses fewer than 30 turns per
arm.

## Probe targeting and verification

The first development attempt exposed only the PTY root process. It showed the
loader waiting/idle while the terminal output came from a separate application
child, so that attempt was rejected and no claim was based on it. The final
preload writes a pid-scoped private file per process (`J12_PROBE_DIR`) and
identifies the application child by:

- parent pid equals the PTY root pid;
- entry script SHA-256 equals the pinned official direct entry;
- executable SHA-256 equals the embedded Node 24 host binary;
- runtime version `v24.22.1`;
- role hints set by the official loader when it spawns the application child;
- preload SHA-256 equals the current `preload.cjs`;
- all probes active in that child: GC observer connected with events, heap
  statistics calls, event-loop-delay enabled, stdout marker hook with observed
  writes and exactly 32 observed turns, periodic sampler started, local
  inspector session connected, profiler started with closed segments and
  samples.

The loader probe is also verified as the PTY root with the loader entry hash
and active probes. Both arms passed: exactly two probe files observed (loader
and application child), distinct loader/app-child pids, all probes active, no
probe errors, and both private probe files deleted after extraction.

## Controlled run summary

Both arms: 32 turns, 1000 synthetic lines per reply, same synthetic loopback
provider settings, clean `/exit` (exit status 0, no signal), 32/32 visible
markers with identical marker-sequence digest, 32 provider requests and 32
server responses, zero extra provider requests, zero compaction events and
monotonic request bytes. The process tree was the expected two processes
(loader plus application child) on every turn.

| Observation | Default | `--optimize-for-size` | Difference |
| --- | ---: | ---: | ---: |
| Sampled peak tree PSS (KiB) | 734,085 | 390,415 | -343,670 (-46.82%) |
| Sampled peak tree anonymous PSS (KiB) | 701,192 | 310,744 | -390,448 (-55.68%) |
| Sampled peak tree RSS (KiB) | 848,172 | 458,008 | -390,164 (-46.00%) |
| Last-turn tree PSS (KiB) | 656,728 | 343,466 | -313,262 (-47.70%) |
| Application-child peak heap used (bytes) | 448,281,640 | 124,140,512 | -324,141,128 (-72.31%) |
| Application-child peak heap total (bytes) | 541,147,136 | 128,708,608 | -412,438,528 (-76.22%) |
| Application-child last heap used (bytes) | 143,871,784 | 99,892,000 | -43,979,784 (-30.57%) |
| Application-child peak external memory (bytes) | 41,488,184 | 41,481,383 | -6,801 (-0.02%) |
| Application-child peak array buffers (bytes) | 1,048,320 | 1,048,320 | 0 |
| Natural GC observer events | 323 | 18,446 | +18,123 |
| — minor / incremental / weak-callback / major | 313 / 5 / 5 / 0 | 17,358 / 544 / 544 / 0 | |

These are one pair of profiling runs with the probe enabled, not a timing
comparison and not a claim about the separate 100-turn or 650-turn memory
targets. Elapsed wall time is intentionally omitted from the report.

Heap-space peaks locate the size-policy change in V8 spaces:

| Heap space (peak used bytes) | Default | `--optimize-for-size` |
| --- | ---: | ---: |
| old space | 269,023,200 | 99,260,872 |
| large object space | 93,336,752 | 17,650,176 |
| new space | 63,555,960 | 7,443,000 |
| trusted space | 10,264,088 | 6,466,040 |
| new large object space | 26,809,256 | 3,357,560 |
| code space | 7,433,792 | 6,496,896 |

## Ownership conclusions

1. **Launcher and terminal application child are distinct ownership
   boundaries.** The PTY root is the npm-loader launcher (peak heap used about
   8.6 MB default and 8.0 MB optimize; mostly idle in CPU-profiler samples).
   The actual terminal application child holds the retained session heap: peak
   heap used 448.3 MB default and 124.1 MB optimize. The whole-tree PSS/RSS
   figures therefore include both processes; representative attribution is to
   the application child.
2. **Retained bytes are concentrated in the V8 JS heap.** Application-child
   peak heap used drops 72.3% under `--optimize-for-size`; decreases are visible
   in old space, large object space, new space and trusted space. Last-turn
   heap used also drops 30.6%, while the per-turn series shows heap growth over
   turns. V8 owns the dominant measured retained representation.
3. **External/native allocations are secondary and policy-insensitive.**
   External memory stays essentially flat at about 41.5 MB in both arms
   (-0.02%), and array-buffer bytes are identical at about 1.05 MB. They are
   small relative to the default V8 heap and do not change with the V8 size
   policy. Native allocations are not the retained growth driver here.
4. **Shared file-backed runtime pages are not private JS retention.**
   Anonymous PSS dominates the tree (peak 701,192 KiB default, 310,744 KiB
   optimize) and changes with V8 heap retention. File-backed PSS is shared
   mapped runtime/package pages; its peak sampled value in the optimize arm
   (90,766 KiB versus 38,898 KiB default) is a shared-page sampling variation,
   while last-turn file PSS is 25,860 versus 32,722 KiB. It is not counted as
   private retained JS memory.
5. **Retaining-edge stop.** No raw heap snapshot was collected, so exact
   per-object retaining edges are not proven from aggregates. The native
   backing eviction gate is therefore **not passed**: no live JS object, native
   backing value or user value was evicted, wrapped or shadow-copied, and no
   runner memory-relief policy was added. The heap evidence establishes V8
   representation ownership and the size-policy effect, not a safe native
   eviction target.

## CPU-profiler attribution and repeated work

The local in-process CPU profiler ran in 500 ms segments; each completed
segment was reduced immediately and the raw profile discarded. The in-flight
segment at process exit is not included. Sample counts are profiling
attributions, not durations or timing claims.

| Application-child CPU-profiler samples | Default | `--optimize-for-size` |
| --- | ---: | ---: |
| Closed segments | 90 | 132 |
| Total samples | 29,659 | 61,812 |
| JS samples (app + Node builtin + other) | 23,891 (80.55%) | 45,341 (73.35%) |
| — application bundle JS | 23,195 | 44,227 |
| — Node builtin JS | 494 | 894 |
| — other JS | 202 | 220 |
| GC samples | 914 (3.08%) | 12,697 (20.54%) |
| Native samples | 1,866 (6.29%) | 1,834 (2.97%) |
| Probe-instrumentation samples | 10 | 18 |
| Idle / program samples | 2,704 / 274 | 1,679 / 243 |

Repeated work (present in at least half of closed segments in both arms) is
concentrated in application-bundle function starts and recurring builtin/API
families. The fixed family labels recurring in both policies include `util`,
`array_ops`, `native_runtime` and `other_script`; the optimize arm also has
`diagnostics` recurrent. Filesystem, module-loader, crypto and stream families
appear only in a minority of segments in this workload. The dominant repeated
source positions are function-start line/column pairs, not per-statement source
lines:

| Application source position (script label: line: column) | Default samples / segments | Optimize samples / segments |
| --- | ---: | ---: |
| `app_bundle: 4948: 7539` | 7,840 / 89 | 7,788 / 131 |
| `app_bundle: 5288: 1785` | 1,347 / 82 | 1,567 / 120 |
| `app_bundle: 5317: 12981` | 1,018 / 80 | 1,842 / 122 |
| `app_bundle: 4954: 7082` | 743 / 79 | 1,083 / 121 |
| `app_bundle: 4968: 46242` | 485 / 76 | 1,019 / 116 |
| `app_bundle: 4968: 47651` | 408 / 63 | 6,781 / 107 |
| `app_bundle: 5318: 462` | — | 1,818 / 121 |

The size policy does not remove repeated work; GC-observer events rise from 323
to 18,446 and the GC share of CPU-profiler samples rises from 3.08% to 20.54%
while JS share falls from 80.55% to 73.35%. This is a profiling observation
about where repeated work shifts, not an elapsed-time claim. No operation was
replaced and no speed or live-release claim is made.

## Profiling diagnostics and limits

- GC was observed naturally with `PerformanceObserver('gc')`; the probe never
  forces GC. `forced_gc_used_by_probe` is false in both arms.
- Event-loop-delay histograms (`monitorEventLoopDelay`, 20 ms resolution,
  converted from nanoseconds to milliseconds) were captured in both arms and
  are present in the JSON as profiling diagnostics only. They are explicitly
  excluded from any timing, latency or throughput claim.
- No raw heap snapshot, raw CPU profile, source text, path, prompt or synthetic
  reply text is in `results/j12_profiling_report.json`. The test suite scans the
  report for forbidden path/marker/source sentinels and verifies no elapsed or
  timing-claim fields are present.
- Results apply only to this pinned Linux x86-64 embedded Node 24.22.1 and
  official Copilot 1.0.63 npm-loader package, 32 synthetic turns per arm, one
  policy pair, and the private network namespace of this runner.
- No credentials, GitHub login, provider API key, bearer token, external
  inference, tool grants or non-loopback network access were used. The work
  directory stayed empty and no trusted folder was persisted.
