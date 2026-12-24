# Pure reducer comparison

DOM-free edit/delete/add/row reducer on one owned synthetic fixture derived
from `fixture.py` channel `a`. Same semantics and common input for native Rust,
direct wasm32 (Rust, no imports, Node host) and plain Node JS. No browser, DOM,
network, third-party packages or downloads. Only this directory is added.

Each `BATCH` replays independently from the initial `ROW`s. `EDIT` updates a
row in place, `DELETE` removes it, `ADD` appends; missing edit/delete and
duplicate add are ignored and counted. Canonical output is one line per batch:
`BATCH <label> rows=<n> applied=<n> ignored=<n> state=<id>:<rev>:<text>;...`
(`-` when empty).

## Commands

From this directory with the existing local toolchains:

```sh
./build.sh
node js_runner.js input.txt
node wasm_runner.js build/reducer.wasm input.txt
./build/reducer-native input.txt
python3 compare.py --json results/timing.json
```

`build.sh` compiles `rust_reducer.rs` twice with local `rustc`: native binary
and `wasm32-unknown-unknown` `cdylib` (`-C panic=abort -C lto -C strip=symbols`).
`compare.py` runs all available implementations, checks byte-identical output,
runs `--bench N` hot loops over full parse+reduce repetitions, and records
one-shot process wall time. `build/` is ignored; `results/timing.json` is the
saved run.

## Local results · 23 December 2026

Linux 6.8.0-151 x86-64; rustc 1.100.1; Node 20.5.1. `build/reducer.wasm` is
30,106 bytes, has zero imports, and Node `WebAssembly` is available. All three
outputs match:

```text
BATCH 1 rows=4 applied=3 ignored=0 state=1:1:a-1;2:1:a-2;3:2:a-3-edited;5:1:a-5
BATCH 2 rows=4 applied=3 ignored=0 state=1:1:a-1;3:3:a-3-revised;4:1:a-4;6:1:a-6
BATCH 3 rows=4 applied=0 ignored=3 state=1:1:a-1;2:1:a-2;3:1:a-3;4:1:a-4
BATCH 4 rows=4 applied=0 ignored=0 state=1:1:a-1;2:1:a-2;3:1:a-3;4:1:a-4
```

Output SHA-256: `ed2ddbfbb73dbb1844dcf5407e3e18f67182429066f162fe36feeb0b6f8846a8`.
Input SHA-256: `9a394f5e9220b3a151d7410fc6a053adcfeaecc389d2d8fa67bdb91a587b12c6`.

Median of 7 trials x 20,000 repetitions; one-shot process median over 15 runs:

| Implementation | Hot ns/iteration (range) | One-shot process ms |
|---|---:|---:|
| Native Rust | 2,937 (2,864–2,967) | 0.78 |
| Direct wasm32 + Node host | 4,539 (4,410–4,965) | 23.65 |
| Node JS | 6,325 (6,142–6,426) | 22.26 |

A prior identical run gave 2,990 / 4,496 / 6,292 ns per iteration, so ordering
was stable here. These are single-machine observations on one tiny fixture,
not a language ranking or a Wren/Javy result.

## Limitations and context

**Wasmtime control.** After `./build.sh`, run `python3 limits.py` in a Python
environment with `wasmtime==38.0.0`. The [recorded run](results/limits.json)
trapped on one fuel unit and on an already-expired epoch deadline. After each
trap a fresh store produced all 307 expected bytes and rejected growth past
4 MiB. Its linear memory was 1,245,184 bytes; that excludes runtime overhead.
This checks expiry at entry, not interruption latency during ongoing work.
The local experiment used an isolated temporary Python package directory.

- The [Javy control](../javy/README.md) checks this input for parity, then
  reports timings from a separate JSON workload using a temporary pinned CLI.
  Those cold process times are not part of this ranking.
- **clang direct wasm unavailable locally**: clang 18.1.3 is present but
  `wasm-ld`/`ld.lld` is absent, so clang could not link wasm. Direct wasm was
  instead built by rustc's bundled linker. No toolchains were downloaded.
- **Wren unavailable locally** and not run. Per the tiering doc, Wren runs a
  JS engine and direct Wasm under Wasmtime. The separate `limits.py` test
  exercises Wasmtime directly, outside the Wren browser.
- **Timing caveats**: hot timing includes parsing each repetition; native
  uses Rust `Instant`, JS uses `hrtime`, wasm timing includes one JS-to-wasm
  call and input copy per repetition. Node and wasm process medians include
  Node startup; native includes process spawn. Two separate processes/clock
  sources, no CPU pinning, background load and allocator effects limit
  precision. Only one-shot wasm instance creation is reflected in process
  time, not in a controlled startup breakdown. No peak memory was measured.
- **Scope**: owned static fixture only; no DOM, browser integration, real
  session data, network, permissions or production claims. Primary project
  references: <https://github.com/sachahjkl/wren> and
  <https://github.com/bytecodealliance/javy>; local context is
  `docs/ozma-web-client-intent-tiering.md`.
