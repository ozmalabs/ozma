# J11 diagnostic preload observer

Separate diagnostic-only preload under `conversation/attribution/`. It is
loaded **before** the existing dispatch preload with a second `--require`:

```sh
OZMA_JS_STATS=1 OZMA_JS_ATTRIBUTION=1 \
OZMA_JS_ENTRY=/canonical/path/to/index.js \
OZMA_JS_DISPATCH=posix-path-v1 \
OZMA_JS_ADDON=/canonical/path/to/libozma_dispatch.so \
  ../../host/target/release/ozma-js \
    --require "$PWD/observer.cjs" \
    --require ../../dispatch/preload.cjs \
    /canonical/path/to/index.js --help
```

Nothing outside this directory was edited. The existing dispatch preload,
host, pinned application package and sibling files were not changed.

## Files

- `observer.cjs` — diagnostic preload wrapping `node:util.getCallSites`.
- `tests/test_observer.py` — stdlib-only checks that re-exec themselves in a
  disposable `unshare -Urn` user/network namespace with loopback only,
  disposable HOME/work directories, no credentials and no ambient environment.
- `tests/fixtures/caller_accuracy/` — synthetic ESM fixture with `index.js`,
  sibling `app.js` and `helper.js` callers.
- `results/observer_report.json` — sanitized counts, hashes and checks from the
  latest run.

## Observer behavior

`observer.cjs` is inert unless all of these hold:

- the main thread is active;
- `OZMA_JS_STATS=1` and `OZMA_JS_ATTRIBUTION=1` are both set;
- `process.argv[1]` is an absolute path.

When active, it wraps `node:util.getCallSites` before `dispatch/preload.cjs`
captures it. Dispatch calls `getCallSites(2)` from each native path wrapper.
The observer calls the original function once with one extra frame
(`getCallSites(3)`), then drops only its own frame and returns the result:

- raw frames: `[observer wrapper, dispatch wrapper, immediate path caller]`
- returned frames: `[dispatch wrapper, immediate path caller]`

That preserves dispatch's frame numbering and its existing
`direct_entry_calls` behavior. There is no second `getCallSites` call and no
path/application call induced by the observer. A call is counted as a dispatch
probe only when the caller frame matches the non-observer `--require` preload
from `process.execArgv`; an unrelated caller is counted separately.

The immediate caller frame's `scriptName` is compared with fixed precomputed
target strings and reduced immediately to one integer counter:

- canonical entry whose basename is `index.js` (path or `file:` URL);
- sibling `app.js` (path or `file:` URL);
- other (helper/internal/eval/etc.);
- unknown (missing/empty `scriptName`).

No per-call stack, frame object, script name, argument or result path is
retained or printed. The only state kept per call is synthetic counters.

At normal exit, stderr receives one sanitized line per process:

```text
OZMA_JS_OBSERVER_STATS {"observed_get_call_sites_calls":31,"dispatch_probe_calls":31,"non_dispatch_get_call_sites_calls":0,"immediate_index_js_calls":14,"immediate_app_js_calls":7,"immediate_other_calls":10,"immediate_unknown_calls":0}
```

Field invariants:

- `observed_get_call_sites_calls = dispatch_probe_calls + non_dispatch_get_call_sites_calls`
- `dispatch_probe_calls = immediate_index_js_calls + immediate_app_js_calls + immediate_other_calls + immediate_unknown_calls`
- `dispatch_probe_calls = native_calls` in the paired dispatch stats line (when attribution and stats are on)
- `immediate_index_js_calls = direct_entry_calls` in the paired dispatch stats line

Because the line is written at normal exit, applications that launch another
`ozma-js` process with the same preloads produce multiple lines. In the 1.0.63
`--version`/`--help` runs below, two processes each emitted one line:

- launch parent: 8 calls (`index.js` 7, `app.js` 0, other 1);
- launched child: 23 calls (`index.js` 7, `app.js` 7, other 9);
- aggregate: 31 calls (`index.js` 14, `app.js` 7, other 10).

The synthetic prompt run used one process and emitted one line.

## Test run

```sh
cd /applications/data/projects/ozma/scripts/intent_pilot/js_runner/conversation/attribution
PYTHONDONTWRITEBYTECODE=1 python3 tests/test_observer.py
```

The runner checks the pinned package version/commit/hashes, runs under
`unshare -Urn` with loopback up and external connections denied, uses only
disposable homes/workdirs and cleans them, and writes
`results/observer_report.json`.

### Synthetic caller accuracy fixture

