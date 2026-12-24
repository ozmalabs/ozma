# ozma_dispatch (J5 experimental dispatch)

Standalone Rust cdylib (`[workspace]`, lib `ozma_dispatch`, release artifact
`target/release/libozma_dispatch.so`) loaded as an N-API addon with
`process.dlopen()` from `preload.cjs`, plus a separate Rust selector binary
(`target/release/ozma-selector`). This is an opt-in experimental fast path for
one pure POSIX path operation pair over primitive strings; it is not production
enablement or a general JS lowering.

## Files

- `Cargo.toml`, `Cargo.lock`, `src/lib.rs` — dependency-free N-API addon.
- `src/bin/selector.rs` — separate Rust selector/launcher that validates the
  policy, canonical entry, optional pinned SHA-256, preload and addon, then
  `exec`s the unmodified `../host/target/release/ozma-js` host.
- `preload.cjs` — runner-owned CJS preload; loads `OZMA_JS_ADDON` via
  `process.dlopen`, wraps the built-in path functions, and syncs built-in ESM
  exports with `module.syncBuiltinESMExports()`.
- `tests/test_dispatch.py` — stdlib-only differential, control, error,
  selector, real pinned Copilot `--version`/`--help` and PTY tests, plus
  fixtures under `tests/fixtures/`.

No application files, host files or other repository files were modified.

## Dispatch policies

- `OZMA_JS_DISPATCH=basename-v1` — adapts `path.basename` only. `path.dirname`
  remains the original built-in and is not counted.
- `OZMA_JS_DISPATCH=posix-path-v1` — adapts both `path.basename` and
  `path.dirname` under the same aggregate counters.

The preload is active only on the main thread, when the dispatch marker is one
of the two policies above, when `OZMA_JS_ENTRY` is a canonical absolute entry
path (`fs.realpathSync(entry) === entry`) matching `process.argv[1]`, and when
`OZMA_JS_ADDON` is an absolute `.so` file. Any failed check leaves the built-in
path functions untouched and produces no output. The addon is loaded strictly
from `OZMA_JS_ADDON` with `process.dlopen()`.

### Selector

```sh
target/release/ozma-selector \
  --host ../host/target/release/ozma-js \
  --preload "$PWD/preload.cjs" \
  --addon "$PWD/target/release/libozma_dispatch.so" \
  --entry /canonical/path/to/index.js \
  --policy posix-path-v1 \
  [--entry-sha256 <hex>] \
  -- [application args...]
```

Only an explicit `--policy basename-v1` or `--policy posix-path-v1`, an
existing canonical entry, existing `.cjs` preload, existing absolute `.so`
addon, and (when supplied) matching entry SHA-256 enable dispatch. Otherwise
the selector clears the dispatch environment and executes the host on the
unchanged compatibility path without `--require`.

## Supported operation semantics

The wrapper intercepts `path.basename(path)` and under `posix-path-v1`
`path.dirname(path)` only when there is exactly one argument, the argument is a
primitive JS string, its UTF-16 length is at most 4096 code units, and it is not
a `new` call. Function `length` (`2` for basename, `1` for dirname) and property
descriptors are preserved. Suffix arguments, extra arguments, non-string
inputs, overlength strings and constructor calls use the original built-in
exactly (or throw the same non-constructible `TypeError`). There are no retries
after dispatch; errors thrown by the native operation propagate.

The addon reads and returns strings as UTF-16 code units through N-API
(`napi_get_value_string_utf16` / `napi_create_string_utf16`), so lone surrogates
and astral characters are preserved exactly. Node 22 POSIX semantics are
implemented over code units, including the Node 22 all-slash `basename` result
(`""`) and `dirname` `//` root behavior (`dirname("//a") === "//"`,
`dirname("///a") === "//"`, `dirname("///") === "/"`). Rust uses fixed bounded
stack scratch (maximum 4097 UTF-16 units = 8194 bytes including N-API's
terminator) and retains no argument or result path/content.

## Stats and attribution

No stats are emitted by default. With `OZMA_JS_STATS=1`, the exit handler writes
exactly one stderr line:

```text
OZMA_JS_STATS {"native_calls":...,"fallback_calls":...,"peak_scratch_bytes":...}
```

`native_calls` is measured in Rust; `fallback_calls` counts intercepted calls
delegated to the original built-in; `peak_scratch_bytes` is the measured maximum
stack scratch used in the process. No contents or paths are emitted.

With `OZMA_JS_STATS=1` and `OZMA_JS_ATTRIBUTION=1` only, the diagnostic also
includes immediate-caller counts:

```json
{"native_calls":28,"fallback_calls":0,"peak_scratch_bytes":184,
 "direct_entry_calls":9,"direct_dirname_calls":9,"direct_basename_calls":0}
```

