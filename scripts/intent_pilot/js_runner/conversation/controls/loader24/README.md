# Loader24: original `npm-loader.js` selector provider controls

Separate experiment under `conversation/controls/loader24/` only. It exercises
the unchanged official `@github/copilot@1.0.63` `npm-loader.js` entry now that
the original loader runs on embedded Node 24, through the new profile selector:

- host: `/tmp/opencode/ozma-engine24/cargo-target/release/ozma-js`
  (embedded Node `v24.22.1`, module ABI 137)
- selector: `../../profile/target/release/ozma-chat-run`
- preload/addon: reused unchanged `../../../dispatch/preload.cjs` and
  `../../../dispatch/target/release/libozma_dispatch.so`

This is a noninteractive single-prompt provider control. Prior control reports
and sibling files were not edited; in particular
`../results/j11_controls.json` remains SHA-256
`50cbea8a2cb2fe293c25491c67a58f14d6533caefea1151618a5fa58082f7868`.
No external inference, accounts, tokens, login, tools or edits are used.

## Unchanged inputs and artifacts

All hashes are checked before and after the run:

| Input | SHA-256 |
| --- | --- |
| `npm-loader.js` (1310 bytes) | `75608f8c286d520a1bec7296bcfbf3e19bc65a65d4ee75744ef0fc28325e479b` |
| embedded Node 24 host `ozma-js` | `39fc8a2de280e91d00d836e330ab744b9b95f5ecbeac6464a69b75676b46ca8f` |
| profile selector `ozma-chat-run` | `fe35820d652042a9bdeb0c81e876baaa01fb507b70c05c66f7f88f56291b6974` |
| `dispatch/preload.cjs` | `ff8f7c58f71cb8192b3eaba5c97b28ecdc1a4f98622f48354a44afe998c8d9ea` |
| `libozma_dispatch.so` | `cc8799187dc135ee8bbfd9788cded2b4cd31f89cafa071d6888e4e91df3cf4db` |

The five pinned package files match the official 1.0.63 acceptance hashes
(including `index.js`, `app.js`, `package.json` and
`prebuilds/linux-x64/runtime.node`). The 316-file package tree SHA-256
`067ea5edc3979a266acf42298ea95308a5cb38a4c5df073807c6b5d2a29657f9` and all
artifact hashes were unchanged after the 16 trials. Optional native platform
packages remain absent, so the loader uses its `index.js` fallback.

## Method

`loader24.py` imports the unchanged `session/newer/probe.py` helpers and runs
four balanced Williams order-4 Latin-square blocks, giving **16 trials** with
four trials per arm, one fixed synthetic prompt per trial:

| Arm | Selector flags | Expected selection | `--stats` records | Addon mapped | `--optimize-for-size` |
| --- | --- | --- | ---: | --- | --- |
| `disabled` | `--disable` | disabled | 0 | no | no |
| `dispatch` | none | selected | 1 | yes | no |
| `disabled_low_memory` | `--disable --low-memory` | disabled | 0 | no | yes |
| `dispatch_low_memory` | `--low-memory` | selected | 1 | yes | yes |

Block orders:

1. `disabled`, `dispatch`, `dispatch_low_memory`, `disabled_low_memory`
2. `dispatch`, `disabled_low_memory`, `disabled`, `dispatch_low_memory`
3. `disabled_low_memory`, `dispatch_low_memory`, `dispatch`, `disabled`
4. `dispatch_low_memory`, `disabled`, `disabled_low_memory`, `dispatch`

Each trial invokes the same shape as `check_loader.py` in the parent directory:

```text
ozma-chat-run --host <engine24 ozma-js> --addon <dispatch .so> \
  --preload <dispatch preload.cjs> --stats <arm flags> \
  <npm-loader.js> -p <fixed synthetic prompt> \
  --disable-builtin-mcps --no-auto-update --model claude-sonnet-4.6
```

Differences from the attribution-oriented check: **no observer preload /
attribution stacks, no `OZMA_JS_ATTRIBUTION`, and no `NODE_OPTIONS`**. Child
spawn environment and `/proc/<pid>/environ` are checked for `NODE_OPTIONS`,
attribution and credential keys; `OZMA_JS_STATS` objects are required to contain
only `native_calls`, `fallback_calls` and `peak_scratch_bytes`. Every trial
must have exactly one `OZMA_JS_SELECTION` record matching its arm and the
expected stats record count (1 selected, 0 disabled).

