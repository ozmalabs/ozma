# J12 independent interactive rendered-terminal comparison

This directory is a separate J12 experiment. It does not modify sibling
experiments or `session/newer/pty_engine24.py` /
`qualification/rendered_terminal.py`.

It independently runs the original official `@github/copilot@1.0.63`
`npm-loader.js` through the embedded Node `v24.22.1` `ozma-js` host used by
`../../session/newer/pty_engine24.py`, in a real PTY inside a disposable
`unshare -Urn` user/network namespace. Each run uses:

- a fresh private HOME reset on the **same empty reused work path**;
- documented account-free BYOK environment and loopback-closed proxies;
- no credentials, no GitHub login, no ambient user state, no tool grants;
- a deterministic synthetic loopback Anthropic Messages SSE model server;
- a session-only default Yes folder-trust confirmation (not remembered);
- a real PTY at `32x100`, resized to `24x80` after turn 2;
- `5-10` configurable turns (default `6`), with Unicode, CJK, Greek, emoji,
  and a syntax-highlighted TypeScript code fence in every reply.

The comparison arms are:

| Arm | Node/V8 flags before `npm-loader.js` |
| --- | --- |
| `default` | none |
| `optimize` | `--optimize-for-size` |
| `extra_N` (optional) | any flags supplied by repeated `--extra-v8-flags` |

## Run

From this directory, with a pyte 0.8.2 installation passed via
`--pyte-path` (the harness adds pyte lazily; no private path is recorded):

```sh
python3 render_compare.py \
  --pyte-path PATH_TO_PYTE \
  --extra-v8-flags --max-old-space-size=512
```

Both `--extra-v8-flags --flag=value` and
`--extra-v8-flags="--flag=value --another"` forms are accepted. Each flag
string is split with `shlex` and inserted before `npm-loader.js`, producing
an additional measured arm compared against `default`.

Other useful options: `--turns 5..10` (default 6), `--initial-rows/cols`,
`--resize-rows/cols`, `--resize-after-turn`, `--quiet-seconds`,
`--prompt-timeout`, `--turn-timeout`, `--engine24`, `--package`, `--output`.
The default report path is `results/render_comparison.json`.

Unit tests (offline, no Copilot spawn or network):

```sh
python3 -m unittest discover -s tests -v
```

## Evidence from the saved run

`results/render_comparison.json` is the sanitized report from the final
integration run with the extra arm `--max-old-space-size=512`:

- `overall_pass: true`, `issues: []` (pass scope is settled rendered
  full/stable/dynamic state plus protocol/content checks; raw-stream and
  scrollback differences are reported in `warnings` and detail).
- Official package hashes match the pinned 1.0.63 loader/index/app hashes
  from `pty_engine24.py`; engine version `v24.22.1`; pyte `0.8.2`.
- Isolation: `lo` only, no default route, external connect denied
  (`Network is unreachable`), loopback allowed, credentials absent and
  ambient environment replaced in every arm, same work path reused empty,
  HOME reset on same path, work empty before/after, no persisted trusted
  folder, disposable scratch cleaned, `tool_grants: []`.
- Protocol: all 3 arms completed 6 turns and clean `/exit`
  (`exit_status: 0`, no signal), with 7 settled points per arm
  (`turn_00`..`turn_05` plus `resize_after_turn_02`): 21 snapshots total.
- Provider evidence per arm: 6 message requests, 0 count-token requests,
  marker present in every request body, streaming requested, all responses
  generated, `auth_header_names_present: []`.
- Content validation is independent of the completion marker: each turn
  matched 12/12 non-marker stable reply lines, including 8/8 Unicode lines
  and 10/10 syntax-highlighted code rows. Code rows carried 4 distinct
  non-default foreground colors and 211 styled cells. Completion waiting
  required both the server reply and the rendered expected lines, not a raw
  marker string alone (raw marker bytes can be split by TUI repainting).
- Resize: `32x100 -> 24x80` after turn 2 redrew (`redraw_bytes: 1659`) and
  kept all 12 stable reply lines visible in every arm.
