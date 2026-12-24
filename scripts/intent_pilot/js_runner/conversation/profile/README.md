# Ozma conversational profile: Copilot 1.0.63 entry selector (J11)

Standalone Rust workspace (`[workspace]`, crate `ozma-chat-profile`) for a
distinct experimental profile of the official direct
`@github/copilot@1.0.63` JavaScript application. It pins and qualifies the
direct entry `index.js`, its verified alternate entry `npm-loader.js` (on
embedded Node >=24 without optional native packages), the sibling payload
`app.js`, `package.json`, and the Linux x64 `prebuilds/linux-x64/runtime.node`
native prebuild loaded by that application. It does not modify application
files, run a real account/provider session, copy upstream source, or reuse the
RC1 (0.0.369) pins. The sibling RC1 `selection/`, `graph/`, `dispatch/` and
`host/` files are reused read-only and remain untouched.

The graph is a compact reviewed API-only syntax record for the joint
`path.basename` / `path.dirname` policy, `posix-path-v1`. Selection is
deliberately conservative: an unsupported, changed-payload, missing or
disabled invocation stays on the specified host without preload and without
retry. `npm-loader.js` selection is refused when the optional native
`@github/copilot-linux-x64` package is present. This crate contains no
production enablement, compatibility guarantee or memory-reduction claim.

## Pinned payload (1.0.63)

All hashes and byte lengths are verified before extraction and before every
selected launch. The application never rewrites or supplies these files.

| Relative file | Bytes | SHA-256 | Role |
| --- | ---: | --- | --- |
| `index.js` | 16,030 | `b2904b2bf518a96c1bd2222b1419fbee0214820534db430c8dac48849baa934d` | direct entry; alternate loader's imported entry |
| `app.js` | 9,904,363 | `4e546b0f9bd7fefaf70613fa6ab6fa970bef0690694a0e6d7a80791b8a0abc03` | application payload |
| `npm-loader.js` | 1,310 | `75608f8c286d520a1bec7296bcfbf3e19bc65a65d4ee75744ef0fc28325e479b` | alternate official launcher entry for embedded Node >=24 |
| `package.json` | 2,271 | `0891333133e93d0f81dead37b6d07ae9117c13bbdcc3670478e2e9c325d4e661` | package identity `@github/copilot@1.0.63` |
| `prebuilds/linux-x64/runtime.node` | 37,386,920 | `ac6f36a82c72c552a2927b1b06c6b297ccdf6072d52b879ab365e6090f523150` | loaded native runtime addon |

Verified source directory:
`/tmp/opencode/ozma-js-newer/node_modules/@github/copilot`.

## Layout

- `Cargo.toml`, `Cargo.lock` — standalone offline workspace crate
  (`ozma-chat-profile`; offline deps `serde_json`, `sha2`); builds
  `target/release/ozma-chat-run` and `target/release/ozma-chat-graph`
- `graph.json` — checked-in compact reviewed graph record embedded at compile
  time in `ozma-chat-run` (`include_bytes!`); schema
  `ozma-js-chat-profile-graph/2`, SHA-256
  `fb5ddee8ebb6455dd12418745079fba1e88931a4ab210a172837c7119aa6a68c`
- `extract.py` — read-only Ozagia `ozagia.index.js_bindings.parse` extraction
  for both analyzed entries plus `npm-loader.js`/package/runtime pins and Rust
  graph-record generation
- `src/lib.rs` — graph schema/pin validation, two-entry facts aggregation,
  all-five-file payload verification, alternate-entry qualification and
  optional-native-package refusal
- `src/main.rs` — `ozma-chat-run` CLI, qualification/fallback `exec` behavior,
  stats line and `OZMA_JS_APP` diagnostic environment
- `src/bin/ozma_chat_graph.rs` — facts-on-stdin to graph-record builder
- `tests/selector_cli.rs` — mock-host selector tests including changed payload,
  missing addon, disabled, loader positive/refusal and direct-index controls
- `tests/negative_extract.py` — altered entry/app/loader/package/runtime and
  missing loader/runtime extraction negative controls
