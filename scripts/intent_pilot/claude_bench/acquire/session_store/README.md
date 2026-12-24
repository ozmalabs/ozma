# Session transcript store with mmap views (F3/F4)

This directory is a self-contained offline Rust crate, Node-API addon and
deterministic JSONL builder. It appends durable framed UTF-8 messages, maps
transcripts read-only with `mmap`, borrows message slices directly from the
mapping in Rust, validates UTF-8 lazily only when a message is requested, and
durably checkpoints length/generation with prefix SHA-256 validation and
truncated-tail recovery. No upstream Claude Code or other directory was edited.

## Layout

```text
session_store/
  Cargo.toml / Cargo.lock        offline workspace (crate + addon)
  src/lib.rs                     framed store, mmap, borrowed slices, recovery
  src/bin/session_store_build.rs deterministic JSONL -> transcript builder
  addon/src/lib.rs               raw Node-API exports (no generated bindings)
  build.sh                       release build + session_store.node copy
  index.cjs                      convenience addon loader
  test.cjs                       Node 20 / Bun 1.5.0 integration test
  benchmark.cjs                  single-runtime 650-turn ~32 MiB benchmark
  run_benchmarks.cjs             runs Node + Bun and writes report.json
  report.json                    measured benchmark results
```

Dependencies are pinned to the local cargo cache (`sha2` and `serde_json`
only, no network access).

## Build and test

Run from this directory:

```sh
./build.sh

cargo fmt --all -- --check
cargo clippy --workspace --all-targets --offline -- -D warnings
cargo test --offline

node --check index.cjs
node --check test.cjs
node --check benchmark.cjs
node --check run_benchmarks.cjs

node test.cjs
/tmp/opencode/ozma-bun/node_modules/@oven/bun-linux-x64/bin/bun test.cjs

node run_benchmarks.cjs --output report.json
```

`./build.sh` runs `cargo build --release --locked --offline`, producing
`target/release/session-store-build` and
`target/release/libsession_store_napi.so`, and copies the addon to
`session_store.node`. `index.cjs` loads the newest `.node`/`.so` candidate.

## JavaScript API (plain Node-API exports)

`require('./session_store.node')` (or `require('./index.cjs')`) exposes exactly:

```text
open(path: string) -> integer handle
    Opens or creates the transcript at `path`, validates header/checkpoint,
    recovers a truncated or uncheckpointed tail, and maps the file read-only.
    Throws on malformed headers, corrupt checkpoints/records, or I/O errors.

append(handle: number, text: string) -> number
    Appends one UTF-8 message and returns its 0-based record index (`seq`).
    Writes a framed record, fdatasyncs it, then atomically writes the next
    checkpoint generation. Rejects non-strings and unpaired UTF-16 surrogates.
    Throws on unknown handles or if the file length changed on disk.

count(handle: number) -> number
    Number of committed records visible to this handle.

read(handle: number, index: number) -> string
    Returns that message as a JS string, copying only this message out of the
    read-only mapping. UTF-8 is validated lazily for this message. Throws for
    negative/non-integer/out-of-range indices, invalid UTF-8, or closed handles.

meta(handle: number, index: number) -> string
    Returns a JSON string:
      {"seq":0,"offset":128,"length":5,"sha256":"2cf24d..."}
    `offset` is the absolute byte offset of the message payload in the file,
    `length` is payload bytes, `sha256` is lowercase hex of payload bytes.
    Roles are not stored or returned.

stats(handle: number) -> string
    Returns a JSON string:
      {"bytes":33841664,"records":650,"generation":651,"integrity":"ok"}
    `bytes` is total transcript file bytes (header + frames), `records` is
    record count, `generation` starts at 1 and increments on every append or
    recovery checkpoint rewrite, and `integrity` is "ok" or "recovered" for
    the open that performed recovery.

close(handle: number) -> undefined
    Drops the handle and unmaps the file. Using or closing it again throws.
```

Errors are thrown as JS `Error` objects with descriptive messages. Handles are
process-local positive integers.

## Rust borrowed API

`session_store::Store` exposes the same operations without copying messages:

- `Store::open(path) -> Result<Store>` validates the 64-byte header, the
  80-byte checkpoint and record frames; scans record metadata
  (`seq`, `offset`, `length`, SHA-256) with the read-only mapping.
- `Store::message(index) -> Result<&str>` validates UTF-8 and returns a
  borrowed slice into the `mmap` region. `message_bytes(index) -> Result<&[u8]>`
  returns the borrowed bytes before UTF-8 validation. No owned message strings
  are materialized during open or scanning; the addon passes the borrowed
  `&str` straight to `napi_create_string_utf8` so JS copies only the requested
  message.
- `Store::mapped_bytes()` exposes the complete read-only mapping (used to
  verify that message pointers lie within it), `meta(index)`, `meta_json`,
  `stats()`, `stats_json()`, `committed_sha256_hex()`, `append(text)` and
  `close()`.
- Unit tests assert borrowed pointer identity across reads, mapping bounds,
  and lazy UTF-8 rejection.

## File format and recovery

All integers are little-endian. There are no timestamps or random values, so
the builder produces byte-identical files for identical JSONL input.

