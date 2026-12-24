# I0/E0 headroom for W6

Scope: `ozma/scripts/intent_pilot/w6/headroom` only. This implements the I0/E0
pieces from `docs/ozma-web-client-intent-tiering.md` (E0–E3) against the
existing W6 fixture and the aligned Chromium:

- `$HOME/.cache/ms-playwright/chromium-1255/chrome-linux64/chrome`
  (Chrome for Testing `159.0.8154.6`) — used headed under Xvfb because the
  default Playwright `chromium-1208` executable crashed in headed verification
  while `chromium-1255` passed.
- System `/usr/bin/python3` with Playwright `1.58.0`, psutil `5.9.8`, and
  `websocket-client` (for the browser DevTools endpoint in the B2 lifecycle
  probe).

## Files

| File | Purpose |
|---|---|
| `memory_probe.py` | E0: seven fixed background tabs plus the W6 fixture as tab eight, cross-site and same-site topologies, six matched A/A noise pairs followed by six matched release pairs per scenario, equal steady windows sampled at 1 Hz. |
| `b2_lifecycle.py` | I0 B2 controls: eligibility policy, protected dirty-edit/unknown retention with recorded cost, and real Chromium freeze/resume plus discard/restore through `chrome://discards`, with injected lifecycle/dirty-edit instrumentation and no-replay checks. |
| `policy.py` | Pure B2 eligibility/retention policy: only a foreground page on an approved origin without protected/dirty/unknown state is eligible; everything else is retained. |
| `sampling.py` | Whole-tree Linux PSS (`smaps_rollup`) for the Chromium process tree; excludes the Playwright Node driver. |
| `metrics.py` | Trapezoidal integrated PSS (`MiB*seconds`), window summaries, matched-pair noise rule, path sanitization. |
| `test_headroom.py` | 18 unit tests for policy, integration, noise rule, negative-savings handling, and sanitization. |
| `results/e0-memory.json` | Raw sanitized 1 Hz samples and per-pair summaries from the run below. |
| `results/b2-lifecycle.json` | B2 eligibility, retained costs, lifecycle instrumentation, request logs, and memory stage samples. |

No files outside `headroom/` were edited, and no commits were made.

## E0 method and measured results

Run: 2026-12-23T23:21:19Z, headed Chromium `159.0.8154.6` under `xvfb-run`
(`display :100`), seven backgrounds + fixture, `--seconds 3 --pairs 6`.
Every steady window was 1 Hz with four raw samples; all 48 windows had
`sample_count=4` and ~3 s duration. Each scenario ran all six A/A noise pairs
first, then all six release pairs; B2 classified the fixture foreground page
as eligible and fixed backgrounds as retained before every release. Raw
samples are in `results/e0-memory.json` (keys `aa_pairs[].first.samples`,
`aa_pairs[].second.samples`, `release_pairs[].before.samples`,
`release_pairs[].after.samples`; sanitized fields are elapsed seconds, tree
PSS MiB, process count).

Frozen decision rule (per scenario): median matched-release savings in
integrated PSS (before minus after, `MiB*seconds`; negative savings do not
count as headroom) must strictly exceed the largest absolute matched A/A
integrated-PSS difference. Equal means stop-noise.

| Scenario | A/A absolute deltas (`MiB*s`) | Largest abs A/A | Release savings (`MiB*s`, signed) | Median release savings | Decision |
|---|---|---:|---|---:|---|
| cross-site | 9.726, 1.998, 5.004, 0.778, 18.724, 1.802 | 18.724 | 18.103, 37.905, 30.179, 20.994, 24.948, 23.009 | 23.9785 | **continue** (5/6 pairs exceed max A/A; median 23.9785 > 18.724) |
| same-site | 2.229, 14.881, 10.464, 2.583, 30.779, 2.705 | 30.779 | 11.211, 14.276, 23.503, 16.943, 49.094, -6.457 | 15.6095 | **stop-noise** (1/6 pairs exceed max A/A; median 15.6095 <= 30.779) |

Explicit noise stop per scenario: `cross-site` has measurable headroom above
matched noise and continues; `same-site` is within matched baseline noise and
the memory experiment stops for that workload before building a service
adapter. Median PSS deltas are also visible in raw before/after summaries
(cross-site medians roughly 538→530 MiB; same-site roughly 533→526 MiB, with
one negative release pair).

## B2 controls and lifecycle measured results

