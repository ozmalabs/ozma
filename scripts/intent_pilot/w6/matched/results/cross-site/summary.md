# W6 matched diagnostic compaction

- Input: `w6-matched-cross`
- Arms loaded: 240 / expected 240
- Config: diagnostic=yes, arm_seconds=5, sample_interval=1, config_digest=sha256:fe8db62e81e39fff21932f75f73f9e42fdd9891261ef962c8c4cc57c5af4e551
- Build hashes: chromium=045558b2f167db04624e36d952496705418a85d87ff9b5fb55a8c40cc59201ae, fixture=2c6dff5bac43259f2a630ea77ed7f6ccec52e81400f580520f811aedcb5322fe, index=cda95449e6558909a57e2e85dbf1417ee939a2d6b973b05cdb4f799729c993c6, verify=2afdd6e43a02ae3544bcd098df07f9188fd3ba7717a76d0f93117b6cfab2eeab, view=63940ce30e4c7ac063ee417dfd67fa0e86742356bdf09b015e7e3a53c03d9c09, backgrounds=sha256:7ff30feb61d7db3ec8ebc4fedce18c9bbf207fd89bfd1e06004d29090ede68f5
- Build/config hashes consistent: yes
- Schedule: 240/240 expected arms present; all expected present=yes; all schedules verified=yes
- **No claims**: descriptive compaction only; no claim/decision verdicts are emitted.

## Schedule and coverage (all arms)

| Scenario | Arms | AA pairs | ABC blocks | Schedule | Att/Comp/Fail | Handoffs | L3/L0 | L0 s | Missing arms |
|---|---:|---:|---:|---|---:|---:|---:|---:|---:|
| native:mixed:cold | 30/30 | 6/6 | 6/6 | verified | 120/120/0 | 120 | 48/72 | 2.881 | 0 |
| native:mixed:warm | 30/30 | 6/6 | 6/6 | verified | 120/120/0 | 120 | 48/72 | 2.834 | 0 |
| native:read-only:cold | 30/30 | 6/6 | 6/6 | verified | 119/119/0 | 0 | 48/71 | 0 | 0 |
| native:read-only:warm | 30/30 | 6/6 | 6/6 | verified | 120/120/0 | 0 | 48/72 | 0 | 0 |
| package:mixed:cold | 30/30 | 6/6 | 6/6 | verified | 120/120/0 | 120 | 48/72 | 3.392 | 0 |
| package:mixed:warm | 30/30 | 6/6 | 6/6 | verified | 120/120/0 | 120 | 48/72 | 3.348 | 0 |
| package:read-only:cold | 30/30 | 6/6 | 6/6 | verified | 120/120/0 | 0 | 48/72 | 0 | 0 |
| package:read-only:warm | 30/30 | 6/6 | 6/6 | verified | 120/120/0 | 0 | 48/72 | 0 | 0 |

Per-arm coverage for all expected arms (including missing placeholders) is in `summary.json` under `coverage_all_arms` and in `arms/` compact arm files.

## Matched A/A noise maxima (max |second − first|)

| Scenario | Pairs | Integrated PSS (MiB·s) | Fixed 5 s PSS (MiB·s) | Steady median PSS (MiB) | Switch p95 (ms) | Completion median (ms) |
|---|---:|---:|---:|---:|---:|---:|
| native:mixed:cold | 6 | 105.965 | 97.627 | 19.22 | 1.2 | 14.27 |
| native:mixed:warm | 6 | 107.221 | 102.961 | 19.927 | 1.6 | 31.293 |
| native:read-only:cold | 6 | 462.619 | 466.843 | 94.13 | 11.2 | 38.184 |
| native:read-only:warm | 6 | 43.058 | 10.433 | 2.432 | 13.2 | 59.33 |
| package:mixed:cold | 6 | 154.029 | 106.245 | 22.019 | 11.1 | 37.288 |
| package:mixed:warm | 6 | 393.594 | 409.185 | 83.151 | 11.8 | 66.511 |
| package:read-only:cold | 6 | 111.673 | 111.129 | 22.3 | 1.3 | 11.25 |
| package:read-only:warm | 6 | 99.248 | 103.719 | 21.331 | 2 | 19.881 |

