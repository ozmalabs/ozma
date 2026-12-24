# W6 matched I3/E3 runner

Scope: [tiered intent I3/E3](../../../../docs/ozma-web-client-intent-tiering.md#e3--measure-the-complete-task),
local cooperating loopback fixture only. This directory is self-contained; it
uses the unmodified `../../fixture.py`, `../../index.html` and
`verify.EXPECTED` / `verify.PATHS` as the oracle. It does not edit coverage,
recovery, ledger or view contracts in sibling directories.

The A-only smoke and the first A/B/C integration block are diagnostic.
See [W6 qualification](../README.md) for the noise gate and measured scope.

## Requirements

- System `python3` with `psutil` and Playwright installed.
- `Xvfb` (the runner starts a private headed Chromium display, not a user
  desktop).
- Chromium `159.0.8154.6` at the default path
  `~/.cache/ms-playwright/chromium-1255/chrome-linux64/chrome`,
  configurable with `--executable` or `W6_CHROMIUM`. The older Playwright
  chromium-1208 build is not used.
- For B/C only, the sibling view binary
  `../view/target/release/w6-view` (override with `--view-binary` or
  `W6_VIEW_BINARY`). It is invoked as
  `w6-view --mode native|package --port N` and must not perform an automatic
  read or print a stdout greeting. Each stdin JSONL
  `{"action": ...}` receives exactly one flushed JSON object with keys
  `ok`, `snapshot`, `focus`, `anchor`, `handoff`, `error`.

## Protocol implemented

For each of the 8 scenarios

```
implementation: native | package
sequence:       mixed | read-only
lifecycle:      cold | warm
```

the schedule runs, in order:

1. **Six matched A/A noise blocks** (`aa-01` .. `aa-06`), two A arms each.
2. **Six matched A/B/C blocks** (`abc-01` .. `abc-06`), rotating all six
   orders (`ABC`, `ACB`, `BAC`, `BCA`, `CAB`, `CBA`).

Every arm resets its browser profile/context, fixture server request log,
seven fixed synthetic background tabs and Rust view state. The full protocol
uses **1800 s per arm** by default. The arm/task schedule and pressure
sequence are identical across arms (recorded in checkpoint configuration).

### Arms and lifecycle

- **A**: ordinary unmodified W6 site driven by Playwright Chromium (headed
  under Xvfb) with B2 enabled. The fixture API follows the five-step
  `verify.EXPECTED` workflow and four `verify.PATHS` API requests.
- **B**: typed view (`w6-view`) handles the workflow while the fixture page
  remains resident (retained) in the browser. Handoff navigates the retained
  page afresh and verifies the initial state and single API read.
- **C**: typed view handles the workflow with no fixture page resident.
  - `cold`: the fixture page is never opened during the task; a mixed-sequence
    handoff opens the full site cold and records its cost/restore time.
  - `warm`: the fixture page is opened at setup, checked for B2 eligible-clean
    status, released (closed), and later reopened on handoff as a warm restore.
    Release is refused if the page is not clean/eligible; the arm fails closed.

`mixed` runs read `a` → paginate `older` → events `events` → switch channel
`b` → cached return `a` → full-site `handoff`. `read-only` runs the same read
steps without events or handoff. Requests, snapshots, focus/anchor shape and
scroll-anchor offsets are checked against `verify.EXPECTED` / `verify.PATHS`
on every attempt; mixed handoff is counted in coverage/time but must not make
requests from `w6-view` (a C full-site browser load is counted separately as
L0 work). Cached `b`/`a` switch bursts after the workflow add channel-switch
latency samples without requests.

### B2

- Releases/freezes are attempted **only after** `inspect_b2_page` proves the
  page is clean and eligible: fixture origin/path, complete ready state,
  actual site script marker, rows present, no dirty inputs/contenteditable,
  no active media/auth form/download, no failed status and no unknown
  inspection result. Unknown or dirty pages are retained, never evicted.
- The default pressure sequence is one deterministic midpoint pressure event
  (`--pressure-sequence none|midpoint|periodic`, `--no-pressure`,
  `--pressure-at-ratio`, `--pressure-hold-seconds`, `--pressure-every-seconds`).
  A's active page is protected, B's retained clean page may be frozen and
  restored through CDP `Page.setWebLifecycleState`, and C releases only an
  eligible clean page. Planned versus applied pressure, freeze/restore
  results and eligibility are recorded per arm. For the three-hour repeat use
  `--duration-hours 3 --pressure-sequence periodic --pressure-every-seconds 1800`.

### Metrics and instrumentation

- Whole-tree PSS samples at 1 Hz: Chromium process subtree (excluding the
  Playwright Node driver) plus `w6-view` and its children, read from
  `/proc/<pid>/smaps_rollup`. Records PSS, SwapPss, process count, renderer
  process count, peak, steady median, integrated MiB·seconds, sample overhead,
  missing/gapped/incomplete samples.
- CPU time, system available memory, swap usage, swap I/O (`/proc/vmstat`),
  pressure stalls (`/proc/pressure/*`), GPU memory snapshot once at
  start/end (sysfs DRM or `nvidia-smi`, marked unknown if unavailable).
- RAPL package energy via `/sys/class/powercap/intel-rapl:*` (wrap aware).
  On this host `energy_uj` is unreadable by the test user, so energy is
  **unknown**; decisions fail closed rather than assume zero.
- Snapshot JSON bytes per action, completion time (cold first attempt, warm
  median), input-to-correct-view, input-to-paint (browser double-rAF;
  typed-view contract has no pixel/paint provider so it is reported
  **unknown**), restore/handoff p95 with sample counts.
- Provider instrumentation records actual site-script execution
  (`window.OzmaMessageList`, rendered rows, component resource entries),
  fixture renderer residency, browser renderer process count and view process
  residency at setup/pressure/handoff/end. Failures to observe are recorded as
  unknown, not inferred.
- Coverage records all attempts, completed/failed attempts, handoffs,
  completed L3/L0 tasks, unsupported handoff tasks, failure reasons and time
  spent back at L0.

### Checkpoints and sanitization

Every arm writes an atomic, sanitized raw JSON checkpoint under

```
<out>/arms/<implementation>-<sequence>-<lifecycle>/<block>-slot<N>-<arm>.json
```

(e.g. `native-mixed-cold/abc-01-slot2-B.json`; smoke is `<out>/smoke-a.json`).
`--resume` skips checkpoints whose config digest and task label match. Raw
samples, action records, pressure/B2 events, instrumentation and server paths
are included; tokens/secrets/password/cookie fields, bearer credentials, URL
userinfo and secret query parameters are redacted, non-finite numbers become
null, and files are written with `json.dump(..., allow_nan=False)`.

`<out>/summary.json` contains per-arm summaries, per-block paired differences,
A/A variation ranges and decisions separately for `native` and `package`.
Decisions fail closed (`inconclusive` / `fail_closed: true`) on short or
diagnostic runs, missing energy, missing paint, missing/gapped/incomplete
samples, missing instrumentation, insufficient completion/switch/restore
samples, unverified B2 pressure, missing AA noise, parity failure or arm
failure. Claims are `supported` only when the paired reduction/saving exceeds
the largest absolute A/A noise in at least five of six blocks, there is no
regression beyond A/A noise in median completion, p95 input or energy, and
parent responsiveness targets hold. `stop_adapter_expansion` is set when C
loses after handoff in the mixed sequence (or completion/energy regresses);
B-only latency is reported separately.

## Commands

Run tests (fast, no browser or B/C collection):

```sh
cd ozma/scripts/intent_pilot/w6/matched
python3 -m unittest -v test_matched.py
```

A-only smoke (uses the configured Chromium under Xvfb, seven backgrounds and
the full A workflow, no B/C/w6-view):

```sh
python3 runner.py --smoke-a --diagnostic --arm-seconds 3 \
  --task-interval 1 --switches-per-task 1 --out /tmp/w6-a-smoke
```

Full run uses 1800 s arms; short diagnostic override:

```sh
# Full protocol (very long: 240 arms total)
python3 runner.py --out results/full

# Short diagnostic; checkpoints and decisions still marked diagnostic
python3 runner.py --diagnostic --out results/diag

# Filter to one scenario or one block / arm for integration
python3 runner.py --scenario native:mixed:cold \
  --block-kind abc --block-index 1 --diagnostic --out results/one-block
python3 runner.py --scenario package:read-only:warm \
  --sequence read-only --lifecycle warm --diagnostic \
  --arm A --max-arms 1 --out results/a-only

# Three-hour winner repeat with pressure/restore (after integration)
python3 runner.py --duration-hours 3 --pressure-sequence periodic \
  --pressure-every-seconds 1800 --out results/repeat-3h
```

CLI filters: `--scenario impl:sequence:lifecycle` (repeatable/comma),
`--implementation`, `--sequence`, `--lifecycle`, `--block-kind`,
`--block-index` (1..6, comma list), `--arm`, `--max-arms`. `--executable`
selects Chromium; `--view-binary` selects the sibling view. `--no-pressure` or
`--pressure-sequence none` disables pressure.

## Smoke evidence

The A smoke run on this host completed with `ok: true` and parity passed
(24 ledger rows checked across 3 attempts, seven fixed backgrounds, PSS
1 Hz samples, zero missing samples). RAPL energy was reported unknown due
`PermissionError` on `intel-rapl:0/energy_uj`, as expected; GPU memory was
read once via `nvidia-smi`; browser input-to-paint p95 was measured. No B/C
arms were run.
