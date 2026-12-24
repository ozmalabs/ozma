# Copilot 1.0.63 official JS fallback and BYOK loopback research

Separate research only. This directory does not replace the 0.0.369 preview
pins and does not edit sibling files. The package was installed with the
requested npm flags into the separate scratch prefix
`/tmp/opencode/ozma-js-newer`:

```sh
mkdir -p /tmp/opencode/ozma-js-newer
npm install --prefix /tmp/opencode/ozma-js-newer \
  --ignore-scripts --omit=optional --no-audit --no-fund \
  @github/copilot@1.0.63
```

Installed official package: `@github/copilot@1.0.63`, commit `c440c72e8c`.
Optional platform packages were omitted (`optional_native_package_present:
false`). Entry hashes verified before and after:

| File | Bytes | SHA-256 |
| --- | ---: | --- |
| `index.js` | 16,030 | `b2904b2bf518a96c1bd2222b1419fbee0214820534db430c8dac48849baa934d` |
| `app.js` | 9,904,363 | `4e546b0f9bd7fefaf70613fa6ab6fa970bef0690694a0e6d7a80791b8a0abc03` |
| `npm-loader.js` | 1,310 | `75608f8c286d520a1bec7296bcfbf3e19bc65a65d4ee75744ef0fc28325e479b` |

Full package tree (316 files) SHA-256:
`067ea5edc3979a266acf42298ea95308a5cb38a4c5df073807c6b5d2a29657f9`,
unchanged before/after.

## Documented provider result: BYOK loopback is supported

Under embedded ozma-js (libnode `v22.22.3`, ABI 127), the unchanged official
`index.js` runs the real CLI help. Its `--help` lists the **providers** help
topic as **Custom Model Providers (BYOK)**. The documented help topics
`environment` and `providers` explicitly state:

- `COPILOT_PROVIDER_BASE_URL` activates BYOK mode instead of GitHub Copilot's
  model routing, and **GitHub authentication is not required** when using a
  custom provider.
- `COPILOT_PROVIDER_TYPE` supports `"openai"` (default), `"azure"`, and
  `"anthropic"`.
- `COPILOT_PROVIDER_API_KEY` is optional for local providers; a bearer token is
  also documented. A model is required (`COPILOT_MODEL`, which sets both model
  ID and wire model, or `COPILOT_PROVIDER_MODEL_ID`/`COPILOT_PROVIDER_WIRE_MODEL`).
- `COPILOT_OFFLINE=true` skips GitHub authentication, telemetry, web tools,
  GitHub MCP and auto-update, and requires a local model provider
  (`COPILOT_PROVIDER_BASE_URL`).

The probe parses these documented facts from the actual help output and records
`documented_account_free_loopback_byok: true`.

## Official JS fallback and concrete boundaries

| Path | Result under embedded ozma-js |
| --- | --- |
| Official `npm-loader.js` bin | **Blocked**: exits `1` with `requires Node.js v24 or higher` because optional native packages are omitted and embedded Node is `v22.22.3`. |
| Direct official `index.js` | Works under embedded Node `v22.22.3`; `--help`, `--version` and all tested help topics exit `0` with empty stderr. |
| ACP `--acp` mode | `initialize` succeeds (`agentInfo.version: 1.0.63`, `authMethods: ["copilot-login"]`), but `session/new` returns JSON-RPC `-32000` **Authentication required** before any provider request, despite BYOK env. |
| Noninteractive `-p` mode | Works with documented BYOK env and the synthetic loopback provider: one request, reply `OK`, exit `0`, no GitHub login/token. |

Thus the working account-free path is the official JS entry (`index.js`) in
noninteractive prompt mode, not `npm-loader.js` (Node 24 requirement) and not
ACP (which still checks GitHub auth in 1.0.63).

## Loopback provider session

The probe runs entirely inside `unshare -Urn` (private user/network namespace)
with a fresh disposable `HOME`/`TMPDIR`/work directory, fixed credential-free
environment, loopback-closed proxies, and no ambient user data or environment.

Documented provider environment used:

```text
COPILOT_PROVIDER_BASE_URL=http://127.0.0.1:<ephemeral>
COPILOT_PROVIDER_TYPE=anthropic
COPILOT_MODEL=claude-sonnet-4.6
COPILOT_OFFLINE=true
COPILOT_AUTO_UPDATE=false
```

No `GH_TOKEN`, `GITHUB_TOKEN`, `COPILOT_GITHUB_TOKEN`,
`COPILOT_PROVIDER_API_KEY`, or `COPILOT_PROVIDER_BEARER_TOKEN` was set or
forwarded. Command:

