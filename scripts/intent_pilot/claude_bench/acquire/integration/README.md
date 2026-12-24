# F11/F12 integration: loopback workers, native transcript host, qualification and resume

Self-contained integration under `acquire/integration/` only. Existing
`acquire/presentation/`, `acquire/session_store/`, `acquire/ownership/`,
`acquire/restore/` and upstream files are read/imported unchanged.

## Files

| File | Purpose |
|---|---|
| `workload_ext.mjs` | Deterministic 650-turn / 1,000-line `CTXMARK_####` / `ENDREPLY####` shape plus private `SESSIONMARK_<session>` markers |
| `endpoint.mjs` | Local `node:http` loopback endpoint (`127.0.0.1:0`, `POST /reply`) returning deterministic model replies; no external network or inference |
| `native_host.mjs` | New native-backed virtualized host: each serialized turn is appended to the `session_store` Rust mmap addon; lazy viewport/read-ahead reads via `addon.read`; byte-capped LRU caches; index sidecar for fresh-process resume |
| `reference_ext.mjs` | Independent direct reference renderer regenerating turns and rendering viewports through shared pure text functions, bypassing all hosts/caches; full-sweep digest helper |
| `sweep.mjs` | Complete global-line viewport sweep (step = visible rows), incremental canonical digest, full coverage checks, complete final turn byte check, cache caps, `/proc` memory sampling |
| `worker.mjs` | Coordinated long-session worker: loopback fetch + append to baseline/optimized/native, complete sweep + reference digest + final bytes + memory/cache statistics; optional ready/ack barrier for parent `/proc` sampling |
| `qualify.mjs` | Full output qualification: compares last viewport at every append step, then every global-line viewport of baseline, optimized, native and reference (text + metrics), plus complete final reply bytes |
| `resume.mjs` | Native create/verify in fresh processes, lazy reopen check, full sweep digest, complete 650-record marker/byte audit, 6 corruption rejection checks |
| `run_suite.mjs` | Orchestrator: qualification Node/Bun, separate-process single and 1/4/8 concurrency batches, memory safety gate, external `/proc` sampling, aggregate sums, isolation checks, no lingering children, resume, report.json, lint |
| `lint.py` | Node syntax checks, Python AST, source hygiene, report invariant validation |
| `report.json` | Full raw results + summary, assertions, limitations, lint result |
| `results/` | Raw per-process qualification, worker, batch, resume and lint JSON plus logs |

## Build / prerequisites

The integration reuses the already-built addon and existing hosts:

```sh
cd ${WORKSPACE}
# Only needed if session_store/session_store.node is absent:
(cd ozma/scripts/intent_pilot/claude_bench/acquire/session_store && ./build.sh)
node --version   # v20.5.1 measured
/tmp/opencode/ozma-bun/node_modules/@oven/bun-linux-x64/bin/bun --version  # 1.5.0 measured
```

No new Rust crate or lockfile is added. The native host calls the existing
`session_store` plain Node-API exports (`open`, `append`, `count`, `read`,
`meta`, `stats`, `close`) through `../session_store/index.cjs`.

## Native host design

- **Persistent Rust mmap records.** `appendTurn` validates sequential turns,
  serializes `{turn,user,assistant}` and calls `addon.append`, which durably
  frames/fdatasyncs the record and atomically updates the checkpoint. The JS
  host keeps only `{turn,startGlobalLine,lineCount}` per turn, persisted in a
  small JSON sidecar (`transcript.ozst.index.json`) so a fresh process can
  reopen without reading records.
- **Lazy viewport reads only.** `readTurn(turn)` calls `addon.read(handle,
  turnIndex)` only on a turn-cache miss; `viewportAt` loads only the visible
  turn(s) plus a 16-line read-ahead window (`READ_AHEAD_LINES=16`), bounded to
  at most 2 turns per scroll. No full decoded transcript is held in JS. On
  reopen, `initial_turn_reads=0`, `initial_parsed_lines=0` and all caches are
  empty before the first viewport scroll.