- `tests/test_smoke.py` — offline `--version`/`--help` smoke controls for direct
  `index.js` and alternate `npm-loader.js` using the existing
  `../../dispatch/preload.cjs` and `../../dispatch/target/release/libozma_dispatch.so`
  plus the existing embedded hosts
- `tests/fixtures/` — mock host, mock preload and mock addon placeholder used
  only by selector tests
- `repro/run.sh` — build, graph check, negative controls, Rust tests, clippy,
  rustfmt check and smoke controls

## Extraction and graph aggregation

Run with Ozagia's virtual-environment interpreter from the ozma checkout root:

```sh
ozagia/.venv/bin/python \
  ozma/scripts/intent_pilot/js_runner/conversation/profile/extract.py \
  --check --output \
  ozma/scripts/intent_pilot/js_runner/conversation/profile/graph.json
```

To regenerate after a reviewed source change (only the pinned
`@github/copilot@1.0.63` payload is accepted):

```sh
cd ozma/scripts/intent_pilot/js_runner/conversation/profile
cargo build --release --offline --locked --bin ozma-chat-graph
/applications/data/projects/ozmadev/ozagia/.venv/bin/python extract.py \
  --entry /tmp/opencode/ozma-js-newer/node_modules/@github/copilot/index.js \
  --builder target/release/ozma-chat-graph --output graph.json
# Update PINNED_GRAPH_SHA256 in src/lib.rs to the printed digest, then rebuild.
```

`extract.py` reads the entry directory and pinned assets read-only, checks the
exact package/version, `index.js`, `app.js`, `npm-loader.js`, `package.json`
and `runtime.node` SHA-256 and byte length pins, parses both analyzed
JavaScript entries with `ozagia.index.js_bindings.parse`, and sends only
bounded syntax facts to the Rust `ozma-chat-graph` builder. No source text or
snippets are retained in the facts or graph. Only import/call subtrees with
**no ERROR or missing node in the node or any ancestor** contribute evidence.
Both minified analyzed entries declare `whole_file_eligible: false` and
`parse.clean_evidence_only: true`.

Recorded facts for the unchanged 1.0.63 payload:

| Entry | Parse errors | `path`/`node:path` imports | Clean imports | Path bindings | `basename` path-bound (direct/member/posix) | `dirname` path-bound (direct/member/posix) | Unresolved |
| --- | ---: | ---: | ---: | ---: | --- | --- | ---: |
| `index.js` | 0 | 5 (0 `path`, 5 `node:path`) | 5 | 5 | 5 (5/0/0) | 2 (1/1/0) | 0 |
| `app.js` | 4 | 194 (130 `path`, 64 `node:path`) | 194 | 140 | 55 (12/39/4) | 87 (51/33/3) | 20 |

`npm-loader.js` is pinned by hash/size and always verified with the other four
files; it is not part of the clean path import/call evidence table.

The validator requires both analyzed entries with their independent
SHA-256/byte pins, the `npm-loader.js` pin, clean POSIX path import evidence,
non-zero error-free path-bound evidence for both `basename` and `dirname`,
consistent class/count formulas, safe paths/identifiers, bounded strings, the
exact five-file payload manifest, and rejects snippet-like keys.
`PINNED_ENTRY_SHA256`, `PINNED_APP_SHA256`, `PINNED_LOADER_SHA256`,
`PINNED_PACKAGE_SHA256`, `PINNED_RUNTIME_SHA256` and `PINNED_GRAPH_SHA256` in
`src/lib.rs` pin the graph and all payload bytes. There is no runtime graph or
payload override.

Limits: import bindings are syntactic evidence without scope/shadow
resolution; unresolved member calls are counted separately and not attributed
to `path`/`node:path`; the graph covers static ESM import/call syntax and does
not resolve bundled CommonJS require wrappers or dynamic loads; graph hashes
authenticate the pinned payload bytes only and establish neither runtime call
counts nor full application compatibility, immediate-caller counts, provider
continuity or memory savings.

## Build and run

```sh
cd ozma/scripts/intent_pilot/js_runner/conversation/profile
cargo build --release --offline --locked
```

