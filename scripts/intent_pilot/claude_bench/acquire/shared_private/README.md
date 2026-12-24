# F8: shared read-only mmap addon with private session state

This directory is a new, self-contained experiment under
`ozma/scripts/intent_pilot/claude_bench/acquire/shared_private/`. It does not
edit upstream, other acquisition folders, or any existing project files.

## What was built

- `src/lib.rs`: offline, dependency-free Rust cdylib using raw Node-API
  declarations (same pattern as `../../resident/native/src/lib.rs`) and direct
  libc `mmap`/`munmap`. Exports:
  - `openResource(path, expectedSha256, maxViewBytes?)` — requires a regular
    file with no write permission bits (mode `0444`), maps it read-only with
    `mmap(PROT_READ, MAP_SHARED)`, checks the `OZMA-RESOURCE-V1\n` magic, and
    verifies SHA-256 over all mapped bytes before returning a native object.
  - `resourceInfo(resource)` — size, checksum, mode, inode, device, mapped,
    read-only and closed flags.
  - `resourceVerify(resource)` — re-hashes the mapping and rejects runtime
    drift; returns `ERR_RESOURCE_DRIFT` with expected/actual digests.
  - `resourceBorrow(resource, offset, length)` — zero-copy `Uint8Array` view
    over the read-only mapping, bounded by `offset + length <= size` and
    `length <= maxViewBytes` (default 1 MiB, hard maximum 16 MiB). The view
    keeps an `Arc` reference to the mapping so it remains valid after
    `resourceClose` or resource GC.
  - `resourceRead(resource, offset, length)` — bounded copied `Uint8Array`.
  - `resourceClose(resource)` — marks the resource closed; future
    read/borrow/verify calls throw, while existing views stay mapped until
    finalized.
  - `sessionCreate(owner)`, `sessionBump(session, delta)`,
    `sessionSetMarker(session, value)`, `sessionSnapshot(session)`,
    `sessionReset(session)`, `sessionClose(session)` — one boxed Rust
    `Session` per JS object. No global mutable maps, counters or caches exist
    in the addon.
- `worker.mjs`: independent process worker. Loads the addon, maps and verifies
  the resource, keeps private native (two sessions) and JS mutable state,
  reports ready, waits on stdin for `recheck`/`exit`, re-verifies and mutates
  on `recheck`, and closes objects on `exit`.
- `tests/integration.mjs`: JS integration suite (85 checks per runtime), run
  under both Node and Bun. Covers valid open, bounded borrow/read views, all
  bounds failures, checksum/wrong-digest/corrupt/truncated/bad-magic/writable
  rejection, runtime drift, file write denial, `SIGSEGV` write fault on the
  read-only mapping, private native/JS state isolation and mutation, reset,
  close semantics, wrong native-type rejection, and independent resources.
- `run.py`: builds the addon offline into `/tmp/opencode`, creates the
  deterministic resource and 8 distinct private copies, runs integration under
  Node 20 and Bun 1.5.0, runs 12 concurrent conditions (2 runtimes × 3
  concurrency levels × 2 arms), samples `/proc/<pid>/smaps` and
  `smaps_rollup`, runs a forced-terminate cleanup probe, and writes
  `report.json` with all raw samples and medians.
- `lint.py`: `py_compile`, `ruff`, `node --check`, `cargo fmt --check`,
  `cargo clippy -D warnings`, `cargo test`, JS integration under Node and Bun,
  plus independent `report.json` invariant validation. Writes `lint.json`.
- `report.json`, `lint.json`: current evidence. `lint.json` has `all_ok: true`
  with 11 tool checks and 90 evidence checks; Rust has 6 passing unit tests.

## Resource and method

The generated immutable resource is deterministic and 16 MiB (`16777216`
bytes): `OZMA-RESOURCE-V1\n` followed by the `hashlib.shake_256` stream of
seed `ozma-claude-bench-acquire-shared-private-resource-v1`, written mode
`0444`. SHA-256:
`2d40477a06009d90d650c868e3509bd9f316502a3c2469feb50c329cd3ea055d`.

- **Arm A (shared):** all N processes map the same immutable file/inode.
- **Arm B (private):** each process maps its own byte-identical, immutable
  copy with a distinct inode (8 distinct private copies prepared; the shared
  inode is excluded from the private set).
- **Concurrency:** 1, 4 and 8 independent processes, held simultaneously at a
  stdin gate while the parent samples `/proc/<pid>/smaps` twice per process:
  once at startup after all workers are ready, and once after every worker
  re-verifies its checksum and mutates private state. All N processes overlap
  in every condition.