- **Byte-capped caches.** Same `LRUCache` as optimized: `tokens`, `layout`,
  `wrapped`, `rendered` each 128 KiB (512 KiB aggregate) and a 256 KiB record
  cache; peak/final bytes and hits/misses/evictions/oversized counters are
  recorded and asserted within caps.
- **Sidecar validation.** On open, sidecar version, entry count vs
  `addon.count`, sequential turns, `startGlobalLine` continuity and
  `totalLines` are validated; missing/corrupt sidecars are rejected.

## Correctness / qualification

`qualify.mjs` ran for Node and Bun on the same session marker:

- Turns: 650; 1,000-line replies; 120×40 viewport; total global logical lines
  **651,598**; complete sweep at step 40 rows => **16,290 viewports**, covering
  **651,598 rendered rows**, max rows per line 1, mismatches **0**.
- At every one of 650 append steps, the tail viewport (last global line) of
  baseline, optimized, native and reference matched exactly (0 mismatches).
- Independent reference digest = baseline = optimized = native = reference:
  `db9747641248eadb85a46698875221145c78c04daf6e779cc1c275f812eb925a`
  in both Node and Bun.
- Complete final turn 649 reply bytes: exact equality across all three hosts
  and expected generator; 52,082 bytes, 1,003 assistant lines, 1,000 generated
  code lines, SHA-256
  `f1d988e462c8bf1342c8f4dde0c8ef2411777c8b38a41bb260c30b51d98f44e2`.
- Every single and concurrent worker independently performed a complete
  sweep for its own private session and matched its independent reference
  digest (`all_global_lines_covered=true`, 651,598 lines / 16,290 viewports).
- Cache totals identical across optimized/native and runtimes in single runs:
  775,674 hits, 2,606,392 misses, 2,604,500 evictions, 0 oversized; rendered
  cache has 0 hits in a strictly forward full sweep (each row rendered once)
  while tokens/layout/wrapped/turn caches have 258,558/258,558/258,558/16,290
  hits; peak aggregate 524,190–524,198 bytes ≤ 524,288.

## Separate-process measurements (650 turns, 1,000 lines, 120×40)

All workers are separate processes with `--expose-gc`. Memory is Linux
`/proc/<pid>/smaps_rollup` or `/proc/self/smaps_rollup` PSS/RSS KiB plus
`process.memoryUsage().heapUsed` after `gc()`. Wall time is worker process wall
or sum of measured worker phases for reused arms. Node `v20.5.1`, Bun `1.5.0`.

| Runtime / host | Final PSS KiB | Final RSS KiB | Heap MiB | Wall ms | Fetch+append ms | Append total ms | Scroll sweep ms (median ms/viewport) | Cache peak B | Transcript disk B |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Node baseline | 2,765,739 | 2,787,964 | 1,104.57 | 24,552 | 11,444 | 8,913 | 449.8 (0.027) | n/a | in-memory |
| Node optimized | 96,266 | 118,468 | 8.43 | 13,628 | 885 | 203 | 6,253 (0.342) | 524,190 | temp file |
| Node native | 139,877 | 162,132 | 8.34 | 43,992 | 31,040 | 30,126 | 6,315 (0.349) | 524,198 | 35,748,758 (650 records) |
| Bun baseline | 4,202,611 | 4,205,168 | 1,050.70 | 13,567 | 5,353 | 4,790 | 874.6 (0.040) | n/a | in-memory |
| Bun optimized | 79,945 | 82,460 | 4.49 | 12,673 | 329 | 121 | 6,208 (0.332) | 524,194 | temp file |
| Bun native | 116,924 | 119,476 | 3.82 | 18,611 | 6,630 | 6,333 | 5,967 (0.323) | 524,194 | 35,747,458 (650 records) |

