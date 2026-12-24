# J11 Node, Bun and Ozma direct-entry provider controls

Separate controls base comparison under `conversation/controls/`. It compares
the unchanged official `@github/copilot@1.0.63` `index.js` entry under three
engines:

- **Node.js 22** (`v22.22.0`) control
- **Bun** (`1.5.0`) control
- **ozma-js** direct-entry embedded-Node (`v22.22.3`) host

This is a noninteractive provider control only. It does not replace the
0.0.369 preview pins, does not edit sibling files or selector tests, and does
not use GitHub inference, accounts, tokens or real prompts.

## Reused unchanged inputs

| Input | Path | SHA-256 |
| --- | --- | --- |
| Probe helpers | `../../session/newer/probe.py` | imported read-only |
| Official entry | `/tmp/opencode/ozma-js-newer/node_modules/@github/copilot/index.js` | `b2904b2bf518a96c1bd2222b1419fbee0214820534db430c8dac48849baa934d` |
| Node 22 | `/tmp/opencode/ozma-js-feasibility/node_modules/node-linux-x64/bin/node` | `1bec56ef7cfa9a76f3e0b7c0a87f220eb73f23102b9c0b4c7529a3f7c3ce7c31` |
| Bun | `/tmp/opencode/ozma-bun/node_modules/@oven/bun-linux-x64/bin/bun` | `323303f7f3d43ff465f76d452a6a3a4a95c1493f76a4441b3f819f9a4e197f63` |
| ozma-js | `../../host/target/release/ozma-js` | `de9338f1909a9a6e142512913c3134570e93d8a9ff4c9481cf49611a0243e928` |

The entry/package files and the three engine binaries are hashed before and
after the run; all stayed unchanged. `probe.py`, `app.js`, `npm-loader.js`,
the selector, preview files and the sibling experiments were not edited.
`controls.py` sets `sys.dont_write_bytecode = True` before importing
`probe.py` so no sibling `__pycache__` is written.

## Method

Each engine runs the same single noninteractive `-p` synthetic prompt with the
same flags:

```text
<engine> <official index.js> -p <fixed synthetic prompt> \
  --disable-builtin-mcps --no-auto-update --model claude-sonnet-4.6
```

A fresh synthetic Anthropic Messages loopback provider is started on an
ephemeral `127.0.0.1` port for every trial. It returns one fixed deterministic
reply and records only request metadata (`POST /v1/messages`, model, stream,
message count, auth headers, body bytes). No real model or external inference
is used.

Three cyclic rotating orders give three trials per engine and nine trials
total:

1. `node22`, `bun`, `ozma`
2. `bun`, `ozma`, `node22`
3. `ozma`, `node22`, `bun`

Every trial runs inside its own `unshare -Urn` private user/network namespace
with only loopback up, no default route and external connects denied. Each
trial uses a fresh disposable `HOME`, `TMPDIR` and work directory, an explicit
credential-free child environment, loopback-closed proxies, documented BYOK
offline settings (`COPILOT_PROVIDER_BASE_URL`, `COPILOT_PROVIDER_TYPE=anthropic`,
`COPILOT_MODEL`, `COPILOT_OFFLINE=true`, `COPILOT_AUTO_UPDATE=false`), closed
stdin and no permission/tool/URL/folder-trust grants. No GitHub token, provider
API key, bearer token or ambient user environment is forwarded. The work
directory stays empty, no trusted folder is persisted and disposable roots are
removed.

Recorded per trial:

- exit status, timeout flag, received-reply correctness and login-prompt flag
- provider request count and metadata (including absence of auth headers)
- `/proc/<pid>/smaps_rollup` `Pss`/`Rss` summed over the observed process tree,
  sampled every 3 ms until exit, with peak/median/min/max summary
- wall time and sanitized workspace/credential/permission checks
- process proof captured while the provider response is held: exe basenames,
  engine path match, entry script basename, `libnode` mapping, native Copilot
  mapping counts and external Copilot binary flag