- **Mapping metrics:** sum over all smaps VMAs whose path is the process's
  resource file; all VMAs are `r--s`, one VMA of 16,384 KiB per process, with
  mapping RSS 16,384 KiB (all pages faulted by checksum verification).
- **Process metrics:** `/proc/<pid>/smaps_rollup`; `Pss_Anon` is reported as
  anonymous/private PSS, alongside rollup `Pss`, `Rss`, `Private_Clean` and
  `Private_Dirty`. Raw per-worker samples, per-worker medians, condition
  medians/sums/min/max are all in `report.json`.

## Results (KiB unless noted; medians over raw samples/workers)

Environment: Node `v20.5.1`, Bun `1.5.0` at the supplied binary,
`rustc 1.100.1`, Linux x86_64 4 KiB pages.

### Mapping PSS and RSS

| Runtime | N | Arm | Median mapping PSS/process | Sum mapping PSS | Sum mapping RSS | Private/Shared PSS | Saving |
|---|---:|---|---:|---:|---:|---:|---:|
| Node | 1 | shared | 16,384 | 16,384 | 16,384 | 1.00× | 0.0% |
| Node | 1 | private | 16,384 | 16,384 | 16,384 | | |
| Node | 4 | shared | 4,096 | 16,384 | 65,536 | 4.00× | 75.0% |
| Node | 4 | private | 16,384 | 65,536 | 65,536 | | |
| Node | 8 | shared | 2,048 | 16,384 | 131,072 | 8.00× | 87.5% |
| Node | 8 | private | 16,384 | 131,072 | 131,072 | | |
| Bun | 1 | shared | 16,384 | 16,384 | 16,384 | 1.00× | 0.0% |
| Bun | 1 | private | 16,384 | 16,384 | 16,384 | | |
| Bun | 4 | shared | 4,096 | 16,384 | 65,536 | 4.00× | 75.0% |
| Bun | 4 | private | 16,384 | 65,536 | 65,536 | | |
| Bun | 8 | shared | 2,048 | 16,384 | 131,072 | 8.00× | 87.5% |
| Bun | 8 | private | 16,384 | 131,072 | 131,072 | | |

Arm A always charges exactly one 16 MiB copy across all processes; arm B
charges N copies. Mapping RSS is identical (N × 16 MiB) in both arms, so PSS
isolates physical sharing rather than per-process virtual/RSS accounting.

### Process-level anonymous/private PSS and RSS

| Runtime | N | Arm | Anonymous/private PSS (`Pss_Anon`) | Rollup PSS | Rollup RSS | Private clean / dirty |
|---|---:|---|---:|---:|---:|---:|
| Node | 1 | shared | 24,720 | 52,519 | 77,452 | 740 / 41,148 |
| Node | 1 | private | 24,704 | 52,482 | 77,388 | 728 / 41,132 |
| Node | 4 | shared | 24,710 | 34,504 | 77,434 | 64 / 24,754 |
| Node | 4 | private | 24,713 | 46,795 | 77,437 | 64 / 41,141 |
| Node | 8 | shared | 24,706 | 30,245 | 77,437 | 64 / 24,750 |
| Node | 8 | private | 24,704 | 44,577 | 77,402 | 64 / 41,132 |
| Bun | 1 | shared | 29,094 | 62,615 | 64,986 | 17,068 / 45,478 |
| Bun | 1 | private | 29,072 | 62,585 | 64,988 | 17,044 / 45,456 |
| Bun | 4 | shared | 29,097 | 37,517 | 64,982 | 0 / 29,097 |
| Bun | 4 | private | 29,106 | 49,836 | 64,916 | 0 / 45,490 |
| Bun | 8 | shared | 29,101 | 33,334 | 64,982 | 0 / 29,101 |
| Bun | 8 | private | 29,104 | 47,675 | 64,996 | 0 / 45,488 |

Per-process anonymous/private PSS is unchanged by arm and concurrency (Node
~24.7 MiB, Bun ~29.1 MiB), and process RSS is unchanged (~77.4 MiB Node,
~65.0 MiB Bun). The whole-process PSS difference between arms at N=8 is
almost exactly the mapping PSS difference (16,384 − 2,048 = 14,336 KiB);
sharing the immutable resource does not reduce private JS/Rust session memory.

## Negative controls and checks

Both Node and Bun passed all 85 integration checks (`all_rejected: true` for
all 24 negative-control entries per runtime), including:

