# J7-J9 residency experiment (synthetic eager vs lazy viewport)

This directory contains the J7-J9 memory experiment for the existing
`ozma-js` embedded-Node host. It compares:

- **eager JS full history**: all 650 synthetic turns are materialized as JS
  strings in one array, then viewports are sliced from that array.
- **native lazy bounded viewport**: the deterministic transcript is mapped by
  the earlier Rust `session_store` crate (through its unmodified Node-API
  addon); each viewport copies only its bounded set of messages with
  `addon.read(handle, index)` and never holds the full history in JS.

The synthetic scroll experiment is **synthetic only**. It generates code
turns; it does not use Copilot conversation history and makes no Copilot
ownership claim. The separate startup probe uses the real pinned upstream
`@github/copilot/index.js` 0.0.369 `--help` entry only as an external
real-world startup workload on the embedded host; that package is not owned by
this project and was not modified.

No sibling file was edited or committed. The earlier `session_store` crate,
its built addon, and the `ozma-js` host binary were used read-only/unmodified:

- host: `../host/target/release/ozma-js`, SHA-256
  `de9338f1909a9a6e142512913c3134570e93d8a9ff4c9481cf49611a0243e928`
- addon: `../../claude_bench/acquire/session_store/session_store.node`,
  SHA-256 `d40373b5947da7825289909efd89fcadcfecbd163f80bad9aff2ca6509192eef`
  (digest unchanged before/after the run; exported API surface
  `open, append, count, read, meta, stats, close` unchanged)
- transcript builder:
  `../../claude_bench/acquire/session_store/target/release/session-store-build`

## Dataset and method

`generate_dataset.py` deterministically generates 650 turns, each exactly
1000 lines of synthetic TypeScript-like code, then calls the sibling
`session-store-build` binary to create the framed transcript:

| Field | Value |
|---|---:|
| turns / lines per turn | 650 / 1000 |
| payload bytes | 35,181,250 (~33.55 MiB) |
| JSONL input bytes / SHA-256 | 36,662,275 / `1607768d077f50259dece87fd6fd7a9cf81ee5967e3ba69f0e4fe5706aa6784c` |
| transcript bytes / SHA-256 | 35,222,914 / `cd8f8d775edab8c65f8d90404924a4297c9b098eb9de4dba8f66046f80e5f72c` |
| records / generation / integrity | 650 / 651 / `ok` |

`scroll.cjs` runs one runtime/mode per process with 12 viewports of 12
messages, linearly covering the entire 650-turn history
(starts `0, 58, 116, 174, 232, 290, 348, 406, 464, 522, 580, 638`), for 2
passes = 288 message reads per run:

- Eager loads the full JSONL history into JS strings, then slices each
  viewport from that array.
- Lazy opens the mmap transcript via the addon and copies only 12 messages
  (`max_viewport_bytes = 649,500`) per viewport through `addon.read`. It keeps
  only the final bounded viewport live and closes the handle after the idle
  sample.
- Both modes validate every selected message has exactly 1000 lines and the
  expected turn marker, and compute per-viewport and overall SHA-256 digests
  over the identical message stream. No full-payload concatenation/copy is
  performed per viewport; lazy `addon_read_calls` is asserted equal to 24
  viewports x 12 messages = 288.
- A parent Python sampler polls `/proc/<pid>/smaps_rollup` and
  `/proc/<pid>/status` every 3 ms, attributing samples to worker-emitted
  phases (`baseline`, `load`/`open`, `loaded_idle`, `scroll`, `scrolled_idle`,
  `finish`). Idle values are the median of samples in the 300 ms idle window;
  peaks are sampled maxima with `VmHWM` also recorded. Two repeats per
  configuration are summarized as medians in `results/memory.json`.

## Synthetic results (medians of 2 repeats, KiB)

Runtime controls: embedded Node `v22.22.3` (V8 `12.4.254.21-node.56`) in
`ozma-js`, standalone Node `v22.22.0` control, and Bun `1.5.0` control
(JavaScriptCore; no V8 `--optimize-for-size` repetition).

