# J11 linked conversation verification

This directory contains a real noninteractive conversation integration check
for the unchanged official package at
`/tmp/opencode/ozma-js-newer/node_modules/@github/copilot` (1.0.63). It accepts
either of the two real pinned entries:

| Entry | Bytes | Pinned SHA-256 | Contract |
| --- | ---: | --- | --- |
| `index.js` | 16,030 | `b2904b2bf518a96c1bd2222b1419fbee0214820534db430c8dac48849baa934d` | Original default entry contract |
| `npm-loader.js` | 1,310 | `75608f8c286d520a1bec7296bcfbf3e19bc65a65d4ee75744ef0fc28325e479b` | Verified alternative loader entry |

The requested entry is identified by its resolved path inside the package and
must match that file's pinned digest and byte length before any arm runs.
`app.js` and `npm-loader.js`/`index.js` package hashes plus the full package
tree digest remain verified before and after. Any other entry or digest is
rejected.

It only creates files in this new `conversation/verify/` directory. It reads
and reuses helpers from `../../session/newer/probe.py` without modifying
`probe.py` or its PTY work: the isolated child environment, disposable
directories, loopback network policy, `/proc` proof, package hashing and the
synthetic Anthropic Messages `Model` handler.

## Entries and host requirements

- `index.js` keeps its original contract: direct embedded host or selector;
  selected arms must emit exactly one `OZMA_JS_STATS` line per prompt.
- `npm-loader.js` is accepted as the alternative verified entry only with an
  embedded Node 24+ host (the harness records `host_runtime.node_version`,
  `node_major` and requires major `>= 24`). The direct loader test uses
  `/tmp/opencode/ozma-engine24/cargo-target/release/ozma-js` (embedded Node
  `v24.22.1`, `libnode.so.137`).
- **Never a native executable**: before running, every optional platform
  package (`@github/copilot-linux-x64`, musl/arm/darwin/win32 variants) must be
  absent. The loader's native-binary branch is left unreachable and refused.
  Every process in every captured process tree must resolve to the configured
  embedded `ozma-js` host with matching executable hash and `libnode` mapped;
  no external Copilot binary, native Copilot mapping or native executable argv
  is allowed. The report records `native_executable_guard` and
  `process_maps.native_executable_cmdline_seen: false`.
- **Clean environment**: child processes receive only the explicitly built
  allow-listed environment (`HOME`, `TMPDIR`, fixed `PATH`, `LANG`, `TERM`,
  offline/auto-update flags, loopback-closed proxy variables and the three
  synthetic provider variables). Ambient `NODE_OPTIONS`, `NODE_PATH`,
  `LD_PRELOAD`, `LD_LIBRARY_PATH`, `LD_AUDIT`, `OZMA_JS_*`, `npm_config_*`,
  `COPILOT_HOME`, credential/token variables and all other ambient variables
  are absent. Per-arm state records the key list, clean flag and forbidden-key
  check.
- **Multiple stats lines during respawn**: `index.js` requires exactly one
  stats line per selected invocation. `npm-loader.js` selected arms may
  optionally emit multiple valid `OZMA_JS_STATS` lines if a loader/app respawn
  also loads the preload. Every line is retained in `stats_lines`, counted in
  `stats_line_count`, aggregated into `stats_aggregate`, and summed/maxed in
  `stats_totals`; all numeric objects must have non-negative integer
  `native_calls`, `fallback_calls` and bounded `peak_scratch_bytes`, with
  aggregate native calls positive.

## Arms and artifacts

The existing artifacts are resolved to absolute paths before invocation:

- host: `../../host/target/release/ozma-js` (or `--host` override, e.g. the
  embedded Node 24 host)
- preload: `../../dispatch/preload.cjs`
- addon: `../../dispatch/target/release/libozma_dispatch.so`
- selector sibling: `../profile/target/release/ozma-chat-run`

The selector uses the same CLI as `../../selection` `ozma-run`:

```sh
ozma-chat-run --host ABS --preload ABS --addon ABS --stats \
  [--disable] [--low-memory] ABS_ENTRY [args...]
```

| Arm | Invocation | Selection | Stats | Addon mapped | `--optimize-for-size` |
| --- | --- | --- | --- | --- | --- |
| `direct` | embedded `ozma-js ENTRY [args]` | none | none | no | no |
| `disabled` | selector `--stats --disable` | `false`, `disabled` | none | no | no |
| `dispatch` | selector `--stats` | `true`, `selected` | numeric | yes | no |
| `low_memory_only` | selector `--stats --disable --low-memory` | `false`, `disabled` | none | no | yes |
| `combined` | selector `--stats --low-memory` | `true`, `selected` | numeric | yes | yes |

No sibling files are edited. If the selector is absent, default `all` runs the
direct arm and records the selector arms as skipped with `selector_missing`
(`comparison_complete: false`); an explicitly requested selector arm fails
clearly. Once the sibling exists, running all arms updates the requested
output report.

## What is checked

- **Isolation**: the script re-executes itself with `unshare -Urn`; only
  loopback is up, there is no default route, external connections fail, and
  child environment is explicitly constructed with no ambient variables,
  credentials or API keys.