- wrong/short/non-hex expected digest rejected;
- one-byte content corruption, one-byte truncation, and bad magic rejected
  (`resource checksum mismatch` / `resource magic mismatch`);
- writable mode `0644` rejected even with the correct checksum
  (`resource file must be immutable (mode 0444)`);
- runtime drift after open detected by `resourceVerify`
  (`resource drift detected ... expected 2d40477a...`);
- `fs.openSync(resource, 'r+')` denied with `EACCES` on mode `0444`;
- writing `view[0] = 0x55` to a borrowed `Uint8Array` in a child process
  terminates it with `SIGSEGV` (Node and Bun; exit status 139 / signal
  `SIGSEGV`), demonstrating OS-enforced read-only mapping write denial;
- over-`maxViewBytes`, out-of-bounds, negative, fractional, NaN, Infinity and
  unsafe-offset views rejected;
- wrong native-object types rejected via the header tag (session calls with a
  resource and vice versa throw rather than reinterpret pointers).

Private state isolation and mutation were verified in every worker:
fresh session/guard counters 0; mutated session counter 5, marker
`100 + index`, mutations 3; guard session stayed 0; reset restored 0 and left
the guard at 7; post-reset bump reached 5; `recheck` re-verified checksum and
advanced the session to counter 6 / mutations 2 and JS private state to
counter 6 with history `[3, 5, 6]`; `exit` confirmed resource and sessions
closed. All 52 trial workers passed these checks.

Parent cleanup: all 54 spawned processes (52 trial workers + 2 forced-abort
probe workers) were reaped; condition PIDs and lingering worker PIDs from
`/proc` are empty; the forced `SIGTERM` probe exited by signal and its `/proc`
entry disappeared for both runtimes; all 9 resource files remained
byte-identical to the expected SHA-256; the scratch directory was removed
after the run.

## Reproduction

From the workspace root:

```sh
python3 ozma/scripts/intent_pilot/claude_bench/acquire/shared_private/run.py
python3 ozma/scripts/intent_pilot/claude_bench/acquire/shared_private/lint.py
```

`run.py` uses `node` from `PATH`, the supplied Bun binary
`/tmp/opencode/ozma-bun/node_modules/@oven/bun-linux-x64/bin/bun`, Rust offline
builds under `/tmp/opencode/claude-bench-shared-private-*`, and a temporary
scratch directory under `/tmp/opencode` that it removes on exit. To run the JS
integration suite directly (it generates and cleans its own 16 MiB resource if
`--resource/--expected` are omitted):

```sh
cd ozma/scripts/intent_pilot/claude_bench/acquire/shared_private
CARGO_TARGET_DIR=/tmp/opencode/claude-bench-shared-private-target \
  cargo build --release --offline
mkdir -p /tmp/opencode/claude-bench-shared-private-build
cp /tmp/opencode/claude-bench-shared-private-target/release/libshared_private_napi.so \
  /tmp/opencode/claude-bench-shared-private-build/addon.node
node tests/integration.mjs --addon /tmp/opencode/claude-bench-shared-private-build/addon.node
/tmp/opencode/ozma-bun/node_modules/@oven/bun-linux-x64/bin/bun \
  tests/integration.mjs --addon /tmp/opencode/claude-bench-shared-private-build/addon.node
```

Rust-only tests:

```sh
CARGO_TARGET_DIR=/tmp/opencode/claude-bench-shared-private-target \
  cargo test --offline --manifest-path \
  ozma/scripts/intent_pilot/claude_bench/acquire/shared_private/Cargo.toml
```

## Limits

- Single Linux host, x86_64, 4 KiB pages; PSS is `/proc/<pid>/smaps`
  accounting quantized in KiB and sampled at two points per worker. Raw
  samples are saved; no cross-host or statistical claim is made.
- Distinct private copies deliberately use separate inodes; reflinks,
  filesystem dedup or shared page-cache aliasing are not assumed. Arm B uses
  the same read-only `MAP_SHARED` mapping code on distinct files, so its
  saving/ratio reflects inode distinctness rather than `MAP_PRIVATE`.
- Borrowed JS views are external `ArrayBuffer` memory; writing through one
  faults at the OS level and crashes the process (demonstrated only in a
  dedicated child probe). Callers must not retain borrowed views across
  process boundaries or expect JS-level bounds checks on their backing pages.
- The runtime heap and private session memory are intentionally not shared;
  this experiment measures only the immutable resource mapping and verifies
  that mutable session state stays isolated per process/object.
- Node 20.5.1 and Bun 1.5.0 on this host only; no other runtime, architecture
  or production integration claim is made.
