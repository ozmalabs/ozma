# node_pilot — resident Node.js vs native Rust CLI crossover workload

Synthetic line-JSON stream workload for comparing a real resident Node.js CLI
worker against a standalone native Rust CLI worker. No service, no network,
no npm packages, no third-party crates, and no DOM.

## Files

| Path | Purpose |
| --- | --- |
| `reducer.js` | Classic named function `reduce(state, command)` plus `initialState()` / `checksumOf()`, exported with `module.exports`; pure JS, no DOM and no Node built-ins |
| `worker.js` | Resident Node CLI worker; uses only `node:fs` and `./reducer.js` |
| `rust_worker.rs` | Standalone standard-library-only Rust worker; hand-written JSON parser, compiled directly by `rustc` |
| `measure.py` | Offline Python 3 measurement script (standard library only) |
| `results/workload.jsonl` | Saved deterministic input stream (2000 lines + shutdown) |
| `results/measure.json` | Recorded parity + matched-pair PSS/wall-time results |
| `build/node_pilot_rust_worker` | Compiled Rust worker produced by `rustc` |

## Line protocol

One JSON object per line on stdin; exactly one JSON object per line on stdout.
Responses are written in a fixed field order so Node and Rust stdout are
byte-for-byte identical.

- On startup each worker immediately writes
  `{"ok":true,"type":"ready","protocol":1}` and flushes.
- Request lines are whitespace-trimmed; a blank line is an `empty_line` error.
- Commands:
  - `{"op":"ready"}` → same ready line (keeps the worker alive)
  - `{"op":"add","key":"k01","seq":1,"value":42}` — key must be absent, `seq` must equal `last_seq + 1`, value is a safe integer; assigns version 1
  - `{"op":"set","key":"k01","seq":2,"value":-7}` — key must exist, `seq` must equal `last_seq + 1`; increments version
  - `{"op":"del","key":"k01","seq":3}` — key must exist, `seq` must equal `last_seq + 1`; reports `deleted_version`
  - `{"op":"get","key":"k01"}` — readback without advancing `seq`; returns `exists:true,value,version` or `exists:false`
  - `{"op":"snapshot"}` — ordered readback: all live keys sorted lexicographically, with `seq`, `count`, `items`, and an FNV-1a 64-bit `checksum` over `key:value:version;`
  - `{"op":"shutdown"}` — replies `{"ok":true,"type":"shutdown","seq":...,"count":...,"checksum":"..."}` and exits 0
- Keys must match `^[A-Za-z0-9_.-]{1,32}$`.
- Errors are returned as `{"ok":false,"type":"error","code":"..."}` with no
  state change. Codes: `bad_json`, `bad_request`, `unknown_op`, `empty_line`,
  `bad_key`, `bad_seq`, `bad_value`, `seq_mismatch`, `key_exists`,
  `key_missing`.
- Validation order for mutations: object/op shape → key → `seq` integer →
  `value` integer (add/set) → `seq == last_seq + 1` → key existence.

Both workers are real resident processes: they stream replies line by line,
stay alive between requests, and only exit on `shutdown` or stdin EOF. Both
treat CRLF and a final line without a trailing newline the same way.

## JS reducer for esbuild graph comparison

`reducer.js` exposes a classic function declaration:

```js
function reduce(state, command) { /* ... */ }
module.exports = { reduce: reduce, initialState: initialState, checksumOf: checksumOf };
```