Run: 2026-12-23T23:15:08Z, headed Chromium `159.0.8154.6` under Xvfb;
`results/b2-lifecycle.json` has `passed: true` and all 19 checks true.

- **Eligibility:** fixture foreground `eligible: true`; protected dirty-edit
  page `eligible: false` reason `dirty-edit`; unknown-origin `data:` page
  `eligible: false` reason `unknown-origin`; fixed background on the fixture
  origin `eligible: false` reason `not-foreground`.
- **Protected retention and cost:** a real input with text `unsent draft` was
  entered into a protected fixture tab; instrumentation recorded `dirty-edit`.
  The protected and unknown tabs were never released, remained open through
  the run, and the protected tab kept the same `loadId`/`loadAt` and draft
  value (`wasDiscarded: false`). Recorded whole-tree cost deltas:
  protected +98.45 MiB, unknown +5.85 MiB (includes one-time renderer setup).
- **Actual freeze/resume:** `chrome://discards` moved the hidden fixture tab to
  lifecycle state `frozen`; instrumentation for the initial load recorded
  `freeze` then `resume`; request log was identical before/during/after (zero
  replayed requests), same document load (no reload). Resumed lifecycle was
  `hidden`.
- **Actual discard/restore, no replay:** user gestures (`Load older`, `Apply
  events`) produced view `[[1,1],[2,1],[3,2],[5,1]]` and one `cursor=older` plus
  one `/events` request. `Urgent Discard` unloaded the tab (`discarded
  (urgent)`) with no network change; `Load` restored a new target/load with
  `document.wasDiscarded: true`, a new `loadId`, fresh view `[[3,1],[4,1]]`,
  and only the six read-only reload GETs (`/`, components CSS/JS,
  `/history?channel=a`, `/favicon.ico`). No `cursor=older`, `/events`, or POST
  was replayed; server-side request log through restore:
  `['/', CSS/JS..., '/history?channel=a', '/favicon.ico', '/?protected=1', CSS/JS..., '/history?channel=a', '/favicon.ico', '/history?channel=a&cursor=older', '/events?channel=a&after=0', '/', CSS/JS..., '/history?channel=a', '/favicon.ico']`.
- **Instrumentation trace:** injected script persisted tab-scoped events in
  localStorage (`__b2_headroom_instrumentation_v1`); fixture initial load
  events: `init, pageshow, visibilitychange, freeze, resume, ...`; restored
  load events: `init, pageshow` with `wasDiscarded: true`. Lifecycle stage PSS:
  before discard 484.86 → discarded 472.37 (−12.49 MiB) → restored 480.52
  (+8.15 MiB).

## Reproduce

From this directory with system Python 3:

```sh
cd ozma/scripts/intent_pilot/w6/headroom

/usr/bin/python3 -m unittest -v test_headroom.py

EXE="$HOME/.cache/ms-playwright/chromium-1255/chrome-linux64/chrome"

xvfb-run -a -s '-screen 0 1920x1080x24' \
  /usr/bin/python3 b2_lifecycle.py --headed --executable "$EXE" \
  --output results/b2-lifecycle.json

xvfb-run -a -s '-screen 0 1920x1080x24' \
  /usr/bin/python3 memory_probe.py --headed --executable "$EXE" \
  --seconds 3 --pairs 6 --output results/e0-memory.json
```

Both scripts default `--executable` to the aligned `chromium-1255` path when
present, print JSON to stdout, and write the report with `--output`. Pass
`--seconds`/`--pairs` only for smoke runs; the measured reports above use six
matched pairs per phase and equal 3 s steady windows.

## Notes and limits

- This follows the existing `memory.py` harness shape (Playwright-created tabs
  in one Chromium context, close eligible fixture, open `about:blank` shell,
  settle 1 s, 1 Hz PSS sampling). Playwright reports its page targets as
  visible even when not frontmost; background renderer sharing (same-site) and
  process-per-site behavior are still exercised, but background throttling is
  not part of this E0 estimate. The B2 lifecycle probe uses ordinary
  DevTools-targeted tabs in a Playwright-launched headed window so
  `chrome://discards` observes real hidden/frozen/discarded lifecycle states.
- Energy (`intel-rapl`) is not included here; the host had high unrelated load
  during measurement, which is why raw A/A variation is reported and the
  per-scenario stop decision is printed explicitly rather than smoothed.
