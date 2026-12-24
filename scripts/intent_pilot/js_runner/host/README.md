# ozma-js host (J3/J4 initial gate)

This directory is a standalone Rust crate (`[workspace]`, binary `ozma-js`) that
runs JavaScript by calling the pinned Node 22 `libnode.so.127` **in process**.
It is a **Node compatibility fallback only**, not native graph execution and not
a production runner.

The Rust process links `libnode.so.127` and calls Node's own entry point through
a tiny C++ bridge:

```cpp
// csrc/bridge.cc
extern "C" int ozma_node_start(int argc, char** argv) {
  return node::Start(argc, argv);
}
```

`src/main.rs` forwards the original `argv` unchanged and returns Node's exit
code. No external `node`, `bun` or `copilot` process is executed for normal
scripts or for `child_process.fork`; fork re-spawns `process.execPath`, which is
the `ozma-js` binary itself.

## Layout

- `Cargo.toml`, `Cargo.lock` — standalone workspace crate, no third-party crates
- `build.rs` — compiles the C++ bridge with `g++`/`ar`, links the absolute
  `OZMA_LIBNODE` library, and records its directory as the binary RUNPATH
- `csrc/bridge.cc` — `extern "C"` wrapper around `node::Start(int, char**)`
- `src/main.rs` — argv-preserving Rust entry point and exit-status propagation
- `tests/fixtures/` — ESM/CJS, worker_threads, fork, TTY, lifecycle and wait probes
- `tests/gate.py` — stdlib-only gate harness (also uses `strace`, `readelf`, `ldd`)
- `repro/run.sh` — builds the release binary and regenerates `results/gate.json`
- `results/gate.json` — sanitized gate evidence

## Build

Requirements: Linux x86-64, Rust/Cargo, `g++`, `ar`, and Node headers in
`include/` beside `libnode.so.127`.

```sh
cd ozma/scripts/intent_pilot/js_runner/host
OZMA_LIBNODE=/tmp/opencode/ozma-js-feasibility/node_modules/@kungfu-tech/libnode-linux-x64/dist/node/libnode.so.127 \
  cargo build --release --offline
```

- `OZMA_LIBNODE` must be an absolute path to `libnode.so.127`. If unset, the
  build uses the feasibility path above.
- `OZMA_NODE_INCLUDE` may override the derived `include/` header directory.
- `CXX` and `AR` may override the compiler and archiver.
- Output: `target/release/ozma-js`. Its ELF has `NEEDED libnode.so.127` and a
  RUNPATH pointing at the configured libnode directory; rebuild if that
  directory moves.

## Run

```sh
target/release/ozma-js ENTRY.js arg1 "arg two"
```

Node options before the entry also work because argv is forwarded intact, for
example `target/release/ozma-js --no-warnings ENTRY.js`. `process.argv`,
`process.execPath`, `process.execArgv`, stdio, TTY/raw mode, signals, exit
codes and child IPC follow the embedded Node implementation without rewriting
the JavaScript source.

## Repro and gate

```sh
./repro/run.sh
```

This runs the release build with `OZMA_LIBNODE` and writes the sanitized
`results/gate.json`. Optional overrides: `OZMA_LIBNODE`, `OZMA_REFERENCE_NODE`,
`OZMA_COPILOT_ENTRY`, `CARGO`. The gate uses private temporary homes and
work directories, strips ambient credentials, and runs the original
`@github/copilot/index.js` 0.0.369 offline (`COPILOT_OFFLINE=true`,
`COPILOT_AUTO_UPDATE=false`, loopback-closed proxies, no credential variables).

Checked in `results/gate.json`:

- artifact/ELF link check and embedded Node `v22.22.3` (ABI 127) vs reference
  Node `v22.22.0` (ABI 127)
- argv preservation, relative entry, Node option before entry, `execPath`
- ESM, top-level await, dynamic import, CJS interop and `createRequire`
- CJS and ESM `worker_threads`, including SharedArrayBuffer/Atomics
- `child_process.fork` via `process.execPath` with IPC, args, execArgv and stdio
- non-TTY and PTY behavior: `isTTY`, dimensions, raw mode input, SIGWINCH
  resize, termios restoration
- exit codes, `process.exitCode`, uncaught exception, unhandled rejection,
  SIGINT/SIGTERM handlers and default signal termination
- `/proc/<pid>/maps` proof that `libnode.so.127` is mapped and no external
  node/bun/copilot executable is mapped, plus `/proc/<pid>/exe`
- `strace` execve evidence: one execve for a normal run, two for fork (both the
  `ozma-js` binary), one for copilot `--version`, with no external host exec
- byte-for-byte parity vs reference Node for copilot 0.0.369 `--version` and
  `--help` (same stdout, empty stderr, exit 0) and unchanged package tree hash

Current gate run: **pass** across all 11 checks. The package tree hash (106
files, ~139 MB) and `index.js` hash are identical before and after the runs;
no source file was modified.

## Scope

This gate establishes compatibility fallback behavior for one Linux x86-64
Rust/libnode host against Node 22 on the tested probes. The embedded libnode is
`v22.22.3` while the reference standalone Node is `v22.22.0` (same module ABI
127). It does **not** demonstrate native graph execution, translation of
JavaScript into native code, or production readiness.
