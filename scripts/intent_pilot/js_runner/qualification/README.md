# ozma-js selection/preload/dispatch qualification harness

This directory contains a Python integration qualification harness for the
selection wrapper, preload and dispatch addon over the real pinned
`@github/copilot/index.js` entry:

```
/tmp/opencode/ozma-js-feasibility/node_modules/@github/copilot/index.js
```

It uses only an isolated temporary HOME/TMPDIR/work directory and an
explicitly allow-listed environment with no account, token or credential
variables. It does not log in, approve tools, or edit the Copilot package.

## Run the real integration (final step)

From this directory, once the sibling artifacts are ready:

```sh
python3 qualify.py
```

The defaults are resolved relative to this directory and the absolute paths
required by the task:

```sh
../selection/target/release/ozma-run \
  --host ABS/ozma/scripts/intent_pilot/js_runner/host/target/release/ozma-js \
  --preload ABS/ozma/scripts/intent_pilot/js_runner/dispatch/preload.cjs \
  --addon ABS/ozma/scripts/intent_pilot/js_runner/dispatch/target/release/libozma_dispatch.so \
  --stats [--disable] ABS_ENTRY [args]
```

All paths are resolved to absolute paths before invocation. `--stats` is used
for every wrapper invocation, with `--disable` placed after `--stats` for the
disabled mode. The default pinned entry hash is
`8d92a3f72ae19ed0cc0b18cd4e37bac0f4bf198f78fe9532f52482c4d7f482cf`.

The harness prints sanitized JSON to stdout and writes the same report to
`results/qualification.json` (override with `--output`). It exits `0` only when
every check passes. Optional overrides exist for paths, `--entry-sha256`,
`--changed-entry`, `--output` and `--timeout`; the hash override is only for the
mock self-test.

Requirements: Python 3.12+ with `pexpect` and `psutil`. The mock self-test also
needs `gcc`.

## What is checked

1. **Byte-exact `--help` and `--version` across three modes**
   - direct host `ozma-js ENTRY FLAG`
   - `ozma-run ... --stats --disable ENTRY FLAG`
   - `ozma-run ... --stats ENTRY FLAG`

   Stdout must match byte-for-byte across all three modes, exit codes must be
   zero, and stderr after removing only the documented `OZMA_JS_*` marker lines
   must also match the direct host byte-for-byte. Identity SHA-256 hashes are
   recorded for stdout, residual stderr, the entry, and the package tree.

2. **Real PTY lifecycle in all three modes**
   - startup at 40x120 until `Confirm with number keys`
   - resize to 32x100 and wait for the confirmation prompt to redraw
   - two `Ctrl-C` interrupts, requiring the second interrupt for exit
   - clean exit status `0` with no terminating signal

   During the confirmation screen, `/proc/<pid>/exe` and `/proc/<pid>/maps` are
   inspected for the host process in the process tree (including when
   `ozma-run` spawns rather than execs the host):
   - the host executable resolves to the configured `ozma-js` binary in every
     mode
   - the dispatch addon is mapped in enabled mode, at the configured path
   - the addon is not mapped in disabled or direct-host mode

3. **Marker and stats contract**
   - stderr for wrapper runs contains
     `OZMA_JS_SELECTION {"selected":bool,"reason":string}`; enabled selects
     `true`, disabled selects `false`
   - enabled `--stats` runs contain
     `OZMA_JS_STATS {"native_calls":int,"fallback_calls":int,"peak_scratch_bytes":int}`
     with non-negative integers
   - the enabled PTY run requires stats to be present and
     `native_calls + fallback_calls > 0`
   - direct-host runs emit no wrapper markers

4. **Separate untimed attribution diagnostic (`posix-path-v1`)**
   - one enabled `--help` run with `--stats` uses the same `ozma-run` CLI,
     isolated temporary HOME and the base allow-listed environment plus only
     `OZMA_JS_ATTRIBUTION=1`
   - it is not timed and is excluded from all benchmark comparisons
   - its `OZMA_JS_STATS` must include non-negative integer fields
     `direct_entry_calls`, `direct_dirname_calls`, `direct_basename_calls`
   - required constraints:
     `direct_entry_calls > 0`, `direct_dirname_calls > 0`,
     `direct_basename_calls >= 0`,
     `direct_dirname_calls + direct_basename_calls == direct_entry_calls`, and
     `direct_entry_calls <= native_calls`
   - `--help` stdout and residual stderr must still match the direct host
     byte-for-byte

   All benchmark timing runs are explicitly checked to have
   `OZMA_JS_ATTRIBUTION` absent (`attribution_env_absent_in_timing_comparisons:
   true`).