CLI (same option shape as the RC1 `../../selection` `ozma-run`, with the new
binary name):

```sh
target/release/ozma-chat-run \
  --host /abs/ozma-js \
  --preload /abs/preload.cjs \
  --addon /abs/libozma_dispatch.so \
  [--stats] [--disable] [--low-memory] \
  /abs/.../@github/copilot/{index.js|npm-loader.js} [ARGS...]
```

Options are parsed only before `ENTRY`; use `--` before an entry beginning
with `--`. Arguments after `ENTRY` are passed through unchanged. `--stats`,
`--disable`, and `--low-memory` are selector options.

- **Supported entries**: the pinned direct `index.js` is preserved for embedded
  Node 22/24 hosts. The pinned `npm-loader.js` is an alternate supported entry
  only for embedded Node >=24 (for example
  `/tmp/opencode/ozma-engine24/cargo-target/release/ozma-js`, embedded Node
  `v24.22.1`, ABI 137). On Node <24 the unchanged loader itself reports its
  Node requirement and exits; the selector does not retry or substitute.
- **Payload verification**: every selected invocation verifies all five pinned
  files relative to the canonical entry's package directory: `index.js`,
  `app.js`, `npm-loader.js`, `package.json` and
  `prebuilds/linux-x64/runtime.node`, even when `index.js` is the entry. Entry
  matching is by pinned SHA-256/byte length and classifies the invocation as
  direct `index.js` or alternate `npm-loader.js`.
- **Optional native refusal**: for a `npm-loader.js` entry, selection is
  refused with reason `native_package_present` when the optional
  `@github/copilot-linux-x64` package exists under `node_modules/@github/`
  in the package directory or any ancestor checked by Node-style package
  resolution (checked for both canonical and original entry paths). Direct
  `index.js` mode remains selectable. The refused loader falls back to the
  specified host on the original loader without preload; no `--low-memory`
  flag is attached for that refused loader case.
- **Selection** qualifies only if the embedded graph matches its compile-time
  digest and schema/policy pins, the entry resolves to one of the pinned entry
  bytes, all five payload files resolve to regular files with matching SHA-256
  and size, dispatch policy is `posix-path-v1` (unless `--disable`), loader
  optional-native refusal passes, and `--preload`/`--addon` are absolute
  canonicalizable regular files.
- **Selected** execs the specified host (`NOT node`) with:
  `HOST [--optimize-for-size] --require PRELOAD ABS_ENTRY ARGS...` and sets
  `OZMA_JS_ENTRY=<canonical selected entry>`,
  `OZMA_JS_APP=<canonical app.js>` (diagnostic metadata only; it never gates or
  enables dispatch), `OZMA_JS_DISPATCH=posix-path-v1`,
  `OZMA_JS_ADDON=<canonical addon>`. With `--stats`, it sets
  `OZMA_JS_STATS=1` and forwards diagnostic `OZMA_JS_ATTRIBUTION=1` **only**
  when the incoming environment explicitly had `OZMA_JS_ATTRIBUTION=1`;
  otherwise `OZMA_JS_ATTRIBUTION` is removed. Without `--stats`, both
  `OZMA_JS_STATS` and `OZMA_JS_ATTRIBUTION` are removed.
- **Fallback** executes the same specified host with the original `ENTRY` and
  `ARGS`, never adds `--require`/preload, and clears all six `OZMA_JS_*` keys
  including `OZMA_JS_APP` from the child environment. It never retries.
- `--disable` turns off native dispatch selection only; it does not disable
  the independent `--low-memory` option. With `--low-memory`, a matched pinned
  payload passes `--optimize-for-size` to the host before `--require`
  (selected) or before `ENTRY` (fallback, including `--disable` or dispatch
  file fallback). Unrecognized, missing, changed-payload or refused-loader
  entries never receive `--optimize-for-size`. This V8 flag is independent of
  preload dispatch; no memory-reduction claim is made.
