# browser_generated — browser computation substitution (J9)

Separate browser-side substitution experiment using the existing
`generated_pilot` adapter and Rust generator on an additional authored pure
safe-integer JS function:

```js
// js/window_remaining.js
function windowRemaining(offset, count, total) {
  return total - (offset + count);
}
```

The browser host renders a list-window output and appends callback log entries
for a deterministic sequence of 14 `(offset, count, total)` operations. The
same page is exercised in offline Firefox and Chromium Playwright contexts in
five modes, and the full DOM + callback trace is compared.

## Files

| Path | Purpose |
| --- | --- |
| `js/window_remaining.js` | Authored pure safe-integer list-window bound kernel |
| `js/window_changed.js` | Changed-operation control (`total - (offset - count)`) |
| `js/host.js` | Browser host: DOM output, callback emission, delegation switch, native call and local fallback |
| `browser_harness.py` | Playwright I/O harness for Firefox/Chromium, exposing `ozmaNativeCompute` and piping requests to the compiled Rust runner |
| `run_browser_pilot.py` | Runs existing adapter/generator, `rustc`, browser harness, comparisons and result writing |
| `results/graph.json` | Aperture graph for `window_remaining.js` |
| `results/window_remaining.rs` | Generated checked Rust compiled to `build/window_remaining_runner` |
| `results/changed_graph.json` | Aperture graph for the changed-operation control |
| `results/window_changed.rs` | Generated checked Rust compiled to `build/window_changed_runner` |
| `results/generation.json` | Adapter/generator summaries and source/graph/Rust hashes |
| `results/inputs.json` | Deterministic operation inputs |
| `results/browser_traces.json` | Full per-engine per-mode DOM/callback traces and diagnostics |
| `results/results.json` | Aggregate checks, controls and engine versions |

`build/` contains the compiled runners and temporary inputs and is ignored.
No file outside `browser_generated/` is read for writing or modified by this
pilot.

## Run

From this directory:

```sh
python3 run_browser_pilot.py
```

Prerequisites already present in the workspace:

- `ozagia/.venv/bin/python` for the mechanical `aperture_input` adapter
  (`generated_pilot/adapter.py` is used unchanged);
- existing generator binary `generated_pilot/target/release/generated_pilot`
  (built by `python3 ../generated_pilot/run_pilot.py` if missing);
- `rustc` and `/usr/bin/python3` with Playwright browsers.

`run_browser_pilot.py` performs only I/O, process orchestration and trace
comparisons. All arithmetic happens in browser JS or in the rustc-compiled
Rust executable. `browser_harness.py` exposes a Playwright binding that accepts
raw integer arguments, runs the native executable through stdio, and returns
its integer stdout. It does not calculate results in Python.

## Scenarios per browser

1. **`baseline`** — original Firefox/Chromium page using local
   `windowRemaining` JS. No binding is exposed.
2. **`delegated`** — host calls `window.ozmaNativeCompute` for the pure region;
   the binding invokes the generated Rust runner. All 14 operations must use
   native, with zero fallback/local calls, and the DOM/callback trace must
   equal baseline.
3. **`disabled`** — binding is exposed but the host feature switch is off. The
   host must make zero binding calls, compute locally for all 14 operations,
   and match baseline with one callback per operation.
4. **`failure_fallback`** — binding throws for operations `2, 5, 8, 11`; the
   host catches the rejection and computes those operations locally. Expected
   diagnostics: 14 binding attempts, 10 native successes, 4 fallbacks, 0 local
   non-delegated calls, 14 callbacks (no duplicates; the failed attempt emits
   nothing before fallback). Trace must equal baseline.
5. **`changed_operation`** — host computes through the binding backed by
   `window_changed_runner` built from the changed JS operation. The trace must
   differ from baseline, proving the comparison is sensitive to native
   operation changes.

Trace equality includes the rendered output text/value attribute and the
ordered callback `<li>` items (`text`, `seq`, `op`, `value`), plus the callback
records `{seq, op, value}`. Diagnostic fields such as binding attempts and
source selection are reported separately and are not part of the trace.

## Recorded results (`results/results.json`)

- Engines: Firefox `146.0.1`, Chromium `145.0.7632.6` (Playwright headless,
  all page requests aborted), Rust `rustc 1.100.1 (20ddd0171 2026-11-25)`.
- Authored kernel `js/window_remaining.js` SHA-256
  `c72f311aba59f9d9395423fd1196363ade5b7fb92c658320793f8d05f69f38d0`.
  Graph SHA-256
  `096cb634b83240af2e22983aaa256b42ade1b53968b6684c72b0ec69e3cfce75`.
  Generated Rust 1,690 bytes, SHA-256
  `d9ff413fc1d85bfed383acdf4faf9c3499efc7f3ffef5e78f1c5d5ad4adac879`;
  stats: 3 params, 6 expression nodes, 1 add, 1 sub, max depth 3.
- Changed control stats: 3 params, 6 expression nodes, 0 add, 2 sub; generated
  Rust SHA-256 in `results/generation.json`.
- Both browsers:
  - baseline captured 14 operations / 14 callbacks in order;
  - delegated native matched baseline exactly for all 14 operations;
  - disabled fallback matched baseline with 0 binding calls and 14 local calls;
  - failure fallback matched baseline with 10 native + 4 fallback results and
    14 callbacks (no duplicate callback);
  - changed-operation native control differed from baseline in 38 trace fields
    including 12 callback values (operation `5,0,5` is intentionally invariant).
- Cross-browser traces agree for every scenario.
- There are no extra generated source changes outside `browser_generated/`.