- **Linked conversation**: per arm, a fresh empty disposable `HOME` and work
  directory are used. Three separate noninteractive `-p` processes use the
  documented `--session-id=<uuid>` (new session), `--resume=<uuid>` and
  `--session-id=<uuid>` (resume existing session) options to share one session
  store across restarts. `--silent` keeps stdout limited to the reply.
- **Synthetic loopback model**: the probe's Anthropic Messages SSE handler is
  subclassed only to retain request payloads for marker inspection. Each turn
  returns a unique deterministic reply marker; no real inference, GitHub login,
  API key, bearer token or `login` prompt is involved.
- **Request markers and no tools**: exactly one `POST /v1/messages` per prompt
  (three per arm), model `claude-sonnet-4.6`, streaming, no auth headers. The
  messages contain all earlier and current prompt markers plus only earlier
  reply markers, alternate user/assistant roles (`1`, `3`, `5` messages), and
  contain zero `tool_use`/`tool_result` blocks. No `--allow-*`, `--yolo` or
  tool grants are passed; no tool ran and the work directory stays empty.
- **Exact outputs and exit**: each turn's stdout bytes equal the expected
  reply plus the observed CLI terminator (`reply + "\n\n"`), stdout hashes are
  recorded, every process exits `0`, and stderr after removing only documented
  `OZMA_JS_SELECTION`/`OZMA_JS_STATS` marker lines is empty and byte-identical
  across arms.
- **Hashes**: package `package.json` version/commit, the three probe-pinned
  file hashes and the selected entry digest/size are verified; the full package
  tree digest and file count are identical before and after. Host, preload,
  addon and selector SHA-256 hashes and sizes are captured before and after and
  required unchanged.
- **Process maps**: at each prompt while the app waits for the synthetic model
  response, `/proc` is sampled for the full process tree. The executable and
  hash match `ozma-js`; a `libnode.so.*` mapping is present (`libnode.so.137`
  for the Node 24 loader test); no external Copilot binary or native Copilot
  mapping appears. The dispatch addon is mapped only in
  `dispatch`/`combined`, `--require preload` appears only in selected arms,
  `--optimize-for-size` appears only in the two low-memory arms, and no
  permission flags or native executable argv appear.
- **Numeric stats**: selected arms must emit `OZMA_JS_SELECTION` and valid
  numeric `OZMA_JS_STATS` records; index requires one per turn, loader accepts
  one or multiple during respawn with all lines recorded. Disabled/direct arms
  must emit neither stats lines nor addon mappings, while disabled arms still
  emit their selection decision.
- **Sanitized report**: reports store only hashes, booleans, counts, numeric
  stats, synthetic marker labels, environment key names and safe relative
  fields. They never store absolute paths, raw process argv, session ids,
  captured provider payloads, stdout/stderr bytes or credentials. Tests assert
  this with path/secret regexes.

## Commands

From this directory:

```sh
# Direct loader test using embedded Node 24 (generates loader-direct.json)
python3 verify.py \
  --host /tmp/opencode/ozma-engine24/cargo-target/release/ozma-js \
  --entry /tmp/opencode/ozma-js-newer/node_modules/@github/copilot/npm-loader.js \
  --arms direct --output results/loader-direct.json

python3 verify.py --arms direct        # direct embedded host, index.js default
python3 verify.py --direct-only        # same shortcut
python3 verify.py                      # all five arms when sibling exists
python3 verify.py --arms all           # all five arms (selector required)
python3 verify.py --arms dispatch      # explicit selector arm; errors if missing
python3 verify.py --net-check-only      # print isolated namespace policy
python3 test_verify.py                 # unit, isolation, stored reports, direct e2e
```

Full loader selector run after the sibling selector supports the loader entry
can use the same options with the Node 24 host, loader entry, `--arms all`, and
a separate output path such as `results/loader-all.json`.

## Files

| Path | Purpose |
| --- | --- |
| `verify.py` | Isolated five-arm verification harness for pinned `index.js` or `npm-loader.js` |
| `test_verify.py` | Unit tests, isolation, stored sanitized reports and direct index/loader end-to-end tests |
| `results/conversation.json` | Preserved original sanitized `index.js` all-arms report |
| `results/loader-direct.json` | Sanitized direct `npm-loader.js` report under embedded Node 24 |
| `README.md` | Scope, checks, commands and limits |

## Limits

- Read-only reuse of `../../session/newer/probe.py`; its PTY experiments are
  not modified or rerun here.
- `npm-loader.js` is verified only as the pinned fallback loader with optional
  native platform packages absent under embedded Node 24; its native executable
  branch is never permitted or exercised.
- Real application execution only; responses come from a deterministic
  synthetic loopback fixture and establish wiring, markers, routing and
  process/stat evidence, not model quality.
- Network denial applies to this probe's private user/network namespace only.
- Stats are diagnostic counts, not timing or memory claims.
- Results are one Linux x86-64 sample against pinned `@github/copilot@1.0.63`;
  no update compatibility, production safety or full application equivalence
  claim is made.