Attribution lazily uses `node:util.getCallSites(2)` and compares frame 1's
`scriptName` (the immediate JS caller after the wrapper) with the pinned entry
path or its `file:` URL. It requests only two frames, never emits paths or
stacks, and counts immediate entry calls separately from transitive calls from
helper/internal scripts. `direct_entry_calls` is the sum of
`direct_basename_calls` and `direct_dirname_calls`. If `OZMA_JS_ATTRIBUTION=1`
is set without `OZMA_JS_STATS=1`, or by default, no stack collection or
attribution fields occur. Stats mode without attribution does not call
`getCallSites`.

## Tested evidence

Run from this directory:

```sh
cargo build --release --offline
cargo test --offline --all-targets
cargo clippy --offline --all-targets -- -D warnings
python3 -m unittest -v tests.test_dispatch
```

The test suite checks:

- Byte-for-byte differential output against the unmodified embedded host and
  reference Node 22 for `basename`/`dirname` over empty, slash, repeated-slash,
  `//` root, dot, Unicode, astral, lone-surrogate, NUL, max-length (4096) and
  overlength (4097) strings; suffix, extra-argument, `new`, primitive-non-string
  and object errors; ESM named/default and CJS `path` forms; property
  descriptors and function lengths.
- Direct addon validation/errors: argument count/type `TypeError`, overlength
  `RangeError`, measured counters and `peak_scratch_bytes`, no retained state.
- Main-thread/entry/policy/addon gating controls, symlink/non-canonical entry
  rejection, worker and fork child isolation, selector enable/disable and
  SHA-256 mismatch controls, stats-only (no attribution fields) and
  attribution-without-stats behavior, and immediate vs transitive attribution
  (helper module calls are not counted direct).
- Real pinned `@github/copilot` 0.0.369 (`index.js` SHA-256
  `8d92a3f72ae19ed0cc0b18cd4e37bac0f4bf198f78fe9532f52482c4d7f482cf`,
  unchanged before/after) in private homes under `/tmp/opencode` with offline
  env and no credentials. `--version` and `--help` are byte-exact (stdout,
  stderr and exit code) between baseline host and dispatch runs without stats;
  stats runs match baseline after removing the single stats line.

Measured real pinned app runs:

- `--version` and `--help`, policy `posix-path-v1`, stats+attribution:
  `native_calls=28`, `fallback_calls=0`, `peak_scratch_bytes=184`,
  `direct_entry_calls=9`, `direct_dirname_calls=9`,
  `direct_basename_calls=0` (the single basename hit was transitive, not
  counted direct; total dirname hits 27, 9 direct).
- Same commands, policy `basename-v1`: `native_calls=1`, `fallback_calls=0`,
  `peak_scratch_bytes=184`, all direct counts `0` (dirname untouched).
- Interactive PTY (40x120 private home, trust prompt shown, resized to 32x100
  and prompt redrawn, two Ctrl+C interrupts, clean exit 0) with
  `posix-path-v1` stats+attribution:
  `native_calls=53`, `fallback_calls=0`, `peak_scratch_bytes=266`,
  `direct_entry_calls=28`, `direct_dirname_calls=27`,
  `direct_basename_calls=1`. Baseline and dispatch both showed the trust
  prompt, redraw on resize, exited after two interrupts with status 0. PTY raw
  byte streams were not asserted identical because terminal redraw timing can
  vary; byte-exact checks are on `--version`/`--help`.

## Limitations

- This adapts the process-wide `path` built-in for importers in the experiment
  process, not individual JS call sites. Function identity, `toString`, stack
  frames and any cached references captured before preload can differ.
- Only one primitive string argument, <=4096 UTF-16 units, no suffix, no extra
  arguments and no `new`; all other inputs fall back to the original function.
  The wrapper retains only the pinned entry configuration needed for gating and
  attribution, never per-call arguments or results.
- WASM/native child threads or worker threads are deliberately inactive;
  forked children whose `argv[1]` differs from the pinned entry are inactive.
- `getCallSites` attribution is diagnostic only, adds per-hit stack overhead and
  is only compiled into behavior when stats+attribution are both explicitly
  enabled. Immediate matching depends on V8 `scriptName` being the pinned entry
  path or `file:` URL; unknown/eval/internal frames are not counted as direct.
- Stats exit output only occurs on normal process exit; fatal signals/aborts may
  not emit it. Stats/attribution are not timing measurements and do not prove
  any memory or speed benefit. String round-trip overhead may exceed the
  original operation.
- PTY testing uses only the trust prompt/resize/two-interrupt/exit behavior in
  disposable homes; it does not log in, use credentials, store transcripts,
  approve tools, or make provider calls. PTY raw output is not guaranteed
  byte-identical due to terminal timing/redraw.
- Linux x86-64 with Node 22/libnode N-API only; not a production runner and not
  enabled by default.
