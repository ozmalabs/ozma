# E7/E9 memory experiment: shared physical memory of real module packs

This isolated directory implements an independent Linux controlled experiment:
concurrent, independent owned applications map **checksum-addressed immutable
real module packs** built from the public Claude Code mod tree at
`/tmp/opencode/claude-code-bench`, versus each application mapping its own
**private copies** of the same packs. Linux `/proc/<pid>/smaps` PSS is measured
while all applications are resident and held at a gate.

The upstream checkout, Claude executable and plugin test suite are not run,
timed or modified. This experiment measures mapping/sharing behavior and
startup/repeated loading evidence, not plugin-suite performance.

## Files

- `rust/src/main.rs` — dependency-free Rust worker:
  - `run`: maps packs with `mmap`, verifies checksums/structure, writes isolated
    mutable state, signals readiness, holds mappings at file gates, then
    remaps and re-verifies each pack for repeated-loading evidence and exits.
  - `verify`: verifies one pack read-only (used by tests/negative controls).
  - Implements SHA-256 itself, checks magic/version/payload length, payload
    digest, filename digest (`<sha256>.pack`), per-file SHA-256 and safe entry
    paths, and rejects writable packs.
- `run.py` — builds packs from real upstream `mods/<mod>` files, prepares shared
  packs and per-app private copies, spawns concurrent workers, samples smaps,
  runs negative controls and drift checks, writes `evidence/report.json`,
  `evidence/packs.json` and `REPORT.md`.
- `REPORT.md`, `evidence/report.json` — measured report and raw structured
  evidence. `evidence/packs.json` lists every packed real source file and hash.
- `tests/test_memory.py` — Python unit tests for smaps parsing, pack framing and
  report/evidence invariants.
- `lint.py` — formatting/toolchain checks (`cargo fmt`, `cargo clippy`, `cargo
  test`), Python compile/unit tests, upstream cleanliness and independent
  evidence invariant validation; writes `evidence/lint.json`.

## Packs and inputs

Inputs are the real public files under `/tmp/opencode/claude-code-bench/mods/`
at pinned revision `c0b4966359f4063b7c3fbf190e8fa3aa31c10c60` (worktree clean
before and after). Packs are formed per real mod directory, excluding upstream
`tests/` directories: 8 packs, 2913 files, 2,513,776 file bytes, 2,817,377 pack
bytes. Pack payload is a deterministic container with file paths, sizes,
per-file SHA-256 digests and contents. The pack filename is the SHA-256 of its
payload; the header embeds the same digest. Pack files and private copies are
mode `0444`.

## Controlled design

For each arm, `run.py` starts 8 independent Rust worker processes concurrently:

1. Every worker maps all 8 packs, verifies them, touches mapped pages, checks
   the pack is immutable, creates its own `state.json` in its own fresh state
   directory, and writes a ready gate file.
2. After all workers are ready, the orchestrator samples `/proc/<pid>/smaps` and
   `/proc/<pid>/smaps_rollup` for all workers while their mappings are resident.
3. The repeat gate triggers 3 remap/re-verification cycles per worker; each
   worker updates only its own state counter. After all repeat gates, smaps is
   sampled again to test measurement drift.
4. The release gate lets workers write final state and exit with JSON metadata.

Arms:

- **shared**: all 8 apps map the same shared immutable pack paths with
  `MAP_SHARED` (`r--s`).
- **private**: each app maps its own byte-identical copy with `MAP_PRIVATE`
  (`r--p`); all 64 private copy inodes are distinct from each other and from
  shared inodes.

Primary metric is the sum across apps of `Pss` for the selected pack VMAs. PSS
charges each physical page proportionally among its mappers, so summing PSS
estimates unique physical memory; summing per-process RSS or `Shared_Clean`
counts shared pages once per process (shown explicitly in `REPORT.md`). Whole
process rollup PSS is also reported. Pack files are fsynced before mapping so
the page classification is clean file-backed pages.

Evidence included:

- **Checksum verification**: every mapped pack is validated by Rust at startup
  and every repeated load; metadata is compared against the manifest.
- **Isolated mutable state**: each app has a distinct state directory and
  `state.json` with its app ID, final counter and pack digest; workers require
  an empty state directory before writing and state files are checked after
  exit.
- **Startup/repeated loading**: startup wall/per-app timings and 3 repeated
  remap/verify cycles per app (192 pack verifications per arm), plus smaps
  before/after with drift tolerance and stable VMA counts/sizes.
- **Negative controls/drift**: tampered content, wrong filename digest,
  truncated pack, writable pack and wrong expected digest are all rejected by
  Rust verification; writable open of an immutable pack is blocked; private
  copies are unshared; repeated loading must not drift PSS beyond tolerance.

## Latest result

From the saved evidence (`evidence/report.json`; reruns may vary by a few KiB
due to smaps rounding/timing):

- Shared pack-VMA sum PSS: **2,752 KiB** (expected one copy: 2,768 KiB).
- Private pack-VMA sum PSS: **22,144 KiB** (8 copies: 8 × 2,768 KiB).
- Ratio: **8.05×**; physical PSS saving: **19,392 KiB (18.94 MiB, 87.57%)**.
- Shared sum RSS/Shared_Clean was 22,144 KiB each (double counting all 8
  mappings), while PSS correctly showed one physical copy.
- Whole-process rollup PSS: shared 4,569 KiB vs private 23,959 KiB.
- Startup median per-app load ~19.2/19.5 ms (shared/private); repeat median
  ~19.5/19.5 ms; after-repeat PSS drift: 0 KiB in both arms.
- All negative controls rejected; all 64 private inodes distinct; state
  isolation and immutable pack integrity passed; upstream remained clean.

## Reproduce

From the workspace root:

```sh
cd ozma/scripts/intent_pilot/claude_bench/acquire/memory
python3 run.py       # builds Rust worker offline, runs experiment, writes report
python3 lint.py      # rustfmt/clippy/test, py_compile, unit tests, evidence checks
```

Useful options: `--apps N` (default 8, >=2), `--repeats N` (default 3),
`--upstream PATH`, `--worker PATH`, `--target-dir PATH`, `--keep-scratch`.
Rust tests can be run directly with
`cargo test --offline --manifest-path rust/Cargo.toml`.

Lint uses `CARGO_TARGET_DIR=/tmp/opencode/claude-bench-memory-target` by default
and skips `ruff` only if it is not installed. Scratch packs/gates are created
under `/tmp/opencode/ozma-claude-bench-memory-*` and removed after the run.
Nothing outside this directory is modified.

## Limits

- Warm page-cache conditions immediately after pack creation demonstrate
  sharing vs private copies, not cold storage I/O time.
- The worker is a small dependency-free Rust process, not Claude Code or a JS
  runtime; runtime heap and JS module graphs are outside this experiment.
- PSS is KiB-quantized Linux accounting; per-VMA PSS rounding can shift summed
  values by a few KiB. Private copies use distinct inodes and no reflink/dedup
  assumption is made.
- No plugin suite is run or timed, and no upstream file is modified.