- Settled comparison vs `default`, for both `optimize` and `extra_1`:
  full rendered text, per-cell styles, cursor x/y/hidden/attrs, modes and
  margins are equal at all 7 settled points; stable code/message regions and
  dynamic UI regions are also separately equal. Syntax highlighting and
  Unicode content are observed in every arm/turn.

### Raw stream differences (reported honestly, not hidden)

Raw PTY bytes are not byte-identical because animation/repaint timing emits
different numbers of frames/tokens, even though settled screens match:

- `optimize` vs `default`: raw stream differs on turn segments
  `turn_01`..`turn_05`; full-session `raw_byte_differences: 10499`,
  `normalized_byte_differences: 10375`, raw length delta `+1024`, with
  normalized differences in carriage returns (642 vs 699), CSI sequences
  (1875 vs 1971), line feeds (460 vs 500), text bytes (16512 vs 17109) and
  tokens (1902 vs 1998).
- `extra_1` (`--max-old-space-size=512`) vs `default`: raw stream differs
  on turn segments `turn_00`, `turn_04`, `turn_05`; full-session
  `raw_byte_differences: 3601`, `normalized_byte_differences: 3510`, raw
  length delta `-11`, with normalized token/line/text count differences.
- Normalization redacts private scratch/work/home/probe prefixes and UUIDs
  and tokenizes ANSI CSI/OSC/ESC; only hashes/counts are saved.

### Scrollback / unsupported cases

`pyte.HistoryScreen` did capture scrollback lines (0 at turn 0, then 18/36,
36 after resize, and 38-54 by turn 5 depending on arm), and all arms emitted
alternate-screen/repaint sequences. However, history rows/hashes differ on
some points (`optimize` turns 1-5, `extra_1` turns 4-5), and prior-turn
detection in history is timing-dependent/incomplete across arms. This is
reported as a warning/limitation, not suppressed: history is not a complete
stable transcript for this TUI's repaint model. No explicit in-app scrollback
navigation key was sent; resize reflow was exercised and compared. pyte is a
VT subset emulator; its captured mode set is reported rather than claimed as
full terminal support.

Other limits: synthetic deterministic loopback replies only (no real model
inference or production performance claim); results apply to the pinned
package/engine/OS/pyte combination; tool grants were not exercised.

## Artifact hygiene

The report contains only hashes, counts, booleans, labels and flag names.
Raw PTY streams/screens are held in memory for comparison and discarded;
no raw transcript, terminal text, log or private path is saved in
`results/`, this README, or tests. Sanitization runs over the entire report
before writing and strips internal `_` fields, regex-detected private paths
and UUIDs are normalized in stream hashes.

## Tests

`python3 -m unittest discover -s tests -v` -> 26 tests OK (15 render-control
tests plus 11 followup governor-compatibility tests). Render-control coverage:

- default/optimize/extra arm spec parsing and dash-valued CLI flags;
- deterministic synthetic reply Unicode/code markers and width limits;
- pyte stable-vs-dynamic region separation, scrollbar-border stripping,
  cursor/text/style difference detection, syntax/Unicode metrics, no raw
  display content in public snapshots, HistoryScreen capture;
- raw stream path/UUID normalization, byte/count diffs, report sanitization.

## Followup: forced-transition compatibility with actual governor preload

This is a **separate forced-transition compatibility followup**, not a
default-policy test. It does not replace `results/render_comparison.json` or
the 15 existing render-control tests; those remain separate, and the
followup script records the existing report's before/after hash. Its own
report is `results/governor_visibility_comparison.json`.

It compares visible real-PTY behavior of stock Copilot 1.0.63 loader vs the
actual read-only `../governor/preload.cjs` loaded with `--require`:

```sh
python3 governor_visibility_compare.py --pyte-path PATH_TO_PYTE
```

- `stock`: no `--require`, no `OZMA_GOVERNOR_*` env, writes zero governor
  stats files.