```sh
ozma-js .../node_modules/@github/copilot/index.js \
  -p "Reply OK" --disable-builtin-mcps --no-auto-update \
  --model claude-sonnet-4.6
```

The synthetic loopback server under `probe.py` implements the earlier
`claude_bench/acquire/context.py` model format (Anthropic Messages JSON and
SSE streaming with `message_start` / `content_block_delta` /
`message_stop`). Recorded behavior:

- Exactly **1** provider request: `POST /v1/messages`, model
  `claude-sonnet-4.6`, `stream: true`, `messages: 1`.
- **No auth headers** on the request (`auth_headers: []`), no provider API
  key/bearer set, no GitHub token or login.
- CLI exit status `0`; stdout contains reply `OK`; no `/login` prompt.
- Log markers: `Running in offline mode. GitHub features are unavailable.` and
  `Using custom provider: type=anthropic`; an informational warning notes
  Anthropic typically wants an API key, but the local request succeeds without
  one.
- Network namespace: interfaces `["lo"]`, no default route, loopback allowed,
  external connect denied (`ENETUNREACH`).
- Disposable root removed; work directory unchanged; no `trustedFolders`
  persisted; package tree unchanged.

## `/proc` proof: no external Copilot binary

While the prompt session was blocked waiting for the synthetic model response,
the probe captured the process tree and `/proc/<pid>/exe`, `/proc/<pid>/maps`
and `/proc/<pid>/cmdline`:

- `process_count: 1`; `exe_basenames: ["ozma-js"]`.
- `/proc/<pid>/exe` resolves to the host `ozma-js` binary and its SHA-256
  matches the host binary (`all_exe_hashes_match_ozma_js: true`).
- `libnode.so.127` is mapped (`libnode_mapped: true`), confirming embedded
  Node rather than an external Node/Copilot executable.
- Entry script argument is the official `index.js`
  (`entry_script_basenames: ["index.js"]`).
- `native_copilot_mappings: 0`; `external_copilot_binary_seen: false`.
  `optional_native_package_present: false`.
- The only mapped paths containing `copilot` in their names were the package's
  own `runtime.node` prebuild addon and disposable-home
  `session-store.db-shm`; neither is an external Copilot binary.

## Interactive PTY multi-turn test (1.0.63, BYOK loopback)

`pty_turns.py` runs the unchanged official `index.js` through the embedded
`ozma-js` host in a real 40×120 PTY, inside `unshare -Urn` with only loopback
and a fresh disposable empty work directory. It confirms folder trust with the
default first choice **1. Yes** (session-only; not “remember”), passes no tool
grants, and uses documented BYOK environment only (`COPILOT_PROVIDER_BASE_URL`
to the synthetic loopback server, `COPILOT_PROVIDER_TYPE=anthropic`,
`COPILOT_MODEL=claude-sonnet-4.6`, `COPILOT_OFFLINE=true`,
`COPILOT_AUTO_UPDATE=false`, plus documented provider token-limit overrides).
No GitHub token, provider API key, bearer token or ambient user state is set.

The synthetic loopback model uses the earlier `context.py` Anthropic Messages
SSE format. Each turn sends a short `CTXMARK_####` prompt and receives a
`1000`-line response ending in unique visible `ENDREPLY####` marker. Per turn
the probe checks the visible marker, exactly one new model request with the
current prompt marker, and records a whole-tree `smaps_rollup` memory sample
(loader + child tree). It writes incremental `*.partial.json` checkpoints and
compact sanitized per-arm/combined reports; each 650-turn arm is capped at 18
minutes wall time, and an incomplete or timed-out arm is explicitly reported
without a completion claim.

First the 3-turn smoke test runs; the two 650-turn arms run sequentially in
`default` (`[]` Node options) then `--optimize-for-size` order. Completed arms
close cleanly with the documented `/exit` command; work directory stays empty,
no trusted folder is persisted, and the disposable root is removed.

### Recorded interactive PTY result (compact, sanitized)

- **3-turn smoke (1000 lines/response): passed.** `3/3` visible markers
  (`ENDREPLY0000`..`0002`), `3/3` provider requests (one per turn), peak PSS
  `371,509 KiB`, closed cleanly via `/exit` (exit `0`, no signal), session-only
  trust, empty work directory, disposable root cleaned.
