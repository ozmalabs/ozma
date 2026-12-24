# Ozma chat demo: pinned Copilot 1.0.63 provider conversation

Self-contained Linux x86-64 source demo under `js_runner/conversation/demo/`.
It builds the existing sibling host, dispatch addon and conversation profile
selector, then runs the unchanged official `@github/copilot@1.0.63` JavaScript
application once with a fixed prompt (`Reply OK`) against a deterministic
synthetic Anthropic Messages provider on loopback inside a private
`unshare -Urn` user/network namespace.

The default entry is the official **`npm-loader.js`** running on embedded
**Node 24.22.1** (`libnode.so.137`), built through the sibling
`../engine24/portable.sh`. The explicit **`--direct-entry`** control selects
the pinned **`index.js`** instead. No application file is edited or replaced.

This is a demonstration and validation fixture, not real inference, a
production sandbox, or a memory/performance claim. Only files in this
directory are created or edited by this demo.

## Boundaries

- No GitHub login, token, provider API key or other credential is used or
  forwarded to the child. Provider request auth headers must be empty.
- No interactive input, tool approvals, file edits or arbitrary working
  directory are accepted. `HOME` and the working directory are disposable and
  removed after every run.
- The run executes only inside a private user/network namespace with loopback
  only (`lo`, no default route, external connect denied, closed loopback
  proxies) and a fixed minimal environment.
- The external Copilot binary/native package path is not used: optional native
  packages are omitted and refused at install and verification time. Process
  proof must show only the host binary, mapped `libnode.so.137`, and no
  external Copilot executable.
- The fixed invocation shape is:

  ```text
  ozma-chat-run --host ABS --preload ABS --addon ABS --stats
    [--disable] [--low-memory] ABS_ENTRY \
    -p "Reply OK" --disable-builtin-mcps --no-auto-update \
    --model claude-sonnet-4.6
  ```

## Files

| Path | Role |
| --- | --- |
| `package-lock.json`, `package.json` | Shipped registry pins for `@github/copilot@1.0.63` and its non-optional dependencies (`detect-libc@2.1.2`, `os-theme@0.0.8`, `typescript@5.9.3`), with full sha512 SRI. Optional platform packages remain listed as optional and are never installed. |
| `demo.py` | Build/layout verification, pinned npm retrieval and offline install, sibling host/dispatch/profile builds, isolated run/validation and JSON report generation. |
| `build.sh` | Build entry point. |
| `demo.sh` | Run entry point (normal selector layout, explicit host-only paths, or automatic temporary build). |
| `tests/test_demo.py` | Offline unit tests for pins, SRI, refusal safety, command shapes, explicit-path rules and validation failures. |
| `tests/test_live_demo.py` | Live isolated checks for loader/direct entries and enabled/disabled/low-memory modes; skips if no prerequisite layout/prebuild is available. |
| `.gitignore` | Ignores local `out/`, `__pycache__/` and `.pyc` files. |

Reused read-only siblings:

- `../../session/newer/probe.py` for the synthetic provider, disposable
  directories, network policy, child environment, `/proc` proof and package
  tree digest.
- `../../host` and `../../dispatch` for the embedded host and dispatch
  preload/addon, built with external temporary Cargo target directories,
  `--locked`, offline first.
- `../engine24/portable.sh` for the host build against pinned
  `@scriptc/libnode-linux-x64-gnu@0.6.0` and official Node v24.22.1 headers.
- `../profile` for `ozma-chat-run`; the selector handles both pinned entries
  (`npm-loader.js` and `index.js`) and refuses changed or unsupported paths.

## Build

```sh
conversation/demo/build.sh --out /abs/new/build-dir
```

The output directory must be a new or empty non-symlink directory; existing
non-empty directories, files and symlinks are refused without modification.
Without `--out`, a fresh private directory is created and its absolute path is
printed on stdout.

Build steps:

1. Read `package-lock.json`; require exact HTTPS `registry.npmjs.org` URLs,
   sha512 SRI values and the expected non-optional pinned package set.
2. Download the pinned tarballs, verify each sha512 SRI, then install offline
   with `npm install --ignore-scripts --omit=optional` into a staging
   directory and verify before moving into `OUT/node_modules`.
3. Verify the Copilot package metadata, `npm-loader.js`, `index.js`, `app.js`,
   `package.json`, `prebuilds/linux-x64/runtime.node`, exact byte sizes/hashes
   and full package tree digest (316 files); refuse optional native packages.
4. Run `../engine24/portable.sh OUT/engine24`, yielding
   `OUT/engine24/ozma-js` and verified `OUT/engine24/libnode24/libnode.so.137`
   (Node 24.22.1, ABI 137).
5. Build `../../dispatch` and (unless `--host-only`) `../profile` with
   Cargo `--locked --release --offline` in private external target directories.
   `--online` explicitly allows a retry with dependency retrieval if the
   offline Cargo build fails.

Resulting layout:

```text
OUT/
  node_modules/...                     verified Copilot 1.0.63 + deps
  engine24/ozma-js                     Node 24.22.1 embedded host
  engine24/libnode24/libnode.so.137    verified libnode + manifest/license files
  dispatch/preload.cjs                 unchanged dispatch preload
  libozma_dispatch.so                  built dispatch addon
  ozma-chat-run                        built selector (omitted with --host-only)
```