- `forced_governor`: directly passes
  `--require ../governor/preload.cjs` to the embedded Node 24 engine before
  `npm-loader.js`, with numeric-only overrides `HIGH_MIB=1`, `LOW_MIB=0`,
  `INTERVAL_MS=20`, `MAX_DUTY_MS=300000`, `COOLDOWN_MS=1000`, and a
  disposable stats directory. These intentionally extreme values force the
  real preload to enter memory-saver mode during the test; they are **not**
  the default 560/460 MiB, 4 s duty / 15 s cooldown policy and are not a
  timing, memory-saving or default-policy claim.
- Same six-turn Unicode/syntax-highlighted-code + `32x100 -> 24x80` resize
  protocol, reused empty work path, reset HOME/stats paths, private
  `unshare -Urn` network namespace, synthetic loopback server, no
  credentials/tools, session-only folder trust.
- Governor is treated as a read-only input while parallel timed tests may be
  using it: no build, cargo, linker or edit is invoked. Before/after hashes
  match (`preload.cjs` `82207726b9c4b04da2c00054dd215a298682a82ff0fc3baf8d90c325398f9258`,
  `ozma_governor.node` `1acf7195d58e431e554c9fe095b9aad9848688c244fb8c9a7fe91052c511d6c9`).

### Saved followup result

`results/governor_visibility_comparison.json`: `overall_pass: true`,
`issues: []`, `default_policy_evaluation: false`,
`forced_transition_compatibility_only: true`,
`separate_from_default_policy_tests: true`.

- Both arms completed 6 turns, 7 settled points each, clean `/exit`
  (`exit_status: 0`, no signal), 6 message requests/arm, no auth headers,
  no tool grants, empty reused work path before/after, reset HOME, no
  persisted trusted folder, disposable scratch cleaned.
- Stock arm: `--require` absent, governor env absent, zero governor stats
  files.
- Forced arm app-child stats verified: 2 numeric-only stats files
  (loader parent + app child), parent/child ppid pair identified, child
  `addon_loaded: 1`, `init_status: 1`, `main_thread: 1`, child config
  `high_bytes: 1048576`, `low_bytes: 0`, `interval_ms: 20`,
  `max_duty_ms: 300000`, `cooldown_ms: 1000`.
- **Real activation**: app child `samples: 869`, `high_triggers: 1`,
  `apply_on_ok: 1`, `apply_failures: 0`, `active_ms_total: 19747`,
  `max_active_ms: 19747`.
- **Restored off at exit**: app child `exit_restores: 1`,
  `apply_off_ok: 1`, `apply_failures: 0`, `mode: 0`, `state: 0`,
  `enabled: 0`; loader parent also ended `mode: 0`, `state: 0`,
  `enabled: 0`.
- **Exact visible parity**: full rendered text, per-cell styles, cursor
  x/y/hidden/attrs, modes and margins equal at all 7 settled points; stable
  code/message regions and dynamic UI regions equal. Every arm/turn matched
  12/12 non-marker stable lines, 8/8 Unicode lines, 10/10 code rows with 4
  distinct syntax foreground colors. Resize redrew `1663` bytes and kept
  12/12 stable lines visible in both arms.
- Raw PTY streams differ due animation/repaint timing on all 6 turn segments
  (`raw_byte_differences: 13104`, `normalized_byte_differences: 12973`,
  raw length delta `+825`, with normalized token/line/text count
  differences) while settled rendered parity passes; reported as a warning,
  not hidden. `pyte.HistoryScreen` scrollback also differed (stock 34 vs
  forced 54 history lines at turn 5; prior-turn detection differed), reported
  as a limitation/warning.

Followup tests (`tests/test_governor_visibility.py`, 11 offline tests) cover
forced numeric setting validation and non-default labeling, stock-vs-forced
environment allowlists, numeric-only stats analysis, parent/app-child
coverage, real activation plus exit-restore acceptance and rejection gates,
public PID/path/raw-content privacy, and separate report/directory wiring.
The tests do not spawn Copilot or modify the governor.