`worker.js` pulls it in with a literal `require('./reducer.js')`, so the
original graph is `worker.js → reducer.js` (plus Node's `node:fs` built-in) and
can be compared with a minified bundle using esbuild already available in the
parent environment, for example:

```sh
esbuild worker.js --bundle --platform=node --format=cjs --outfile=build/worker.bundle.js
esbuild worker.js --bundle --platform=node --format=cjs --minify --outfile=build/worker.min.js
esbuild reducer.js --bundle --platform=neutral --format=cjs --outfile=build/reducer.bundle.js
```

No esbuild binary is vendored here and the measurement script does not invoke it.

## Commands

Build the Rust worker (offline, single rustc invocation):

```sh
cd ozma/scripts/intent_pilot/node_pilot
rustc -O --edition=2021 rust_worker.rs -o build/node_pilot_rust_worker
```

Run a worker directly with the saved workload:

```sh
node worker.js < results/workload.jsonl > /tmp/opencode/node_pilot_node.out
./build/node_pilot_rust_worker < results/workload.jsonl > /tmp/opencode/node_pilot_rust.out
cmp /tmp/opencode/node_pilot_node.out /tmp/opencode/node_pilot_rust.out
```

Run the full parity + measurement script (it rebuilds the Rust binary
automatically when the source is newer, or pass `--rebuild-rust`):

```sh
python3 measure.py --pairs 7 --seed 20261223 --ops 2000
```

Optional flags: `--samples 5`, `--interval-ms 30`, `--output results/measure.json`,
`--workload-out results/workload.jsonl`, `--rebuild-rust`.

The script exits non-zero on any parity failure (return code, stderr, missing
error code, line count, ready/shutdown framing, repeat mismatch, or measured
run differing from the batch baseline).

## What `measure.py` does

1. Generates a deterministic 2000-line stream from `--seed`: 24 initial adds,
   then adds/updates/deletions/gets/snapshots plus periodic injected protocol
   errors covering all ten error codes. Writes the input (with shutdown) to
   `results/workload.jsonl`.
2. Batch parity: launches `node worker.js` and `build/node_pilot_rust_worker`
   in separate processes with identical stdin pipe bytes (plus a trailing
   `shutdown`), requires rc 0, empty stderr, and byte-for-byte identical stdout.
   Repeats both in fresh processes and requires identical stdout again.
   Also checks a second baseline that includes a trailing `snapshot` barrier.
3. Matched resident pairs (`--pairs`, default 7; launch order alternates
   Node-first / Rust-first):
   - spawn worker separately, wait for the `ready` line (`ready_ms`)
   - pipe the workload plus a trailing `snapshot` barrier on stdin and read
     replies concurrently until the barrier reply arrives (`workload_ms`)
   - wait 50 ms, then sample the `Pss:` line of `/proc/<pid>/smaps_rollup`
     `--samples` times spaced `--interval-ms` apart while resident and idle;
     record samples and their median in KiB (`steady_pss_kib`)
   - send `shutdown`, verify rc 0 / empty stderr / exact stdout parity against
     the measured baseline, and record spawn-to-exit time (`total_ms`)
4. Writes aggregate medians/min/max, ratios, per-pair samples, parity record,
   host/tool versions, and workload hashes to `results/measure.json`.

## Recorded results

Recorded run: 2026-12-23, Linux, Node v20.5.1, rustc 1.100.1, 7 matched pairs,
2000 workload lines + barrier/shutdown, 5 PSS samples per run at 30 ms spacing.
Full data is in `results/measure.json`.

Parity: passed. Node stdout == Rust stdout byte-for-byte
(`stdout_sha256 7c3dcc7b0e1b314dc772b700f3eb297c31151ab2f717c9cec127b3d6e67c9f69`),
repeat runs identical, 2002 lines (ready + 2000 replies + shutdown), all ten
error codes present (12 each except `empty_line` 11), and all measured runs
match the measured baseline. Workload input with shutdown
`sha256 da8cac455b57c842323480322aa1d5e8e297c39c3d367517bc2a7bf2a1856cb0`;
the 2000-line workload body before barrier/shutdown is
`0f0fdb2043ee34744f44bb207e810926e374a86bd8bb130897eb6153c459185f`.

| Runtime | Steady PSS median (KiB) | PSS range (KiB) | Workload median (ms) | Ready median (ms) | Total median (ms) |
| --- | ---: | ---: | ---: | ---: | ---: |
| Node v20.5.1 (`worker.js`) | 44,473 | 44,364–44,601 | 18.760 | 17.789 | 228.484 |
| Rust native (`rust_worker`) | 555 | 522–559 | 3.317 | 0.422 | 175.809 |

- Steady PSS ratio Node/Rust: **80.13×** (+43,918 KiB for Node).
- Workload wall speedup Rust/Node: **5.66×** (18.760 ms vs 3.317 ms median).
- Ready wall speedup Rust/Node: **42.15×**.
- `total_ms` includes the fixed 50 ms settle + PSS sampling window, so it is
  not the performance metric; compare `workload_ms` and `ready_ms`.

Values are machine/load dependent; re-run `measure.py` to refresh
`results/measure.json` and this table.
