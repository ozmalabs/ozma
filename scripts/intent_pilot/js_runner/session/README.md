# J5/J9 session feasibility — Copilot 0.0.369

This directory is a disposable, isolated PTY probe for the unmodified
`@github/copilot` **0.0.369** JavaScript entry on three Linux hosts:

| Host | Pinned executable | Reported runtime |
| --- | --- | --- |
| Node | `/tmp/opencode/ozma-js-feasibility/node_modules/node-linux-x64/bin/node` | `v22.22.0` |
| Bun | `/tmp/opencode/ozma-bun/node_modules/@oven/bun-linux-x64/bin/bun` | `1.5.0` |
| ozma-js | `../host/target/release/ozma-js` | `v22.22.3` embedded libnode (ABI 127) |

Entry: `/tmp/opencode/ozma-js-feasibility/node_modules/@github/copilot/index.js`
(`sha256 8d92a3f72ae19ed0cc0b18cd4e37bac0f4bf198f78fe9532f52482c4d7f482cf`).
The package tree (106 files) and entry hash were identical before and after the
probe.

No sibling files were edited and no commit was created. All runs used fresh
disposable `HOME`/`TMPDIR`/work directories; no ambient user environment,
credentials, installed configuration or user state is read.

## Provider determination: impossible under the stated rules

**Documented 0.0.369 features expose no account-free local loopback provider
for an interactive test.** Evidence was collected from the pinned package's
documented CLI surface, not from hidden or guessed settings:

- `copilot --help`: the only model control is `--model <model>` with a fixed
  list of GitHub models (`claude-*`, `gpt-*`, `gemini-*`). There is no
  `--provider`, `--base-url`, `--api-url`, `--endpoint`, `--byok`, `--ollama`,
  `--openai` or `--offline` option.
- `copilot help environment`: documents only `COLORFGBG`,
  `COPILOT_ALLOW_ALL`, `COPILOT_AUTO_UPDATE`,
  `COPILOT_CUSTOM_INSTRUCTIONS_DIRS`, `COPILOT_MODEL`,
  `COPILOT_GITHUB_TOKEN`/`GH_TOKEN`/`GITHUB_TOKEN`, `USE_BUILTIN_RIPGREP`,
  `XDG_CONFIG_HOME` and `XDG_STATE_HOME`. There is no provider, base URL or
  endpoint variable.
- `copilot help config`: documents `auto_update`, `banner`, `beep`,
  `custom_agents.default_local_only`, `log_level`, `model`,
  `parallel_tool_execution`, `render_markdown`, `screen_reader`, `stream`,
  `theme` and `trusted_folders`. There is no provider or custom API setting.
- `copilot help commands`: authentication is `/login` (plus token env vars in
  the README); `/model` selects from the same fixed models.
- `README.md`: requires an **active Copilot subscription**, and documents
  login or a GitHub PAT via `GH_TOKEN`/`GITHUB_TOKEN`. It mentions no loopback
  or custom provider.

Therefore no account-free provider session was attempted: no login, token,
fake auth, credential, model request or external network was used. The probe
still exercises the real PTY and records the exact documented surface in
`results/session.json` (`provider_capability`), including positive controls
that make the detector accept a synthetic provider flag/env/config.

## Network and state enforcement

The probe re-executes itself with `unshare -Urn` before touching Copilot. Inside
that private user/network namespace it verifies:

- interfaces from namespace-aware `/proc/net/dev` are exactly `["lo"]`;
- no default route is present;
- a loopback TCP connect succeeds;
- an external connect to documentation address `192.0.2.1:443` is denied
  with `ENETUNREACH`.

Every child gets a fixed credential-free environment (no token variables),
loopback-closed proxies at `127.0.0.1:1`, `NO_PROXY=127.0.0.1,localhost`, and
disposable directories. Note `/sys/class/net` can still show host devices
inside a network namespace, so the probe uses `/proc/net/dev` and the actual
connect checks. Enforcement is fail-closed: missing user namespaces,
unexpected interfaces, a route or a successful external connect aborts the
run before Copilot starts.

## Real PTY scenarios (Node, Bun and ozma-js)

Each host ran the same scenarios in a 40×120 PTY with the original entry and no
extra application arguments:

1. **Startup / resize / trust decline**: the banner shows `Version 0.0.369 ·
   Commit 83653a1`, then the real folder-trust screen with options `1. Yes`,
   `2. Yes, and remember this folder for future sessions`, `3. No (Esc)` and
   the number-key/arrow confirmation instruction. Resizing the PTY to 32×100
   redrew the trust question and prompt (reported PTY size `[32, 100]`). Sending
   `3` declined trust and exited with status **1**, no signal, no
   `trusted_folders` entry, unchanged empty work directory and cleaned
   disposable root. (Copilot's expected voluntary decline status is 1.)
2. **Help**: `--help`, `--version`, `help environment`, `help config`,
   `help commands`, `help logging` and `help permissions` all ran in a real PTY,
   exited 0 with no signal, showed no trust prompt and produced **byte-identical
   PTY output across all three hosts** (same byte counts and SHA-256 hashes).
3. **Interrupt / clean exit**: at the trust screen two Ctrl+C presses exited
   with status **0**, no signal, the shutdown summary (`Shutting down...`) and
   `0 Premium requests` / `0 lines added, 0 lines removed`. One press arms the
   exit and the second within the short window performs it.
4. **No mutation**: per-scenario work directories remained empty; every
   disposable root was removed; trusted-folder persistence stayed false; the
   Copilot entry and full package tree hash stayed unchanged. Copilot writes
   only expected config/log/update-notifier state inside the disposable HOME
   (Node/ozma-js: 3 files; Bun additionally writes a `.bun/install/cache` runtime
   file, 4 files total); everything is deleted with the disposable root. This
   incidental file count is excluded from behavioral parity.

## Recorded result (`results/session.json`)

Sanitized JSON only: fixed labels, booleans, counts, versions and hashes; no
raw paths, temporary directory names, credentials, log lines, session UUIDs or
user state. `test_session.py` asserts both invariants and sanitization.

- Package: version `0.0.369`, commit `83653a1`, entry SHA-256 above, 106 files,
  package tree SHA-256
  `16cfb91d707758a040885c05f2cfa5c4fe9f2f01f0b0c8ebb14f7c11617f31ab`,
  unchanged `true`.
- Provider: `account_free_loopback_provider: false`,
  `authentication_required: true`, 13 fixed documented models, three
  documented GitHub token env vars, `/login` documented; conclusion
  `not supported by documented 0.0.369 features`.
- Network: `interfaces: ["lo"]`, `default_route_present: false`,
  `loopback_connect: "allowed"`, `external_connect: "denied"`,
  `external_probe_errno: "ENETUNREACH"`.
- Parity: startup/resize/decline, help, help bytes, interrupt/clean exit and
  no-mutation checks all pass across Node, Bun and ozma-js
  (`parity.all_required: true`).
- Requirements: provider test not performed; PTY startup, trust decline, help,
  resize, interrupt and clean exit tested; credentials/login/ambient home
  unused; network denial enforced; no mutation verified.

## Files and reproduction

| Path | Purpose |
| --- | --- |
| `probe.py` | Self-isolating PTY probe, documented-feature extraction and sanitized report writer |
| `test_session.py` | Automated unit, sanitization, network and full end-to-end probe tests |
| `results/session.json` | Generated sanitized evidence |
| `README.md` | This report and limits |

From this directory:

```sh
python3 probe.py                 # writes results/session.json (~35 s)
python3 probe.py --net-check-only
python3 test_session.py          # 10 tests, includes one full probe (~35 s)
```

Requirements: Linux x86-64, Python 3.10+, `pexpect` 4.9, util-linux `unshare`
with unprivileged user namespaces, and `ip` (or the built-in ioctl fallback).
`probe.py --entry/--node/--bun/--ozma-js/--output` can point at alternate pinned
paths, but the recorded result uses the exact paths above.

## Limits

- No GitHub account, token, login, provider or inference request was used, and
  the interactive provider path was not tested because documented features do
  not offer an account-free loopback provider.
- PTY parity stops at the folder-trust screen: no folder was trusted, no tool
  was approved, no shell/edit/model action ran, and interactive `/help` after
  trust was not exercised.
- Network denial is for this probe's private user/network namespace only; it is
  not a production sandbox claim for Copilot.
- Node `v22.22.0`, Bun `1.5.0` and embedded libnode `v22.22.3` (same ABI 127)
  are compatibility samples, not a performance or full-application parity
  claim. Bun's extra disposable cache file is runtime-specific.
- Tests are a single deterministic run on Linux x86-64 against this pinned
  pre-release package; they do not establish update compatibility or behavior
  with real accounts.
- No GitHub software or runtime is included or redistributed here; the pinned
  package's pre-release terms apply.