| Configuration | Mode | Loaded idle PSS / RSS | Scrolled idle PSS / RSS | Peak PSS / RSS | Load/open ms | Scroll wall ms | µs/msg fetch / total |
|---|---|---:|---:|---:|---:|---:|---:|
| ozma-js default | eager | 95,638 / 109,632 | 100,857 / 116,468 | 118,554 / 132,548 | 120.8 | 40.1 | 0.06 / 138.8 |
| ozma-js default | lazy | 43,973 / 58,022 | 76,627 / 80,044 | 82,792 / 92,410 | 50.8 | 48.0 | 29.3 / 165.4 |
| ozma-js `--optimize-for-size` | eager | 93,532 / 96,904 | 100,280 / 103,710 | 100,345 / 103,774 | 148.7 | 44.1 | 0.08 / 152.5 |
| ozma-js `--optimize-for-size` | lazy | 54,312 / 57,686 | 69,783 / 73,214 | 88,690 / 92,064 | 50.4 | 68.1 | 87.6 / 235.0 |
| Node 22 default | eager | 97,243 / 100,654 | 103,538 / 107,000 | 124,108 / 127,522 | 130.2 | 36.0 | 0.05 / 124.9 |
| Node 22 default | lazy | 43,357 / 46,750 | 67,189 / 70,638 | 77,741 / 81,134 | 50.0 | 48.7 | 32.2 / 168.2 |
| Node 22 `--optimize-for-size` | eager | 81,362 / 84,740 | 87,612 / 91,046 | 89,379 / 92,782 | 137.5 | 37.3 | 0.05 / 128.9 |
| Node 22 `--optimize-for-size` | lazy | 43,460 / 46,868 | 66,860 / 70,314 | 77,847 / 81,250 | 50.1 | 59.4 | 68.2 / 205.4 |
| Bun 1.5.0 control | eager | 98,187 / 100,330 | 75,789 / 77,932 | 102,231 / 104,374 | 64.6 | 18.3 | 0.06 / 63.4 |
| Bun 1.5.0 control | lazy | 30,520 / 32,758 | 48,092 / 50,330 | 64,694 / 66,932 | 50.2 | 26.4 | 25.5 / 91.3 |

Observations:

- On the embedded host, eager loading the 35.18 MB history adds **+66.3 MiB**
  anonymous PSS (loaded idle minus baseline, median) because of JS string/heap
  overhead; lazy open adds only **+0.17 MiB** anonymous PSS. Lazy peak PSS
  (82.8 MB) and scrolled idle PSS (76.6 MB) stay well below eager
  (118.6 MB peak / 100.9 MB scrolled idle); the lazy peak occurs during the
  addon's initial transcript validation scan (file-backed mapping pages), not
  from holding history in JS.
- Eager viewport fetch is a near-zero-cost array slice; lazy pays the bounded
  N-API copy (~29 µs/message fetch, ~0.22 ms median per 12-message viewport).
  Total viewport work including identical validation/SHA-256 is 1.43 ms vs
  1.77 ms median per viewport on `ozma-js` default, i.e. bounded-viewport
  latency remains the same order of magnitude.
- `--optimize-for-size` is supported by the embedded host (`--v8-options` lists
  it and it is accepted in `process.execArgv`). It reduces eager loaded
  anonymous growth on `ozma-js` from +66.3 MiB to +39.8 MiB and peak PSS from
  118.6 to 100.3 MB, and reduces lazy post-load scroll anonymous growth from
  +7.3 MiB to +0.7 MiB, at higher bounded fetch cost (29 → 88 µs/message).
  Node 22 shows the same direction for eager (+72.8 → +43.1 MiB anonymous).
- PSS includes shared file-backed runtime pages, so absolute baseline PSS can
  vary when other processes map the same runtime library; anonymous PSS and
  within-run deltas are the cleaner controlled signal. Raw per-run PSS/RSS,
  anonymous/file breakdowns, phase summaries, viewport latencies and digests
  are in [`results/memory.json`](results/memory.json).

### Parity and bounds

All 20 synthetic runs (2 repeats x 10 configurations/modes) matched:

- transcript SHA-256 `cd8f8d775edab8c65f8d90404924a4297c9b098eb9de4dba8f66046f80e5f72c`
- overall viewport digest `f8754792df9da94936aaf57861c57b1f6e9c6ecb201834aa80dbcc705723386a`
  and all 24 per-viewport digests, across eager/lazy, all flags and all three
  runtimes
- every materialized message passed 1000-line and marker checks; lazy runs
  made exactly 288 `addon.read` calls, materialized 15,588,000 bytes total over
  two passes, and retained a bounded 649,500-byte final viewport (1.8% of the
  full payload). `session_store.stats` reported 650 records, integrity `ok`.

## Real pinned upstream startup probe (`--help`, isolated, no credentials)

`copilot_startup.py` checks embedded host V8 flag support, verifies the pinned
entry SHA-256
`8d92a3f72ae19ed0cc0b18cd4e37bac0f4bf198f78fe9532f52482c4d7f482cf`, and runs
three paired AB/BA orders (`AB`, `BA`, `AB` = 6 starts) of:

```
ozma-js [--optimize-for-size] <pinned index.js> --help
```