- With `--stats`, one stderr line is printed:
  `OZMA_JS_SELECTION {"selected":bool,"reason":"..."}`. The JSON shape stays
  `{selected, reason}` regardless of flags. Reasons: `selected`, `disabled`,
  `entry_invalid`, `entry_sha256_mismatch`, `payload_invalid`,
  `payload_sha256_mismatch`, `native_package_present`, `files_invalid`,
  `policy_invalid`, `graph_invalid`, `invalid_arguments` (the latter exits 2
  and is not an exec fallback).

The existing RC1 preload reads `OZMA_JS_ENTRY`, `OZMA_JS_DISPATCH`,
`OZMA_JS_ADDON`, `OZMA_JS_STATS`, and `OZMA_JS_ATTRIBUTION`; it ignores
`OZMA_JS_APP`, so `OZMA_JS_APP` is provided solely as diagnostic metadata for
an opt-in diagnostic preload and does not change attribution or gating by
itself.

## `process.execPath` re-invocation and preload drop (documented)

With the pinned `npm-loader.js` on embedded Node >=24 and no optional native
package, the loader imports `./index.js` in the loader process. For
`--version`/`--help`, the pinned `index.js` loader then spawns the application
child through `process.execPath` with `process.execArgv` preserved (including
`--require <preload>`), a canonical `index.js` script argument, and the
application arguments. The existing preload activation requires
`process.argv[1] === OZMA_JS_ENTRY` and `OZMA_JS_ENTRY` to be canonical.

- For an `npm-loader.js` invocation, the selector sets `OZMA_JS_ENTRY` to the
  canonical selected entry `npm-loader.js`. The loader process therefore
  activates the preload and dispatches native path operations. The
  `process.execPath` child has `process.argv[1]` equal to canonical `index.js`,
  which does not match `OZMA_JS_ENTRY=npm-loader.js`; the existing preload's
  entry gate safely refuses activation in that child and leaves its builtins
  untouched. This is observed as one `OZMA_JS_STATS` record from the loader
  process, not a retry or failure. The child runs on the compatibility path.
- For a direct `index.js` invocation, the selector sets `OZMA_JS_ENTRY` to
  canonical `index.js`; the same `process.execPath` child matches that canonical
  entry, so both loader and child emit stats records (two records for
  `--version`/`--help`).
- Setting `OZMA_JS_ENTRY=index.js` for an `npm-loader.js` invocation was
  considered and not used: the loader's own `process.argv[1]` would then fail
  the gate (dropping preload in the loader process) and `OZMA_JS_ENTRY` would
  no longer name the selected entry. This profile never retries or modifies
  the preload/application files.
- Strace of the loader `--version` run shows the selector execve, then two
  execves of the same embedded Node 24 host binary (loader process and its
  `process.execPath` app child); no external `node`, `bun`, `copilot` or
  `@github/copilot-linux-x64` executable is executed.

## Tests, negative controls and smoke evidence

```sh
cd ozma/scripts/intent_pilot/js_runner/conversation/profile
./repro/run.sh
```

`cargo test --offline --locked` covers 8 unit tests (embedded graph pin and
five-file/loader pins, two-entry clean evidence, altered graph
bytes/semantics, builder payload pins, disabled/altered-graph reasons, stats
JSON shape) and 22 mock-host CLI tests:

- direct `index.js` selected `--stats` argv/env rewrite with canonical
  entry/app/addon, `OZMA_JS_APP` canonical app path, `posix-path-v1`, stats key
  only under `--stats`, ambient key replacement, and attribution forwarded only
  when incoming `OZMA_JS_ATTRIBUTION=1` with `--stats`
- alternate `npm-loader.js` selected with canonical loader `OZMA_JS_ENTRY` and
  canonical `OZMA_JS_APP`; direct index mode fields preserved
- loader refused with `native_package_present` when optional
  `@github/copilot-linux-x64` is present in an ancestor, while direct `index.js`
  remains selected under the same package layout; changed `npm-loader.js`
  rejects even a direct `index.js` invocation because all five payload files
  are always pinned
- selected without stats clears ambient stats/attribution while keeping
  dispatch keys and diagnostic app path
