# J12 static V8 heap-flags compatibility comparison

Separate experiment under `j12/render/static/` only. It uses the existing
`../render_compare.py` harness helpers **read-only** and the original pinned
embedded Node `v24.22.1` Copilot `1.0.63` app. It does not edit any existing
file or result, and does not touch confirmation flow, RC2, the governor or
the parent `render/` evidence. Python bytecode writing is disabled before the
read-only parent import so parent `__pycache__` files are not created.

## Arms and flags

Same real-PTY protocol as the render controls: six synthetic replies with
Unicode and syntax-highlighted TypeScript code, a `32x100 -> 24x80` resize
after turn 2, real PTY, deterministic loopback-only Anthropic Messages
server, private `unshare -Urn` namespace, empty reused work path, reset HOME,
documented credential-free BYOK environment, session-only folder trust and
no tool grants.

| Arm | Exact Node/V8 flags before `npm-loader.js` |
| --- | --- |
| `default` | none |
| `static_heap_flags` | `--heap-growing-percent=50 --max-semi-space-size=8` |

The loader and spawned app child are observed read-only through
`/proc/<pid>/cmdline`, `/proc/<pid>/exe` and `/proc/<pid>/maps` at four
settled points (`startup_trust_prompt`, `turn_00_settled`,
`resize_after_turn_02`, `turn_05_settled`). Only booleans/counts and the exact
flag names are saved; no command line or process path is saved.

## Run

Explicit `--output` is required, must resolve inside this `static/`
directory, and existing output files are refused unless `--overwrite` is
given explicitly. The `unshare -Urn` re-exec is guarded with a marker
environment variable (`OZMA_J12_RENDER_STATIC_REEXEC_GUARD=1`) and hidden
`--in-netns` flag, and re-execs **this static script only** (never
`render_compare.py`). Explicit output is validated before re-exec.

From this directory:

```sh
python3 static_heap_flags_compare.py \
  --pyte-path PATH_TO_PYTE \
  --output results/static_heap_flags_comparison.json

python3 -m unittest discover -s tests -v
```

## Saved evidence

`results/static_heap_flags_comparison.json`:
`overall_pass: true`, `issues: []`, `warnings: 3`
(raw-stream timing and emulated scrollback differences only).

- Pinned official package hashes match the Copilot 1.0.63 loader/index/app
  pins; embedded engine `v24.22.1`; pyte `0.8.2`.
- **Both arms clean exit**: `/exit`, `exit_status: 0`, no signal, zero
  observed processes still running after close (`process_count: 2` each
  observation).
- **Exact flags verified in loader and actual app child**: static arm has
  `--heap-growing-percent=50` count `1` and `--max-semi-space-size=8` count
  `1` in both processes at all 4 observations; exact pair is adjacent in the
  specified order in both; loader and app child are identified as direct
  parent/child with `index.js` entry, both executable matches the embedded
  engine, and embedded `libnode` is mapped in both. Default control has
  count `0` for both flags in loader and app child at all 4 observations
  (`default_verification_pass: true`, `static_verification_pass: true`).
- **Exact visible parity**: all 7 settled points match for full rendered
  text, per-cell styles, cursor x/y/hidden/attrs, modes and margins; stable
  code/message regions and dynamic UI regions also match separately. Every
  arm/turn matched 12/12 non-marker stable lines, 8/8 Unicode lines and 10/10
  code rows with 4 distinct code foreground colors. Resize after turn 2
  redrew `1666` bytes and kept 12/12 stable lines visible in both arms.
- **Raw stream differences reported honestly**: raw and normalized PTY
  streams differ on segments `turn_02`, `turn_03`, `turn_05` due
  animation/repaint timing; full-session `raw_byte_differences: 8974`,
  `normalized_byte_differences: 8829`, raw length delta `+777`, with
  normalized counts carriage returns `642` vs `691`, CSI `1876` vs `1940`,
  line feeds `460` vs `494`, text bytes `16515` vs `17036`, tokens `1903`
  vs `1967`. Settled visible parity still passes.
- **Scrollback limitations distinguished**: `pyte.HistoryScreen` scrollback
  capture is emulator-only and not a complete stable transcript. In this
  saved run history rows/hashes and prior-turn detection differed between
  arms (turn-5 history lines default `46` vs static `54`), alternate-screen
  sequences were seen in both arms, and no explicit in-app scrollback
  navigation key was tested. Resize reflow was compared; visible settled
  viewport parity is distinct from un-emulated/native scrollback parity.
  These are warnings/limitations, not hidden and not claimed as full
  scrollback parity.
- **Isolation**: `unshare -Urn` with only `lo`, no default route, external
  connect denied (`Network is unreachable`), loopback allowed, loopback-closed
  proxies, credentials absent, ambient environment replaced and exact env
  allowlist in both arms, reused same empty work path, reset HOME on same
  path, work empty before/after, no persisted trusted folder, disposable
  scratch cleaned, 6 message requests per arm with no auth headers, no tool
  grants.
- **Parent preservation / output guard**: every existing parent file
  preserved (`parent_file_count: 7`, digest before = after
  `0a9365451d16d82ce90688862c68c86d5abee8a544fd8f242b83c87e907623f5`);
  `render_compare.py` SHA-256 unchanged
  `bcb57798a0ac286af00cf777c80f5c30b825a0de46a980ebfeab7a43a0af13f6`;
  explicit output was inside `static/` and new; re-exec guard
  `OZMA_J12_RENDER_STATIC_REEXEC_GUARD` and `--in-netns` active.

## Tests

`tests/test_static_heap_flags.py`: 12 offline tests OK. Coverage:

- exact static flag pair/arm mapping and adjacent-order/count validation;
- guarded re-exec command targets this static script (not
  `render_compare.py`) with `unshare -Urn` and `--in-netns`;
- explicit output path must be inside `static/`, new unless `--overwrite`
  explicitly supplied;
- read-only parent-tree snapshot excludes `static/`;
- loader/app-child flag verification accepts only exact flags in both,
  rejects missing/wrong-order/non-direct/non-index/mismatched-exe cases and
  rejects any static flag in default control;
- limitations distinguish scrollback caveats and sanitized reports remove
  private paths/internal raw fields.

Artifact hygiene: the saved JSON contains only hashes, counts, booleans,
labels and the exact flag names; no raw terminal text, transcript, log,
command line, private path or PID is saved.