Every run uses a fresh disposable `HOME`/`TMPDIR`/cwd/XDG directories,
`COPILOT_OFFLINE=true`, `COPILOT_AUTO_UPDATE=false`, closed loopback proxies,
`NO_COLOR=1`, and an explicit environment with no credential variables; stdout
is a pipe (not a TTY). `--optimize-for-size` support was confirmed: the host's
`--v8-options` lists it (`Enables optimizations which favor memory size over
execution speed`) and `ozma-js --optimize-for-size -e ...` exits 0 with the
flag in `process.execArgv`.

| Pair | Order | A default peak PSS / RSS KiB | B `--optimize-for-size` peak PSS / RSS KiB | ΔPSS KiB (B−A) | ΔRSS KiB (B−A) | A / B duration ms |
|---|---|---:|---:|---:|---:|---:|
| 1 | AB | 204,242 / 208,076 | 188,318 / 192,124 | -15,924 | -15,952 | 834.5 / 910.6 |
| 2 | BA | 204,008 / 207,888 | 189,737 / 193,620 | -14,271 | -14,268 | 866.1 / 939.4 |
| 3 | AB | 203,795 / 207,724 | 188,202 / 192,096 | -15,593 | -15,628 | 877.7 / 890.1 |
| **Median** | | **204,008 / 207,888** | **188,318 / 192,124** | **-15,593** | **-15,628** | **866.1 / 910.6** |

All 3 pairs showed lower peak memory with `--optimize-for-size`: median
**-15.6 MiB PSS (-7.6%)** and **-15.6 MiB RSS (-7.5%)**, with median startup
duration **+73.3 ms** (866 → 911 ms) in this small sample. All 6 runs exited 0,
had empty stderr, produced byte-identical 5,610-byte `--help` stdout
(SHA-256 `2e29c3fed1c6ed767c1165a8aa9a78d3b6b3404dca3fa73de5e679bee21c0e33`),
and left the pinned entry SHA-256 unchanged. Full samples and paired details
are in [`results/copilot_startup.json`](results/copilot_startup.json).

## Paired PTY trust-screen whole-tree probe (`--help` follow-up)

`copilot_pty.py` uses the `../compare.py` pexpect PTY approach on the real
pinned upstream `@github/copilot/index.js` 0.0.369 entry (SHA-256 verified
before/after `8d92a3f7…`). It runs **6 alternating AB/BA pairs = 12 trials**
(orders `AB, BA, AB, BA, AB, BA`) of the embedded `ozma-js` host at the
**unaccepted trust confirmation screen**:

- default vs `--optimize-for-size`, same isolated conditions per trial: fresh
  disposable `HOME`/`TMPDIR`/cwd/XDG directories, `COPILOT_OFFLINE=true`,
  `COPILOT_AUTO_UPDATE=false`, closed loopback proxies, explicit env with no
  credential variables, PTY 40x120; the root `/proc/<pid>/environ` was also
  inspected and had no credential keys with `HOME` matching the isolated home.
- Waits for `Confirm with number keys` without sending any acceptance, login
  or user input. Captures whole-tree PSS/RSS (root + recursive descendants from
  `/proc/<pid>/smaps_rollup`; tree was 1 process in all 12 trials) at
  confirmation and after a 2 second settle.
- Resizes the PTY to 32x100 and requires the confirmation prompt to redraw,
  then sends two Ctrl-C interrupts and requires exit status 0, no signal, and
  only `C-c` keys sent. All 12 trials passed every check; trust was never
  accepted and no login was attempted.

Per-pair whole-tree memory and startup latency (KiB; PSS shown at
confirmation/settled after 2 s; RSS was identical at both snapshots):

| Pair | Order | A default PSS (conf / settled) | B `--optimize-for-size` PSS (conf / settled) | ΔPSS KiB (B−A, conf / settled) | A / B RSS KiB | ΔRSS KiB (B−A) | A / B latency ms |
|---|---|---:|---:|---:|---:|---:|---:|
| 1 | AB | 242,777 / 243,139 | 210,927 / 210,560 | -31,850 / -32,579 | 249,712 / 217,408 | -32,304 | 2814.17 / 2882.67 |
| 2 | BA | 217,569 / 223,767 | 211,354 / 190,211 | -6,215 / -33,556 | 251,276 / 218,244 | -33,032 | 2832.47 / 2843.07 |
| 3 | AB | 216,881 / 216,818 | 212,516 / 212,514 | -4,365 / -4,304 | 251,552 / 219,140 | -32,412 | 2834.81 / 2876.29 |
| 4 | BA | 244,206 / 243,837 | 213,519 / 213,530 | -30,687 / -30,307 | 250,880 / 220,040 | -30,840 | 2806.92 / 2880.19 |
| 5 | AB | 242,831 / 243,194 | 211,434 / 211,379 | -31,397 / -31,815 | 249,776 / 218,092 | -31,684 | 2837.37 / 2912.05 |
| 6 | BA | 245,110 / 245,052 | 210,330 / 210,305 | -34,780 / -34,747 | 251,784 / 216,992 | -34,792 | 2842.67 / 2861.55 |