Native append includes the addon's per-turn `fdatasync` + atomic checkpoint;
native PSS includes the demand-paged read-only mmap file pages after a full
sweep (Pss_File 57–68 MiB), while JS heap stays at optimized-like levels.

### Concurrency (1 / 4 / 8 workers)

Aggregate final PSS/RSS = exact sum of each worker's final `/proc` PSS/RSS;
heap sum = sum of worker post-GC heapUsed. Every non-skipped arm passed private
session-marker isolation (unique sessions, distinct final reply SHA, own marker
only), bounded work, cache caps, full sweep/reference parity and had zero
lingering PIDs.

| Runtime / host | Workers | Status | Wall ms | Aggregate final PSS KiB | Aggregate RSS KiB | Heap sum MiB | Peak sampled PSS KiB |
|---|---:|---|---:|---:|---:|---:|---:|
| Node baseline | 1 | ok | 24,552 | 2,765,739 | 2,787,964 | 1,104.57 | 2,765,739 |
| Node baseline | 4 | ok | 21,292 | 11,177,200 | 11,321,000 | 4,418.34 | 11,177,200 |
| Node baseline | 8 | ok | 26,520 | 22,320,071 | 22,637,524 | 8,836.81 | 22,320,071 |
| Node optimized | 1 | ok | 13,628 | 96,266 | 118,468 | 8.43 | 96,266 |
| Node optimized | 4 | ok | 15,340 | 389,826 | 533,380 | 33.86 | 389,826 |
| Node optimized | 8 | ok | 18,057 | 823,153 | 1,140,532 | 66.48 | 823,153 |
| Node native | 1 | ok | 43,992 | 139,877 | 162,132 | 8.34 | 139,877 |
| Node native | 4 | ok | 26,028 | 519,399 | 663,344 | 33.33 | 519,399 |
| Node native | 8 | ok | 28,686 | 1,026,776 | 1,344,496 | 66.63 | 1,026,776 |
| Bun baseline | 1 | ok | 13,567 | 4,202,611 | 4,205,168 | 1,050.70 | 4,202,611 |
| Bun baseline | 4 | ok | 22,083 | 17,224,165 | 17,309,912 | 4,200.48 | 31,239,357 |
| Bun baseline | 8 | **skipped_resource_limit** | — | — | — | — | — |
| Bun optimized | 1 | ok | 12,673 | 79,945 | 82,460 | 4.49 | 79,945 |
| Bun optimized | 4 | ok | 15,540 | 222,795 | 331,668 | 15.62 | 222,795 |
| Bun optimized | 8 | ok | 18,856 | 414,503 | 666,052 | 31.18 | 414,503 |
| Bun native | 1 | ok | 18,611 | 116,924 | 119,476 | 3.82 | 116,924 |
| Bun native | 4 | ok | 26,947 | 354,349 | 462,900 | 15.39 | 354,349 |
| Bun native | 8 | ok | 39,170 | 669,053 | 919,776 | 30.75 | 669,053 |

**Resource gate:** spawn only when `MemAvailable >= count × projected
per-worker + 8 GiB`. Projections were baseline 2.5 GiB (Node) / 3.9 GiB (Bun),
optimized/native 0.6 GiB. Bun baseline n=8 required 31.2 + 8 = 39.2 GiB versus
34.19 GiB available at decision time and was therefore recorded as
`skipped_resource_limit` without spawning (reason stored in `report.json`);
Node baseline n=8 passed the gate (28 GiB required, >28 GiB available) and
completed with 22.32 GiB PSS. Bun baseline n=4's fresh parent poll observed a
31.2 GiB peak sampled aggregate PSS while final aggregate was 17.22 GiB.