- **650-turn default arm: timed out at 18-minute cap, not completed.**
  Elapsed `1081.076 s`; `525/650` turns with visible output markers;
  `526` provider requests (525 matched observed markers plus one request for
  `ENDREPLY0525` with no output marker before deadline); `124` later markers
  unattempted, so `125` expected markers not observed total. Peak PSS
  `2,451,931 KiB` (`~2.34 GiB`), peak RSS `2,502,044 KiB`. Timeout cleanup via
  two Ctrl+C produced exit `0`, no signal.
- **650-turn `--optimize-for-size` arm: timed out at 18-minute cap, not
  completed.** Elapsed `1083.682 s`; `382/650` turns with visible output
  markers; `383` provider requests (`+1` request for `ENDREPLY0382` without an
  observed output marker); `267` later markers unattempted (`268` expected
  markers not observed total). Peak PSS `797,160 KiB`, peak RSS `866,796 KiB`.
  Timeout cleanup required forced close after two Ctrl+C (recorded signal `9`),
  so clean exit was not observed for this arm.
- **Counts are distinct:** each arm reports `counts_distinct` with
  `provider_request_count`, `observed_output_marker_count`,
  expected counts and `requests_without_observed_missing_marker`; request
  counts are not treated as observed output counts.
- **Compaction/missing markers:** no compaction/truncation event was detected
  in either arm (`compaction.detected: false`; request bytes were monotonically
  non-decreasing with zero drop). During the active optimize arm, disposable
  logs/events sampled around turn `275` showed `278` CompactionProcessor
  below-threshold lines at `3.6%` utilization (threshold `80%`) and zero
  compaction/truncation events. `missing_markers_after_compaction` is `[]` for
  both arms; the missing markers are timeout-related as listed above.
- **Partial preservation:** on timeout, each arm keeps both its incomplete
  report (`pty_default.json`, `pty_optimize_for_size.json`) and an explicit
  preserved partial companion (`pty_default.partial.json`,
  `pty_optimize_for_size.partial.json`) containing its rows and checkpoints.
  The combined report links both and marks `all_requested_arms_completed:
  false`; no completion claim is made for either 650-turn arm.

```sh
python3 pty_turns.py --all       # 3-turn smoke, then 650-turn default + optimize arms
python3 pty_turns.py --smoke-only
python3 test_pty_turns.py        # small arm end-to-end + format/network tests
```

## Matched 100-turn PTY arms on embedded Node 24 + original `npm-loader.js`

Separate short experiment only. The original 18-minute time-limited reports
(`pty_default*`, `pty_optimize_for_size*`, `pty_smoke.json`,
`pty_turns.json`, `session.json`) were preserved byte-for-byte and were not
restarted. `pty_engine24.py` runs the unchanged official `npm-loader.js`
(which falls back to official `index.js` under embedded Node 24 because
optional native packages are omitted) through
`/tmp/opencode/ozma-engine24/cargo-target/release/ozma-js` (Node `v24.22.1`)
inside the same `unshare -Urn` loopback-only namespace, disposable empty work
directory and disposable HOME, with no credentials, no tool grants, and
session-only folder confirmation.

Matched settings for both arms: `100` turns, `1000` generated lines per reply,
visible `ENDREPLY####` markers, documented BYOK Anthropic loopback,
`COPILOT_PROVIDER_MAX_PROMPT_TOKENS=1000000`,
`COPILOT_PROVIDER_MAX_OUTPUT_TOKENS=32000`, 12-minute cap per arm. The two
sequential arms are:

- `loader_default`: original `npm-loader.js`, no extra Node options
- `loader_optimize`: original `npm-loader.js`, `--optimize-for-size`

### Recorded Node 24 matched results

Both arms completed with **clean `/exit`** (exit `0`, no signal), **exact
visible marker counts `100/100`**, and zero missing markers. Request/response
counts are separated and both arms exercised **one compaction** at turn 62:
`100` turn-completion requests/responses plus `1` extra provider
compaction/summary request/response = `101` provider requests and `101` server
responses, `100` matched completion response markers and `100` visible output
markers. The extra provider request is recorded per turn
(`extra_provider_request_turns`, turn `62`); provider requests without a
completed output is `0`.

| Arm | Completed | Clean `/exit` | Markers | Completion req/resp | Extra provider req/resp | Compaction drop | Wall s | Peak PSS KiB | Peak RSS KiB |
| --- | --- | --- | ---: | ---: | ---: | --- | ---: | ---: | ---: |
| `loader_default` | yes | yes | 100/100 | 100/100 | 1/1 | turn 62→63: 3,423,702→166,557 B (−3,257,145) | 93.170 | 980,309 | 1,027,012 |
| `loader_optimize` | yes | yes | 100/100 | 100/100 | 1/1 | turn 62→63: 3,423,702→166,557 B (−3,257,145) | 182.799 | 473,021 | 523,688 |

