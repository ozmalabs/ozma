# One graph, different execution hosts

Follow-up: [G1–G7 worker selection](SELECTION.md) covers the receiver and
movement fixes, further compiler probes and automatic routing of the saved stream.

The same `window-state.js` region selects rows under Node.js and two browsers.
The host supplies the callback, delivery and rendering. A graph match nominates
the region for review. Its caller still owns the operation and its authority.

## Measured residency

Linux x86-64, six matched blocks, all permutations of the three arms. Positive
numbers are PSS saved relative to the JS arm, using the median paired delta.
The processes ran separately. No memory limit or physical 8 GB host was needed.

| Workload | JS alone | Rust alone | Savings replacing JS | Savings retaining JS |
|---|---:|---:|---:|---:|
| [Node pager protocol](results/residency.json) | 42.40 MiB | 0.56 MiB | 41.84 MiB | −1.50 MiB |
| [Graphical pager](results/graphical-residency.json) | 389.35 MiB | 1.39 MiB | 387.89 MiB | 4.08 MiB |

Node 20.5.1: 1,200 request/response pairs per arm per block checked against
an independent state oracle. PSS samples at commands 400, 800 and 1,200 count
the whole worker tree. Median warm pipe round trips: 15.83 µs Node, 8.38 µs
Rust and 27.96 µs Node forwarding to Rust. The retained arm costs more in five
of six blocks. The Node control uses a hand-written equivalent protocol for
this bounded input domain. It does not represent a production Node service.

Chrome 159 under Xvfb: one visible pager on page 2 of 5 versus a standalone
X11 Rust control. Retained arm: a blank Chrome tab plus the Rust window. Five
idle samples per arm after settling. Excludes Xvfb, Playwright, offline graph
construction and external graphics allocations. The full replacement measures
the cost of avoiding a browser process tree. It is **not** a per-component
budget. The retained deltas ranged from 1.08 to 6.07 MiB; independent launch
noise and the blank tab prevent a claim about actual savings in a live app.

## Node stream worker and transformation acquisition

The [resident worker](node_pilot/README.md) exercises updates, deletes,
snapshots and error responses over 2,000 synthetic inputs. Across [seven
pairs](node_pilot/results/measure.json), median workload time was 18.760 ms
in Node and 3.317 ms in Rust (5.66×). Median steady PSS fell from 44,473
to 555 KiB. These are two separately implemented workers; the Rust parser
has only been compared on the tested domain. No automatic translation occurred.

[Replay](results/node-check.json) compared all 2,002 stdout lines including
ready and shutdown. Source, compact and optimized JS agreed byte-for-byte with
Rust. The reducer graph matched itself but missed both esbuild variants;
the compact view differs even on string quote tokens. The worker wrapper
contains unsupported control flow. Four `<local>.value` reads triggered
spurious DOM hints on ordinary data. Treat these as heuristic diagnostics.

The [Ocelot transfer experiment](results/component-transfer.json) used Rust
`AntiUnifyWitness` and `Substitute` on synthetic ordered effects. Nine of 15
held-out examples matched exactly: category changes and suffix appends worked;
middle inserts and reordered pairs failed. Four negative controls each scored
0/15. This does not establish acquisition of JS rewrite rules.

## Callback and host boundaries

- [Ownership](results/ownership.json): two indirect list calls resolve to the
  same local arrow initializer. The pager parameter stays external. In the
  host graph the second factory argument binds to `show`, which calls
  `OzmaWindowState.select` then `OzmaMessageList.render`. This is lexical
  evidence with declared exports, not runtime proof against global mutation.
- [Composition](results/composition.json): nine commands including disabled
  boundaries drove the Rust pager. Its callback sequence was replayed through
  Node. Original and optimized state code agreed with Chromium and Firefox on
  visible IDs and callback history. A deliberately changed callback failed parity.
- [Graphical handoff](results/graphical-handoff.json): on a private Xvfb display
  native keys advanced the Firefox list before the JS pager was loaded. Disable
  restored page 2 without firing the callback. One fresh Enter selected page 3,
  showing rows 5 and 6. The widget is a [separate X11 window](results/graphical-pager.png),
  not an embedded DOM or Wayland control. Graphical accessibility parity is open.

## Reproduction

Use the [bundle setup](BUNDLES.md) and rebuild with `--with-index` to include
the latest Rust aperture binary. Run from the workspace root on Linux with
system X11, XTest, Xvfb, xwininfo, Node, psutil and Playwright available.

```bash
P=ozma/scripts/intent_pilot
BIN=ozagia/web/node_modules/.bin
TOOLS=(--esbuild "$BIN/esbuild" --rollup "$BIN/rollup")
python3 "$P/node_pilot/measure.py" --pairs 7 --seed 20261223 --ops 2000
ozagia/.venv/bin/python "$P/node_check.py" --binary "$BUILD/target/debug/component_aperture" --esbuild "$BIN/esbuild"
PYTHONPATH="$BUILD/py" python3 ocelot/scripts/component_transfer_probe.py
cargo build --offline --release --bin pager --manifest-path "$P/view/Cargo.toml"
python3 "$P/residency.py"
python3 "$P/composition_check.py" --chrome "$CHROME" --esbuild "$BIN/esbuild"
ozagia/.venv/bin/python "$P/ownership_check.py" --binary "$BUILD/target/debug/component_aperture" "${TOOLS[@]}"
cargo build --offline --release --features graphical --bin pager --manifest-path "$P/view/Cargo.toml"
python3 "$P/graphical_handoff.py"
xvfb-run -a python3 "$P/graphical_residency.py" --chrome "$CHROME"
```