Note on reuse: the first full pass completed qualification and all batches
except Bun baseline n=4, whose parent-side 300 s poll timeout killed the four
workers (SIGKILL) before a report was written. The rerun (`--reuse-existing`)
reused those completed worker JSON results (final PSS/RSS from worker
`/proc/self/smaps_rollup`, wall from sum of measured worker phases; kept in
`report.json` and flagged `reused_existing_worker_results`), freshly spawned
Bun baseline n=4 with parent `/proc` polling at a ready barrier, and reran all
resume checks in fresh processes. The timed-out arm was not used as data.

## Native resume and corruption rejection

`resume.mjs` created a persistent 650-turn store under `results/resume-store`
(Node, fresh process), then verified it in separate fresh Node and Bun
processes (12.6 s / 12.6 s):

- Reopen lazy: `initial_turn_reads=0`, `initial_parsed_lines=0`, cache entries
  0, `initial_records=650`.
- Full viewport sweep digest matches create and independent reference:
  `013508a858f9c66f022c0a54c02b836eb3f82046facf937b21fd1aa3dc041f9c`,
  651,598 lines, 16,290 viewports, all covered, in both runtimes.
- Complete audit of all 650 records via separate read-only addon handle: every
  user/assistant byte equals regenerated expected, sequential turns, 650
  `CTXMARK_####`, 650 `ENDREPLY####`, single `SESSIONMARK_native_resume`
  set, last 50 recent markers retained; final reply SHA matches create.
- Corrupted copies all rejected by the host open path (6/6): payload byte
  flip (checkpoint digest mismatch), checkpoint digest flip, header magic
  flip, truncated tail (store recovery detects record count vs index sidecar
  mismatch), corrupt sidecar JSON, missing sidecar. Originals untouched.

## Reproduction

From `${WORKSPACE}` (Linux, `/proc` smaps, Node 20,
Bun 1.5.0 path pinned):

```sh
I=ozma/scripts/intent_pilot/claude_bench/acquire/integration
BUN=/tmp/opencode/ozma-bun/node_modules/@oven/bun-linux-x64/bin/bun

# Full run: qualification, all worker batches, resume, report.json, lint
node "$I/run_suite.mjs" --turns 650 --lines 1000 --rows 40 --cols 120

# Resume interrupted pass from persisted batch/qualification results
node "$I/run_suite.mjs" --turns 650 --lines 1000 --rows 40 --cols 120 --reuse-existing

# Individual pieces
node --expose-gc "$I/qualify.mjs" --session qualification --turns 650 --lines 1000 --rows 40 --cols 120 --output /tmp/opencode/q.json
"$BUN" --expose-gc "$I/qualify.mjs" --session qualification --turns 650 --lines 1000 --rows 40 --cols 120 --output /tmp/opencode/qb.json
node --expose-gc "$I/worker.mjs" --host native --session s1 --turns 650 --lines 1000 --rows 40 --cols 120 --output /tmp/opencode/w.json
node --expose-gc "$I/resume.mjs" --mode create --store-dir /tmp/opencode/rs --expected /tmp/opencode/exp.json --output /tmp/opencode/c.json --session native_resume --turns 650 --lines 1000 --rows 40 --cols 120
node --expose-gc "$I/resume.mjs" --mode verify --store-dir /tmp/opencode/rs --expected /tmp/opencode/exp.json --output /tmp/opencode/v.json
"$BUN" --expose-gc "$I/resume.mjs" --mode verify --store-dir /tmp/opencode/rs --expected /tmp/opencode/exp.json --output /tmp/opencode/vb.json
python3 "$I/lint.py" --report "$I/report.json"
```

## Recorded verification

`report.json`: **80/80 assertions pass**, **109/109 lint checks pass**, all
non-skipped arms match independent reference and complete final bytes; no
lingering worker processes; private session markers isolated in every worker.
Limitations are listed in `report.json.limitations` (synthetic loopback replies
only; single-sample timings; Bun baseline n=8 resource-skipped; reused arms
flagged; resume marker audit deliberately reads all records through a separate
addon handle while host reopen itself does zero record reads).