- `--disable` fallback: no `--require`, original entry/args, all six
  `OZMA_JS_*` keys cleared (including `OZMA_JS_APP`)
- negative controls: missing entry, altered entry SHA-256, changed `app.js`
  payload, changed `runtime.node` asset with matching entry/app/loader/package,
  missing payload file, missing addon, relative preload, host-exit propagation
  without retry, fallback executes specified host rather than `node`, invalid
  arguments
- `--low-memory`: `--optimize-for-size` before `--require`/entry only for a
  matched pinned payload, independent of `--disable`, omitted for
  unrecognized/missing/changed/refused entry, passed as an application arg when
  placed after `ENTRY`

`tests/negative_extract.py` verifies the checked-in graph matches extraction
and rejects altered `index.js`, altered `app.js`, altered `npm-loader.js`,
altered `package.json`, altered `runtime.node`, missing `npm-loader.js` and
missing `runtime.node` without writing a graph.

`tests/test_smoke.py` runs only offline `--version`/`--help` in disposable
homes/work directories with `COPILOT_OFFLINE=true`, auto-update disabled,
loopback-closed proxies and no credentials/accounts/provider calls. It uses the
existing `../../dispatch/preload.cjs` and `libozma_dispatch.so` unchanged:

- direct `index.js` with the existing Node 22 embedded host: baseline, selected
  no-stats, selected stats, attributed and disabled modes agree byte-for-byte on
  stdout/stderr after removing diagnostic lines; disabled emits
  `{"selected":false,"reason":"disabled"}` and no stats line; selected stats
  emits two `OZMA_JS_STATS` records (loader parent plus app child) summing
  `native_calls=31` for `--version` and `--help`, `peak_scratch_bytes=184`,
  attribution immediate entry counts summing `direct_entry_calls=14` with both
  basename and dirname >0
- alternate `npm-loader.js` with `/tmp/opencode/ozma-engine24/cargo-target/release/ozma-js`
  (embedded Node 24): baseline, selected no-stats, selected stats, attributed
  and disabled modes agree byte-for-byte on stdout/stderr after removing
  diagnostic lines; disabled emits `{"selected":false,"reason":"disabled"}` and
  no stats line; selected stats emits one `OZMA_JS_STATS` record with
  `native_calls=34` (`fallback_calls=0`, `peak_scratch_bytes=144`, immediate
  npm-loader direct calls `0`) for both `--version` and `--help`; strace shows
  selector execve then two execves of the same embedded host binary and no
  external binary
- pinned payload SHA-256 values for all five files are reverified after all runs
  and work directories stay empty

## Limits

- This profile covers one pinned `@github/copilot@1.0.63` Linux x86-64
  payload and one process-wide POSIX path binding; it is not production
  enablement, release qualification, a claim about full compatibility or a
  memory advantage.
- Only the explicitly pinned `index.js`, `app.js`, `npm-loader.js`,
  `package.json` and `prebuilds/linux-x64/runtime.node` are qualified. Other
  optional native packages, platform assets, dynamic loader paths and future
  versions are unqualified and fall back; loader invocations with the optional
  native `@github/copilot-linux-x64` package present are explicitly refused.
- `npm-loader.js` is an alternate supported entry only on embedded Node >=24
  hosts without optional native packages; the direct `index.js` mode remains
  supported and does not require the loader.
- The existing preload adapts the process-wide built-in `path.basename` /
  `path.dirname` for importers in the experiment process, not individual JS
  call sites or per-entry call sites; function identity, reflection and stacks
  can differ.
- `OZMA_JS_APP` is diagnostic metadata only. The existing preload does not read
  it, so app-specific immediate-caller counts require a separate diagnostic
  preload/opt-in and are not claimed here; the graph records clean static
  import/call evidence for both analyzed entries.
- Loader `process.execPath` app-child preload drop is deliberate, documented
  behavior of the unchanged existing preload gate, not a failure or retry; it
  means loader-mode child work is not attributed to native dispatch.
- No live provider call, GitHub login, credential, account, prompt session,
  tool approval, publication or RC1 edit is part of this crate or its tests.