Summary medians and noise (6 trials per condition; values in KiB unless ms):

| Metric | A default | B `--optimize-for-size` | Paired B−A median (range, stdev) |
|---|---:|---:|---:|
| Confirmation PSS | 242,804 (range 28,229; sd 13,717) | 211,394 (range 3,189; sd 1,152) | **-31,042** (-34,780…-4,365; sd 13,967) |
| Settled-2s PSS | 243,166.5 (range 28,234; sd 12,359) | 210,969.5 (range 23,319; sd 8,839) | **-32,197** (-34,747…-4,304; sd 11,650) |
| Confirmation / settled RSS | 251,078 (range 2,072; sd 894) | 218,168 (range 3,048; sd 1,121) | **-32,358** (-34,792…-30,840; sd 1,342) |
| Confirmation / settled PSS anon | 187,512 (range 1,916; sd 852) | 154,598 (range 3,276; sd 1,167) | **-32,346** (-34,812…-30,688; sd 1,364) |
| Confirmation latency (ms) | 2,833.64 (range 35.75; sd 14.18) | 2,878.24 (range 68.98; sd 23.04) | **+54.99** (+10.60…+74.68; sd 28.50) |

- Median `--optimize-for-size` reduction at the unaccepted trust screen is
  **-31,042 KiB PSS (-12.8%)** at confirmation and **-32,197 KiB PSS (-13.2%)**
  settled; RSS is **-32,358 KiB (-12.9%)** and anonymous PSS **-32,346 KiB
  (-17.3%)**. The paired RSS/anonymous deltas are tight (sd ~1.3 MiB), and all
  6 pairs favor the flag.
- **Noise on total PSS:** file-backed shared-page PSS is split when another
  process maps the same runtime library, producing three outlier snapshots
  (pair 2 A/B settled and pair 3 A; PSS_file ≈28-36 MiB vs normal ≈57 MiB).
  That spreads total-PSS paired deltas (~30 MiB range), while RSS and
  anonymous PSS stay within ~3-4 MiB across all runs. Treat RSS/anonymous PSS
  and paired medians as the robust signal; raw PSS is reported unedited.
- After the 2 second settle, RSS and anonymous PSS were **bit-for-bit identical
  to confirmation in all 12 trials** (no growth); total-PSS settled-minus-
  confirmation median was +152 KiB default and -40 KiB optimized, with only
  shared-file-PSS attribution noise (range -21,143…+6,198 KiB). Process tree
  count stayed 1 in every snapshot.
- Startup latency to the trust screen was ~2.83 s vs ~2.88 s (median +55 ms,
  +1.9%); all 6 paired deltas were positive (slightly slower with the flag),
  with paired stdev 28.5 ms over a 64 ms range. Resize redraw, double Ctrl-C
  and clean exit passed in all trials; full per-trial and per-process evidence
  is in [`results/copilot_pty.json`](results/copilot_pty.json).

## Files and reproduction

```text
residency/
  generate_dataset.py        deterministic 650 x 1000-line synthetic dataset builder
  scroll.cjs                 eager/lazy worker, bounded reads, timing, digests, phase markers
  proc_sampler.py            /proc PSS/RSS phase sampler
  run_memory.py              synthetic experiment orchestrator -> results/memory.json
  copilot_startup.py         3 AB/BA paired pinned --help startup probe -> results/copilot_startup.json
  copilot_pty.py             6 alternating AB/BA PTY trust-screen pairs -> results/copilot_pty.json
  test_residency.py          unit/integration/evidence tests
  results/memory.json        synthetic experiment evidence (20 runs)
  results/copilot_startup.json paired startup evidence (6 runs)
  results/copilot_pty.json   paired PTY whole-tree evidence (12 trials)
  results/tests.txt          test output
```

Run from this directory:

```sh
python3 run_memory.py --output results/memory.json
python3 copilot_startup.py --output results/copilot_startup.json
python3 copilot_pty.py --output results/copilot_pty.json
python3 -m unittest -v test_residency.py
node --check scroll.cjs
```

`run_memory.py` builds the sibling `session_store` transcript in a temporary
directory under `/tmp/opencode` and removes it afterward (scratch input is not
kept in evidence). Tests passed under the Python 3 harness
(`results/tests.txt`), covering dataset determinism/digests, addon API
surface, V8 flag support on the host and controls, eager/lazy parity and read
bounds across `ozma-js` (default and `--optimize-for-size`), Node 22 and Bun,
plus recorded evidence digests, pair counts and PTY isolation/clean-exit
checks.