5. **Negative controls**
   - **Missing addon**: the real pinned entry is run with `--addon` pointing to
     a guaranteed-missing path. The selection marker must report
     `selected:false` with a reason. A fallback exit `0` must match direct host
     `--version` byte-for-byte; a fail-closed non-zero exit must include an
     error diagnostic. No non-zero dispatch stats are allowed.
   - **Changed entry**: an independent dummy fixture
     `fixtures/changed_entry.mjs` (never the real package) is run through the
     wrapper with valid addon/preload/host and through the direct host. The
     wrapper must report `selected:false`; fallback output must match direct
     host byte-for-byte, or a fail-closed error must be diagnostic.

6. **Paired peak whole-tree PSS and wall observations**
   - three alternating pairs `AB`, `BA`, `AB` per workload
   - workloads: non-PTY `--help`, and the full PTY confirmation/resize/two
     `Ctrl-C`/clean-exit lifecycle
   - A = enabled, B = disabled, both via `ozma-run --stats` with one fresh
     isolated HOME per run and **without** `OZMA_JS_ATTRIBUTION`
   - peak whole-tree PSS is the sum of PSS over the launch process and all live
     descendants, sampled every 2 ms from `/proc/.../smaps_rollup`
   - wall time is monotonic from launch to exit/cleanup wait

   Raw pair values, medians and neutral paired differences
   (`enabled_minus_disabled`) are reported. **No speedup, memory saving, or
   other synthetic performance-gain claim is made or required**; the report
   explicitly sets `performance_gain_claimed` and `memory_reduction_claimed`
   to `false`.

## Isolation and integrity

Every process run gets a fresh temporary `HOME`, `TMPDIR`, XDG directories and
work directory, with `HOME`/`TMPDIR`/XDG variables pointing inside that temp
root. The environment is constructed from an allow-list (`PATH=/usr/bin:/bin`,
`LANG=C.UTF-8`, `TERM=xterm-256color`, offline Copilot settings, loopback-closed
`HTTP_PROXY`/`HTTPS_PROXY`). Credential variables are never included. As with
the existing demo, the proxy settings are not a network sandbox.

Entry and package-tree SHA-256 manifests are taken before and after all runs;
any change fails qualification.

## Rendered terminal equality (packaged build)

`rendered_terminal.py` independently checks the packaged
`/tmp/opencode/ozma-rc1/build` terminal through `unshare -Urn`, a private HOME
per run and one reused, cleaned synthetic empty work path. It uses a `pyte`
installed into a private scratch via `pip --target` (pass `--pyte-path`),
runs dispatch enabled, `--disable` and `--low-memory` with **no** `--stats`,
and compares pyte-rendered text, cursor and styling after an initial settled
state and after resize. It also reports normalized raw-stream token/byte counts
and byte-difference counts. Reports contain hashes/counts/booleans only, no
terminal content or paths.

```sh
python3 rendered_terminal.py --pyte-path /path/to/private/pyte
```

Default report: `results/rendered_terminal.json`.

## Mock self-test

The harness can be tested without depending on unfinished sibling artifacts:

```sh
python3 tests/test_self.py
```

It builds an independent mock C host and mock runner under a temporary
directory, exercises the full harness CLI including the untimed
`OZMA_JS_ATTRIBUTION=1` diagnostic, PTY resize/double Ctrl-C,
`/proc/maps` addon mapping, marker parsing, negative controls, paired
benchmarks, sanitization and report writing. The resulting sanitized mock
report is stored at `results/mock_qualification.json` and is clearly marked
`mock_harness_self_test: true`; its synthetic values are **not** real Copilot
integration results and no gain is claimed from them.

## Report files

- `results/qualification.json` — default output of the real final integration
  run (generated by the parent when siblings are ready; not present yet).
- `results/mock_qualification.json` — sanitized self-test output using the
  independent mocks in `mock/`. All paths are redacted (`<tmp>`,
  `<workspace>`, `<home>`).

No source files outside `qualification/` are read at runtime except the
configured artifacts and the pinned entry; no other directory is modified.