Changes (`loader_optimize` minus `loader_default`): peak PSS **−507,288 KiB**
(−51.7%), peak RSS **−503,324 KiB** (−49.0%), last-turn PSS **−405,126 KiB**,
wall time **+89.629 s**; last request/response bytes identical (`2,124,525` /
`51,056` at turn 99). Both arms observed `session.compaction_start` and
`session.compaction_complete` events (2 total), a request-byte drop at turn 63,
and post-compaction request growth resuming from `166,557` bytes.

Each arm also verifies `100/100` current prompt markers in provider request
bodies and `100/100` current response markers in synthetic server responses,
separate from the visible marker checks; no `trustedFolders` persisted, empty
work directory, disposable roots cleaned.

```sh
python3 pty_engine24.py --all       # matched 100-turn default + optimize arms (~5 min)
python3 pty_engine24.py --net-check-only
python3 test_engine24.py            # small 1-turn arms + stored results/tests (~10 s)
```

## Files and reproduction

| Path | Purpose |
| --- | --- |
| `probe.py` | Isolated help/provider check, loader/ACP boundaries, synthetic Anthropic loopback server, `/proc` proof and sanitized report writer |
| `test_newer.py` | 8 automated tests: parser unit/negative controls, sanitization, network isolation and full end-to-end probe |
| `pty_turns.py` | Real interactive PTY multi-turn smoke and sequential capped 650-turn arms with incremental checkpoints |
| `test_pty_turns.py` | Small default/optimize PTY arm, synthetic reply format and network tests |
| `pty_engine24.py` | Matched short PTY arms on embedded Node 24 + original `npm-loader.js`, default vs `--optimize-for-size`, compaction and request/response evidence |
| `test_engine24.py` | Small 1-turn Node 24 arms, parser/change tests, stored report checks and original-report hash guard |
| `results/session.json` | Generated sanitized research evidence |
| `results/pty_smoke.json` | 3-turn PTY smoke report |
| `results/pty_default.json` | 650-turn default arm report (timed out; preserved partial data) |
| `results/pty_default.partial.json` | Preserved timeout partial for default arm |
| `results/pty_optimize_for_size.json` | 650-turn `--optimize-for-size` arm report (timed out; preserved partial data) |
| `results/pty_optimize_for_size.partial.json` | Preserved timeout partial for optimize arm |
| `results/pty_turns.json` | Combined summary of smoke and sequential arms |
| `results/engine24_loader_default.json` | Node 24 original `npm-loader.js` default arm (100/100 complete) |
| `results/engine24_loader_optimize.json` | Node 24 original `npm-loader.js` `--optimize-for-size` arm (100/100 complete) |
| `results/engine24_summary.json` | Node 24 matched comparison, compaction changes, request/response distinction |
| `README.md` | Findings, boundaries and limits |

From this directory (package already installed as above):

```sh
python3 probe.py                 # writes results/session.json (~9 s)
python3 probe.py --net-check-only
python3 test_newer.py            # 8 tests including full probe (~9.5 s)
```

Requirements: Linux x86-64, Python 3.10+, util-linux `unshare` with
unprivileged user namespaces, and the existing built
`../host/target/release/ozma-js` plus the installed package in
`/tmp/opencode/ozma-js-newer`. No preview file or sibling file is modified.

## Limits

- Separate research only; the 0.0.369 preview pins and sibling files were not
  replaced or edited.
- `npm-loader.js` still requires Node.js v24+ (or optional native packages)
  and refuses embedded libnode v22.22.3; direct `index.js` is the tested JS
  fallback entry.
- ACP `session/new` still requires GitHub authentication in 1.0.63 despite BYOK;
  the successful provider exercise is noninteractive `-p` mode.
- The provider was deterministic and synthetic in Anthropic Messages format
  matching the earlier context.py model; no real inference, tools, edits,
  GitHub login, GitHub token or provider credential was used. Interactive PTY
  multi-turn text-only conversation was exercised only in `pty_turns.py`.
- Both 650-turn sustained arms hit the 18-minute cap and are reported as
  incomplete/timed-out (`525/650` default, `382/650` optimize-for-size); no
  long-run completion or throughput claim is made. The optimize arm's timeout
  cleanup ended with forced signal `9`, not a clean exit.
- Network denial applies to this probe's private user/network namespace only.
- One Linux x86-64 sample on this pinned pre-release package; no update
  compatibility, production safety or performance claim.
- No GitHub software or runtime is redistributed here.