Every trial runs inside its own `unshare -Urn` private user/network namespace
with only loopback up, no default route and external connections denied. It
uses a fresh disposable `HOME`/`TMPDIR`/work directory, the documented offline
BYOK loopback environment, loopback-closed proxies, closed stdin, no
credentials and no permission/tool/URL/folder-trust grants. The synthetic
Anthropic Messages server returns one fixed deterministic reply. Tests require:

- exactly **one** provider `POST /v1/messages` request with no auth headers
- exactly **one** reply marker and exact identical stdout across all 16 trials
- exit `0`, no `/login` prompt and no GitHub login log marker
- empty work directory, no persisted trusted folder, disposable root removed
- process tree at request time: one `ozma-js` process, `npm-loader.js` entry,
  `libnode.so.137` mapped, no external Copilot binary/native mappings
- arm-correct addon mapping, `--require` preload argument and
  `--optimize-for-size` argument
- `/proc/<pid>/smaps_rollup` PSS/RSS sampled every 3 ms over the complete
  process tree until exit, plus wall time

Only sanitized metadata is written: no prompt/reply contents, raw stdout/stderr,
credentials or filesystem paths.

## Results (`results/loader24.json`)

All 16 trials completed exactly as required: exit `0`, one provider request,
one reply marker, identical exact stdout (SHA-256
`e8601b578ce6c787237c51056e5f4ba1c1d80073c9e5a9a483f3917a2ed957ad`), no
login/tool grants, clean workspaces and disposable cleanup. Selected arms
recorded one stats line per trial with `native_calls=71`, `fallback_calls=0`,
`peak_scratch_bytes=180`; disabled arms recorded no stats line and no addon
mapping. No observer/attribution stats or forbidden environment keys were
observed.

| Arm | Median peak PSS KiB | Median peak RSS KiB | Median wall ms |
| --- | ---: | ---: | ---: |
| `--disable` | 273,098.0 | 277,182.0 | 1,382.34 |
| dispatch | 272,795.5 | 275,484.0 | 1,442.38 |
| `--disable --low-memory` | 242,189.5 | 244,686.0 | 1,627.26 |
| `--low-memory` | 242,109.0 | 244,604.0 | 1,509.92 |

Descriptively, the two low-memory arms were about 30 MiB lower in median peak
PSS/RSS than the non-low-memory arms in this sample, while dispatch versus
disabled showed no meaningful separation. Wall times were noisy. The
non-low-memory arms also had two early trials around 222–226 MiB PSS while
later trials were around 273 MiB, and load averages were about 8.6–11.7 during
the run. These observations are not a performance or memory-reduction claim.

## Shared-host disclosure

Trials ran **sequentially on a shared host** without CPU or memory pinning,
cgroups or exclusive access. `shared_host` in the report records this,
`exclusive_cpu_memory_isolation: false`, `cpu_memory_pinning: "none"`, start/end
load averages and the disclosure text. PSS includes shared file-backed pages
(libnode and the runtime addon), and concurrent host workloads can affect both
sampled memory and elapsed time. The results are one Linux x86-64 sample of
four balanced blocks, not a benchmark.

## Files and reproduction

| File | Purpose |
| --- | --- |
| `loader24.py` | Loader24 controls runner: 4 balanced blocks, isolation, synthetic provider, selector/stats validation, process proofs, `/proc` PSS/RSS sampling, sanitization and validation |
| `test_loader24.py` | 15 automated tests: utilities, stats/env/sanitization checks, stored report invariants, prior report preservation, network isolation and full rerun |
| `results/loader24.json` | Generated sanitized report for the 16 trials |
| `README.md` | Scope, method, results, shared-host disclosure, limits |

From this directory:

```sh
python3 loader24.py                    # writes results/loader24.json
python3 loader24.py --net-check-only   # loopback-only namespace check
python3 test_loader24.py               # 15 tests including full rerun
```

Requirements: Linux x86-64, Python 3.10+, util-linux `unshare` with
unprivileged user namespaces, and the existing unchanged package, engine24
host, profile selector, preload and addon. No file outside
`controls/loader24/` is modified; trial data is removed.

## Limits

- Noninteractive single `-p` prompt only; no interactive TUI, multi-turn
  conversation, tools, edits, approvals, ACP or real GitHub inference.
- Synthetic deterministic loopback provider only; results establish execution,
  selector/stats behavior and control observations, not model quality.
- Shared host, no CPU/memory isolation; PSS/RSS are 3 ms process-tree
  `smaps_rollup` samples including a brief provider hold for process proof and
  shared pages. Elapsed time is wall time for the whole trial.
- Network denial applies only inside this experiment's private user/network
  namespace, not as a general production sandbox claim.
- One pinned 1.0.63 package/payload and one Linux x86-64 host; no update
  compatibility, production readiness or performance claim.