`--host-only` skips building the selector and is useful while the sibling
profile is being changed; a host-only layout cannot run in selector mode.

## Run

Normal selector mode using a full layout:

```sh
conversation/demo/demo.sh --out /abs/build-dir
# control, default loader disabled, and low-memory:
conversation/demo/demo.sh --out /abs/build-dir --direct-entry
conversation/demo/demo.sh --out /abs/build-dir --disable
conversation/demo/demo.sh --out /abs/build-dir --low-memory
```

With no `--out` or explicit host-only paths, `demo.sh` builds a new temporary
layout, runs the demo, and removes that temporary layout on exit.

Host-only validation with explicit absolute paths (for example, a prebuilt
Node-24 host before a full build):

```sh
conversation/demo/demo.sh --host-only \
  --host /abs/ozma-js \
  --preload /abs/dispatch/preload.cjs \
  --addon /abs/libozma_dispatch.so \
  --entry /abs/node_modules/@github/copilot/npm-loader.js
# explicit index.js control must include --direct-entry:
conversation/demo/demo.sh --host-only \
  --host /abs/ozma-js \
  --preload /abs/dispatch/preload.cjs \
  --addon /abs/libozma_dispatch.so \
  --entry /abs/node_modules/@github/copilot/index.js \
  --direct-entry
```

`--host-only --out /abs/layout` runs that layout's host directly without the
selector. `--report FILE` writes the JSON validation report. `--online` is
accepted only for an automatic temporary build.

Run behavior:

- Default entry is `OUT/node_modules/@github/copilot/npm-loader.js`;
  `--direct-entry` selects `index.js`. In explicit mode the entry basename must
  match the chosen mode.
- Selector mode always invokes `ozma-chat-run` with the exact option shape
  above. Host-only mode invokes the host directly with the matching
  `--require preload entry` form and `OZMA_JS_*` activation environment, or
  `entry` without preload/environment under `--disable`.
- `--low-memory` maps to selector `--low-memory` (before `ENTRY`), which passes
  host `--optimize-for-size` before `--require`/entry; in host-only mode the
  demo passes `--optimize-for-size` before `--require`/entry itself.
- The fixed app arguments after the entry are only
  `-p "Reply OK" --disable-builtin-mcps --no-auto-update --model claude-sonnet-4.6`.

## Validation asserted

Every run starts with `unshare -Urn` re-execution and checks:

- Network is loopback-only (`["lo"]`), no default route, loopback connect works
  and external connect is denied; child environment has no credentials.
- Exit status is 0 and stdout is exactly `b"OK\n\n"` (`OK` visible reply).
- Exactly one provider request: `POST /v1/messages`, model
  `claude-sonnet-4.6`, streaming, at least one message, and no auth headers
  (`authorization`, `x-api-key`, token/API-key/cookie style headers absent).
- No login prompt, no persisted trusted folder, unchanged work directory, and
  disposable root removed.
- Log markers for offline mode and custom `anthropic` provider; no GitHub login.
- Process tree has one process, executable equals the specified host and its
  hash, embedded `libnode.so.137` is mapped, no external Copilot binary or
  native Copilot mapping exists, and the host entry argument equals the
  selected pinned entry (checked independently of the probe's generic first
  `.js` argument field, which sees `--require preload.cjs`).
- Selector mode emits exactly one `OZMA_JS_SELECTION` line: `selected` for
  enabled runs and `disabled` for `--disable`; host-only mode emits none.
- Enabled runs emit exactly one `OZMA_JS_STATS` line with valid non-negative
  fields, positive `native_calls` and positive `peak_scratch_bytes`;
  `--disable` emits none.
- Pin audit: Copilot package tree digest/file count match before and after,
  and all pinned file hashes/sizes were verified before the run.

Observed in this environment (both explicit host-only and full selector
layout): loader entry `npm-loader.js` recorded 71 native dispatch calls and
direct `index.js` recorded 45 in enabled runs; `--disable` omitted stats and
preload; `--low-memory` passed the expected host flag; all runs returned
exactly `OK\n\n` with one unauthenticated provider request.

## Tests

```sh
cd conversation/demo
python3 tests/test_demo.py
```

Offline unit tests (16) cover the shipped lockfile pins and alterations,
tarball SRI verification, new/non-empty/file/symlink output refusal, selector
and host-only command/env shapes, explicit entry-kind rules, prefixed stats
parsing, sensitive-header detection and validation failure paths.

Live isolated tests:

```sh
# auto-detect /tmp/opencode prebuilt host + pinned package (host-only), or skip
python3 tests/test_live_demo.py

# test an existing full build layout in selector mode
OZMA_DEMO_TEST_OUT=/abs/build-dir python3 tests/test_live_demo.py
```

The live test class runs loader and direct entries in enabled and
disabled+low-memory modes and checks the full report for each. It skips cleanly
when no layout or prebuilt host/package is available.

## Limits

- The provider is a fixed local fixture; this proves routing, isolation and
  rejection checks, not model quality or real GitHub Copilot inference.
- `unshare -Urn` is the Linux sandbox used here; it is not a production
  security boundary.
- The demo depends on sibling `../engine24/portable.sh` and `../profile` build
  outputs; it does not modify them and does not claim their internal policy
  beyond the assertions checked here.
- Build network access is required for the pinned Copilot tarballs and the
  engine24 portable builder's pinned libnode/header downloads. The demo run
  itself is confined to loopback and needs no account or network.