Stages: 2 direct `index.js` calls, 2 immediate `app.js` calls, 2 immediate
`helper.js` calls. Dispatch recorded `native_calls=6`, `fallback_calls=0`,
`direct_entry_calls=2` (`direct_basename_calls=1`,
`direct_dirname_calls=1`). The observer recorded:

| Counter | Value |
|---|---:|
| `observed_get_call_sites_calls` | 6 |
| `dispatch_probe_calls` | 6 |
| `non_dispatch_get_call_sites_calls` | 0 |
| `immediate_index_js_calls` | 2 |
| `immediate_app_js_calls` | 2 |
| `immediate_other_calls` | 2 |
| `immediate_unknown_calls` | 0 |

`index.js` matched dispatch's `direct_entry_calls`; dispatch stats were
identical with and without the observer; stdout/stderr after removing stats
lines matched the baseline. Runs without `OZMA_JS_STATS`/`OZMA_JS_ATTRIBUTION`,
with stats only, and with attribution only emitted no observer line and left
behavior unchanged.

### Pinned `@github/copilot` 1.0.63 (`--version` and `--help`)

Verified package `1.0.63`, commit `c440c72e8c`, and pinned hashes for
`index.js`, `app.js`, `npm-loader.js` before and after; all unchanged. Both
`--version` and `--help` produced identical stdout to baseline, exit status 0,
and no stderr remainder after removing the two stats lines. Aggregate observer
counts for each command:

| Counter | `--version` | `--help` |
|---|---:|---:|
| `observed_get_call_sites_calls` | 31 | 31 |
| `dispatch_probe_calls` | 31 | 31 |
| `non_dispatch_get_call_sites_calls` | 0 | 0 |
| `immediate_index_js_calls` | 14 | 14 |
| `immediate_app_js_calls` | 7 | 7 |
| `immediate_other_calls` | 10 | 10 |
| `immediate_unknown_calls` | 0 | 0 |
| dispatch `native_calls` | 31 | 31 |
| dispatch `direct_entry_calls` | 14 | 14 |

This separates the immediate callers that dispatch's `direct_entry_calls`
lumps into just index.js direct hits: immediate calls from `app.js` (7) and
other callers (10) are now visible as sanitized counts.

### Synthetic local provider prompt

Ran the real pinned `index.js` in noninteractive `-p "Reply OK"` mode with
`--disable-builtin-mcps --no-auto-update --model claude-sonnet-4.6`, a local
loopback Anthropic Messages-format server, `COPILOT_PROVIDER_BASE_URL` on an
ephemeral `127.0.0.1` port, `COPILOT_PROVIDER_TYPE=anthropic`, offline mode and
loopback-closed proxies. One process, one `POST /v1/messages`, no auth headers,
no `/login`, exit 0, reply `OK` seen. Observer/dispatch aggregate:

- `observed_get_call_sites_calls=44`, `dispatch_probe_calls=44`,
  `non_dispatch_get_call_sites_calls=0`;
- `immediate_index_js_calls=17`, `immediate_app_js_calls=18`,
  `immediate_other_calls=9`, `immediate_unknown_calls=0`;
- dispatch `native_calls=44`, `fallback_calls=0`, `direct_entry_calls=17`
  (`direct_basename_calls=16`, `direct_dirname_calls=1`),
  `peak_scratch_bytes=188`.

Process proof while waiting on the model server: one process, executable and
hash are `ozma-js`, `libnode` mapped, no native Copilot mappings; workdir
unchanged and no trusted folder persisted. No GitHub/provider credentials or
ambient environment were passed.

## Limitations

- Diagnostic only. It samples only when dispatch attribution already calls
  `getCallSites`; it cannot attribute calls when attribution is off or when a
  different implementation does not call `getCallSites`.
- Classification is exact-match against the configured entry `index.js` and
  its sibling `app.js` (path or `file:` URL). Everything else is `other`;
  missing/empty script names are `unknown`. It does not distinguish helper
  names or internal modules.
- The wrapper handles frame counts 1..199 by requesting one extra frame. The
  maximum 200 and invalid argument signatures delegate to the original without
  shifting; dispatch only calls with 2.
- Stats emit only on normal process exit; fatal signals/aborts may not emit.
  Multiple processes produce multiple lines and must be summed for aggregate
  counts.
- This is one Linux x86-64 sample against pinned 1.0.63 with synthetic local
  input; it does not establish update compatibility, performance, memory
  benefit, real provider behavior, or production sandboxing.