| Part | Bytes | Contents |
|---|---:|---|
| File header | 64 | `OZSTORE1`, version `1`, header length `64`, flags/reserved zero, SHA-256 of bytes 0..32 at 32..64 |
| Record frame | 64 + payload | `REC1`, flags zero, `seq` u64, payload file offset u64, payload length u32, reserved zero, payload SHA-256 at 32..64, then UTF-8 payload |
| Checkpoint `<path>.checkpoint` | 80 | `OZCKPT01`, version `1`, flags zero, generation u64, committed bytes u64, committed records u64, reserved zero, SHA-256 of transcript bytes `0..committed_bytes` at 48..80 |

Checkpoint writes use a same-directory temporary file, `fsync`, atomic rename
and parent-directory `fsync`. On open:

1. The header magic/version/length/flags/reserved bytes and self SHA-256 are
   checked; malformed or truncated headers are rejected.
2. If the checkpoint exists and `checkpoint.bytes <= file_len`, the SHA-256 of
   the committed prefix is compared with the checkpoint digest. A mismatch is
   rejected as corruption. Frames in the committed prefix are strictly
   validated and must match the checkpoint record count and boundary.
3. If the transcript is shorter than the checkpoint length (truncated tail),
   complete valid frames are scanned from the header, the file is truncated to
   the last complete valid record, generation increments, the checkpoint is
   rewritten and `integrity` is `"recovered"`.
4. Bytes after the checkpoint length (write-after-checkpoint) are scanned:
   complete valid frames are recovered and checkpointed; incomplete or garbage
   tails are truncated to the last complete valid boundary. The checkpoint is
   rewritten with generation + 1 and `integrity` is `"recovered"`. A later open
   with an intact checkpoint reports `"ok"` and the repaired generation.
5. Without a checkpoint, the file is scanned from the header; a truncated tail
   is repaired and an initial generation-1 checkpoint is written.
6. Each `append` checks the file length, writes the frame, `fdatasync`s the
   data, and atomically rewrites the checkpoint with the incremental prefix
   SHA-256 and generation + 1. A failed checkpoint write rolls the file length
   back. Two open handles hold independent read-only mappings; an append
   refreshes the writer's mapping, while a later append from a stale handle
   reports a length-changed error.

## CLI builder

```sh
target/release/session-store-build <input.jsonl> <output.transcript>
```

Each nonblank JSONL line is either a bare JSON string or an object with a
string `"text"` field (optional `"role"` and other fields are ignored). Empty
lines are skipped. Existing output and checkpoint files are removed first.
On success it prints one JSON line:

```json
{"path":"...","bytes":...,"records":...,"generation":...,"integrity":"ok","sha256":"..."}
```

Malformed JSONL or missing `"text"` exits nonzero and removes partial output.

## Validation coverage

Rust unit tests (`8 passed`) cover append/read/meta/stats, borrowed slice
pointers inside the mapping, malformed headers, out-of-range indices, lazy
invalid-UTF-8 rejection, truncated payload and header recovery, checkpoint
SHA-256 mismatch, write-after-checkpoint recovery/truncation, and two
concurrently mapped handles.

JS integration test (`9 checks` passed identically on Node `v20.5.1` and Bun
`1.5.0`) covers API surface, exact stats/meta/offset/SHA calculations, Unicode
and empty messages, closed/unknown handles, out-of-range/invalid indices,
malformed headers, invalid UTF-8 bytes, truncated tails on reopen, checkpoint
SHA mismatch, write-after-checkpoint, two handles mapping the same file,
deterministic CLI output compared byte-for-byte, and malformed JSONL rejection.

## Benchmark

`node run_benchmarks.cjs --output report.json` generates a deterministic
650-turn JSONL input (52,000-byte payload per turn; 33,800,000 payload bytes;
34,733,725-byte JSONL; 33,841,664-byte transcript = 32.274 MiB, SHA-256
`580ac4a15a60ff6916db2245942793825c6b8f8b14b074c29585388ab8fa9e08`), runs the
builder under Node 20 and Bun 1.5.0, opens the transcript, reads 12 viewports
of 40 messages (480 reads, 24,960,000 bytes copied), and samples Linux
`/proc/self/smaps_rollup` PSS/RSS in KB. Create includes 650 durable fsync
appends and atomic checkpoints; map includes full header/checkpoint/record
validation and read-only mmap setup.

| Metric | Node 20.5.1 | Bun 1.5.0 |
|---|---:|---:|
| Create (`session-store-build`, ms) | 6,409.60 | 6,148.82 |
| Map/open (`open()` ms) | 47.51 | 46.56 |
| Viewport reads (ms, 480 msgs / 24,960,000 B) | 5.54 | 10.38 |
| µs per message read | 11.54 | 21.63 |
| Baseline PSS / RSS (KB) | 43,932 / 63,276 | 47,990 / 50,388 |
| After map PSS / RSS (KB) | 45,389 / 64,796 | 48,112 / 50,512 |
| After reads PSS / RSS (KB) | 57,141 / 76,548 | 74,024 / 76,424 |
| After-map → after-reads PSS delta (KB) | +11,752 | +25,912 |

The after-map PSS delta stays small because only metadata is allocated and the
fresh mapping is demand-paged; reading the selected viewports faults the
corresponding file-backed pages, which appear as shared PSS/RSS in KB without
copying the full transcript into a JS string. Full per-runtime numbers and
deltas are in [report.json](report.json).