The report stores only metadata, hashes and booleans. It contains no prompt or
reply text, no raw stdout/stderr, no credentials and no filesystem paths.
Automated tests check the stored report against forbidden path, secret and
prompt-literal patterns.

## Results (`results/j11_controls.json`)

| Engine | Version | Status | Correct | Exits | Requests/trial | Median peak PSS KiB | Median peak RSS KiB | Median wall ms |
| --- | --- | --- | ---: | --- | ---: | ---: | ---: | ---: |
| Node.js 22 | `v22.22.0` | supported | 3/3 | `0,0,0` | `1,1,1` | 248,609 | 265,692 | 1,488.75 |
| ozma-js direct entry | `v22.22.3` | supported | 3/3 | `0,0,0` | `1,1,1` | 219,311 | 277,640 | 1,769.23 |
| Bun | `1.5.0` | **unsupported** | 0/3 | `1,1,1` | `0,0,0` | 15,416 | 17,592 | 40.67 |

- **Node 22 and ozma-js direct entry** completed all three rotated trials
  cleanly: exit `0`, exact fixed synthetic reply, exactly one provider request
  with no auth headers, no login prompt, no permission grants, and clean
  workspace/disposable state. Their process proof shows only the expected
  engine executable (`node` or `ozma-js`), entry `index.js`, no external
  Copilot binary and zero native Copilot mappings; `ozma-js` also maps
  `libnode.so.127`. Per-trial peak ranges were PSS 240,952–249,076 KiB / RSS
  260,612–266,040 KiB / wall 1,423.77–1,572.15 ms for Node, and PSS
  212,349–219,335 KiB / RSS 277,624–277,640 KiB / wall 1,748.07–1,838.14 ms for
  ozma-js.
- **Bun 1.5.0** is honestly reported as unsupported for this unchanged
  direct-entry control: it exits `1` before starting the CLI because Bun cannot
  resolve the Node built-in `node:sea` imported by the official `index.js`.
  All three rotated Bun trials therefore have zero provider requests, no reply
  and a sanitized `module_resolution_error` failure; no success or memory
  comparison is claimed for Bun's failed startup. Its recorded `/proc` samples
  and wall time describe only that short failed startup.
- PSS includes shared file-backed runtime pages, and ozma-js maps `libnode`
  in addition to its engine executable; RSS/PSS are control observations, not
  a conversation-memory or performance claim.

## Files and reproduction

| File | Purpose |
| --- | --- |
| `controls.py` | J11 controls runner: rotating orders, isolation, synthetic provider reuse, `/proc` sampling, sanitization, validation and report writer |
| `test_controls.py` | 14 automated tests: utilities/sanitization, failure classification, stored report invariants, network isolation and full end-to-end rerun |
| `results/j11_controls.json` | Generated sanitized report for the 9 trials |
| `README.md` | Scope, method, results, boundaries and reproduction |

From this directory:

```sh
python3 controls.py                    # writes results/j11_controls.json (~10 s)
python3 controls.py --net-check-only   # loopback-only namespace check
python3 test_controls.py               # 14 tests including full rerun
```

Requirements: Linux x86-64, Python 3.10+, util-linux `unshare` with
unprivileged user namespaces, and the existing listed entry, engine binaries
and `../../host/target/release/ozma-js`. No file outside `controls/` is
modified by the runner; temporary trial data is removed.

## Limits

- Noninteractive single `-p` prompt only; no interactive TUI, multi-turn
  conversation, tools, edits, approvals, ACP or real GitHub inference.
- Synthetic deterministic loopback provider only; results establish execution
  and provider-request control behavior, not model quality.
- Bun's `node:sea` incompatibility is specific to this Bun 1.5.0 binary and
  unchanged entry; it is not a provider-path failure claim and was not worked
  around by patching or shimming the entry.
- Network denial applies only inside this probe's private user/network
  namespace, not as a general production sandbox claim.
- PSS/RSS are sampled process-tree rollups at 3 ms with a brief provider hold
  to capture process proof; one Linux x86-64 sample of three trials per engine
  does not establish update compatibility or performance.
