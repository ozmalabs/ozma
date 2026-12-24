# J12 sustained 650-turn trials (embedded Node 24 + original npm-loader.js)

Separate J12 sustained follow-up under `j12/sustained/` only. It reuses
`../../session/newer/pty_engine24.py` read-only (hash pinned in tests) and does
not modify earlier evidence or sibling directories.

## Setup

- Host: embedded Node `v24.22.1` `ozma-js` from the earlier session setup.
- Entry: unchanged official `npm-loader.js` from `@github/copilot@1.0.63`
  installed in the session's scratch prefix, optional native packages
  omitted. Loader/index/app hashes and full package tree hash match the
  earlier verified pins before and after each arm.
- Isolation: `unshare -Urn` per arm, loopback only, no default route, external
  connect denied, disposable HOME/work root removed after the arm.
- Provider: deterministic synthetic Anthropic Messages loopback server with
  `CTXMARK_####` prompt markers and `1,000`-line replies ending in
  `ENDREPLY####`. No credentials, GitHub token, API key, bearer token, ambient
  environment, external inference, tools or grants.
- Context: `COPILOT_PROVIDER_MAX_PROMPT_TOKENS=1000000`,
  `COPILOT_PROVIDER_MAX_OUTPUT_TOKENS=32000`.
- Sequence: `default` (no extra Node option) then `optimize_for_size`
  (`--optimize-for-size`), each up to `4,500 s` (75 minutes), `650` turns,
  `1,000` lines per reply, session-only folder confirmation.
- Evidence: per-turn UTC timestamps, elapsed time, whole process-tree
  PSS/PSS-anon/PSS-file/RSS/process count; checkpoints every 10 turns include
  timestamps and per-process breakdown; partial JSON rewritten every turn and
  preserved if an arm does not complete.

## Accounting

- Completion requests/responses are counted separately from extra
  compaction/summary provider requests and from any auxiliary
  `count_tokens` requests.
- Each visible `ENDREPLY####` marker and provider-body `CTXMARK_####` marker is
  checked per turn; missing markers are listed.
- Compaction is evidenced by session events and request-byte drops; every
  extra provider request must associate with a compaction/request-byte drop
  or it is reported as unaccounted and the arm fails.
- Fixture exceptions, bad requests, disconnects and write failures are logged
  explicitly under `fixture.issues`; they are not hidden. Tests exercise a
  transient malformed fixture request followed by a successful response.
- Cleanup records work directory unchanged, no persisted trusted folder,
  session-only trust, disposable root cleaned, and clean `/exit` (status `0`,
  no signal).

## Results

Both arms completed sequentially with **650/650 visible markers**, **clean
`/exit`** (exit `0`, no signal), **zero fixture issues**, and **zero missing
markers**. Counts separate 650 turn-completion requests/responses from one
extra compaction/summary request/response.

| Arm | Completed / exit | Markers | Completion req/resp | Extra compaction req/resp | Compaction start/complete | Truncation events | Wall s | Peak PSS KiB | Peak RSS KiB | Last-turn PSS KiB |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `default` | yes, clean `/exit` (0, no signal) | 650/650 | 650/650 | 1/1 | 1/1 | 513 | 1,079.143 | 2,781,648 | 2,888,056 | 2,778,654 |
| `optimize_for_size` | yes, clean `/exit` (0, no signal) | 650/650 | 650/650 | 1/1 | 1/1 | 513 | 1,654.954 | 1,290,280 | 1,396,360 | 1,245,664 |

Changes (`optimize_for_size` minus `default`): peak PSS **−1,491,368 KiB
(−53.6%)**, peak RSS **−1,491,696 KiB (−51.7%)**, last-turn PSS **−1,532,990
KiB (−55.2%)**, wall time **+575.811 s (+53.4%)**. Both arms sent the same
request sizes (`56,513` bytes first turn, `3,894,395` bytes last turn),
received `51,056`-byte first replies and `52,056`-byte last replies, and had
identical marker/request/response accounting. Peak PSS occurred at turn 634
(default) and turn 612 (`optimize_for_size`).

### Separate accounting

- Each arm: **651** `/v1/messages` provider requests and **651** delivered
  server responses = **650** completion requests/responses + **1** extra
  compaction request/response at turn `62`; zero `count_tokens` or other
  auxiliary requests; zero provider requests without completed output; zero
  unaccounted extra requests.
- Compaction: exactly one `session.compaction_start` + one
  `session.compaction_complete` per arm, at turn `62`, associated with the
  extra provider request and the large request-byte drop `3,423,717 →
  166,572` bytes between turns `62→63` (`−3,257,145` bytes).
- Truncation is distinct: **513** `session.truncation` events per arm, plus
  five non-compaction request-byte drops (turn `137`: `−215,337` bytes; turns
  `157`, `276`, `439`, `602`: `−52,902`, `−54,902`, `−54,902`, `−54,902`
  bytes). These are reported under `other_request_bytes_drops` and are not
  counted as compaction provider requests.
- Evidence per arm: `650` per-turn rows with UTC sample/request/response
  timestamps, elapsed seconds, process-tree PSS/PSS-anon/PSS-file/RSS and
  process count; `65` checkpoints every 10 turns with UTC timestamps and
  per-process breakdown; `651`-entry request/response timeline; baseline
  process-tree memory. Results contain no host paths or secrets.
- Fixture issues: `0` in both arms. The runner still records any bad fixture
  request, server exception, client disconnect or response write failure under
  `fixture.issues`; tests exercise a transient malformed fixture request and
  recovery on the next request.
- Cleanup: empty work directory at start and unchanged at end, session-only
  folder confirmation (no persisted trusted folder), disposable root cleaned,
  credentials absent, tool grants empty, official package tree and read-only
  `pty_engine24.py` hashes unchanged after both arms.
- The default report's preserved raw `event_counts`/byte-drop data was
  re-expressed with the same separated compaction/truncation fields as the
  optimize report after both runs; per-turn rows, timestamps and raw counts
  were not altered.

`python3 test_sustained.py`: **9 tests passed** (unit, network policy, small
live default/optimize arms, fixture issue recovery and stored 650-turn report
checks).

## Files and reproduction

| Path | Purpose |
| --- | --- |
| `sustained.py` | Sustained 650-turn PTY runner with timestamps, checkpoints, process-tree memory, separate accounting and fixture issue logging |
| `test_sustained.py` | Unit, network, small live-arm and stored-result tests |
| `results/sustained_default.json` | 650-turn default arm report (or preserved incomplete report) |
| `results/sustained_optimize_for_size.json` | 650-turn `--optimize-for-size` arm report |
| `results/sustained_summary.json` | Combined comparison and integrity summary |
| `README.md` | Setup, accounting, results and limits |

```sh
python3 sustained.py --arm default --turns 650 --lines 1000 \
  --arm-limit 4500 --checkpoint-every 10 --settle 0.02
python3 sustained.py --arm optimize_for_size --turns 650 --lines 1000 \
  --arm-limit 4500 --checkpoint-every 10 --settle 0.02
python3 test_sustained.py
python3 sustained.py --net-check-only
```

## Limits

- Synthetic deterministic loopback model only; no real inference, account,
  tool use or production performance claim.
- One pinned Linux x86-64 sample; results are exploratory sustained-trial
  evidence, not a live-release claim.
- Network denial applies only inside each arm's private user/network
  namespace.