## Paired A − B/C descriptive deltas

Positive delta means the role had lower resource/latency than A. Per-block paired values, noise bounds, and missing markers are in `summary.json` under `scenarios.<scenario>.paired`.

| Scenario | Role | Blocks | mean Δ Integrated PSS (MiB·s) | mean Δ Fixed 5 s PSS (MiB·s) | mean Δ Steady median PSS (MiB) | mean Δ Switch p95 (ms) | mean Δ Completion median (ms) |
|---|---|---:|---:|---:|---:|---:|---:|
| native:mixed:cold | B | 6 | -34.904 | -33.723 | -5.995 | +23.570 | +302.159 |
| native:mixed:cold | C | 6 | +57.842 | +55.894 | +13.025 | +23.513 | +155.630 |
| native:mixed:warm | B | 6 | -42.356 | -46.745 | -8.368 | +25.252 | +324.380 |
| native:mixed:warm | C | 6 | +39.698 | +34.645 | +8.947 | +25.719 | +166.163 |
| native:read-only:cold | B | 6 | -19.761 | -16.339 | +0.325 | +197.110 | +503.492 |
| native:read-only:cold | C | 6 | +75.933 | +69.885 | +17.210 | +197.779 | +516.002 |
| native:read-only:warm | B | 6 | -12.658 | -17.312 | +1.022 | +26.584 | +388.406 |
| native:read-only:warm | C | 6 | +85.490 | +79.378 | +20.329 | +26.420 | +385.920 |
| package:mixed:cold | B | 6 | +17.181 | -35.188 | -6.301 | +25.432 | +373.004 |
| package:mixed:cold | C | 6 | +76.034 | +49.253 | +11.717 | +25.528 | +161.654 |
| package:mixed:warm | B | 6 | -3.014 | -47.027 | -8.319 | +24.941 | +353.151 |
| package:mixed:warm | C | 6 | +25.424 | +29.205 | +7.840 | +24.635 | +109.707 |
| package:read-only:cold | B | 6 | -19.882 | -7.214 | -2.929 | +23.687 | +313.983 |
| package:read-only:cold | C | 6 | +110.746 | +118.358 | +28.575 | +23.453 | +315.146 |
| package:read-only:warm | B | 6 | -30.393 | -25.744 | -0.872 | +23.485 | +315.147 |
| package:read-only:warm | C | 6 | +41.655 | +42.483 | +14.037 | +22.384 | +306.555 |

## Warnings

- None.

## Limitations

- Descriptive compaction only: no claims, decisions, or statistical verdicts are made.
- Partial/filtered inputs are reported as missing expected arms/blocks/pairs; no arms, samples, or metrics are fabricated or extrapolated.
- Fixed 5 s integrated PSS integrates steady 1 Hz samples over t=0..5 with linear interpolation at t=5; a tiny startup offset (<=0.25*sample_interval) is held flat to t=0, and it is marked missing if coverage ends before 5 s, starts too late, has a gap >1.5*sample_interval, or includes incomplete/missing-PSS samples in the window.
- Raw integrated PSS and steady median PSS use the available recorded steady 1 Hz samples over the arm's recorded span; missing/gapped/incomplete samples can bias them and are reported in sample quality fields.
- Fixed 5 s PSS describes only the first 5 seconds of an arm and is not a substitute for whole-arm integrated PSS on long runs.
- Channel-switch p95 uses nearest-rank percentile over provider-observed input-to-correct-view switch records, matching the runner; typed-view B/C arms have no pixel paint provider, so paint metrics/energy may be unknown rather than inferred.
- Completion medians use task_completion_ms from raw attempts; coverage is recomputed from raw attempts (present arms have per-arm coverage; missing expected arms have null coverage placeholders in coverage_all_arms).
- Build/config hashes are copied or summarized from raw arm metadata/config (the compactor does not re-hash binaries); inconsistencies are flagged but compacted outputs are still emitted for inspection.
- Samples retain compact sanitized timing/counters/PSS/memory availability fields only; wall times and string reasons pass through a sanitizer, and raw action/snapshot payloads are intentionally omitted.
- Diagnostic or short runs are not full-protocol evidence; energy/GPU/paint availability limitations recorded by the runner remain as reported.
