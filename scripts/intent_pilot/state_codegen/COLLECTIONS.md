# N1–N10: collection workers and mixed execution

## What the compiler recognizes

The [Rust analysis](src/collection.rs) follows the Ozagia syntax and binding
edges for a keyed `Map`, a nested record and a variable-length integer array.
It matches update and delete effects, the callback receivers and captured event
slots, the predicate, primary sort direction, deterministic id tie-break,
slice and projected fields. It emits a driver using two independently compiled
[store](collection_runtime/kernel_store.rs) and [view](collection_runtime/kernel_view.rs)
libraries. The view fuses filtering, ordering, limiting and projection.
This is a reviewed operation family. Arbitrary JS callbacks, other collection
layouts and general framework discovery remain outside its scope.

`--collection` uses this bounded protocol: `[0,id,score,tags]` upserts,
`[1,id]` deletes, and `[2,threshold,tag,limit]` queries. The worker checks
integer types, id 0–1,000,000, scores and thresholds ±1,000,000, up to 16
tags in 0–1,000, limit 0–256, at most 4,096 live records, 512 bytes per
line and 65,536 events. Invalid events terminate the worker. Published events
cannot be replayed. The application graph supplies the field paths and scale;
the adapter supplies these bounds and the event schema.

## Execution and reuse

[Fresh trials](collections/report.json) use all six orders twice, 3,072
events per session including 512 queries. [Warm trials](collections/warm.json)
retain state over one warmup and 12 timed sessions, using 64-event pipe blocks.
Each cell gives median Node 20.5.1 / Bun 1.5.0 / generated Rust milliseconds.

| Application | Fresh | Warm |
|---|---:|---:|
| Queue | 62.745 / 48.228 / 11.135 | 32.152 / 31.797 / 11.932 |
| Products | 63.565 / 49.305 / 11.339 | 31.962 / 31.213 / 11.586 |

All three implementations matched on the main, additional and boundary
streams. Ten graph edits failed recognition, six invalid input streams aborted,
and a changed multiplier reused both libraries. The [esbuild trials](collections/variants.json)
minified whitespace and identifiers, reused all artifacts, and tested both
update at capacity and rejection of a new key beyond capacity. A changed
predicate ran via the JS engines before native dispatch.

Queue acquisition took 62 ms plus 2,938 ms to compile cold. Products took
62 ms plus 607 ms to compile main with both libraries reused. Builder-only
hits took 54–55 ms. These are individual timings. Ignoring qualification and
deployment, the measured fresh savings over Bun would recover acquisition
after about 81 queue or 18 product sessions. Invoke the builder off the hot path.

[Aggregate PSS](collections/memory.json) sampled both distinct applications
live after complete streams. Median sums across three trials were 61,046 KiB
Node, 53,772 KiB Bun and 1,246 KiB native. The libraries are statically linked;
the measurements establish worker footprints, not shared code-page savings.

## Selection and fallback

The [resident catalog](src/bin/catalog.rs) is an in-memory Rust JSONL process.
It indexes content plus transitive dependency identities. Seven snapshots
from the arithmetic, reducer and collection trials produced 14 unique entries.
Changing the driver invalidated only main. A simulated view change invalidated
the view and main while preserving the other app. A cyclic update was rejected
atomically. The index is exercised separately from the on-disk compiler cache.

The [common gate](src/bin/place.rs) accepts a package directory and independent
manifest SHA-256. It checks source, executable, domain, exact input trace and
output pins. It stages the verified executable and dispatches the appropriate
protocol. A JS selection is executed by the experiment adapter. The existing
Ocelot production and resident defaults are untouched. [Placement trials](collections/acquisition.json)
used local unsigned manifests and measured costs; cold costs are modeled from
earlier builds. For all three protocols Bun won with a single cold session,
native won with a cached binary or 1,000-session amortization, and high bridge
costs or executable drift selected JS. The standalone gate declines retained
hosts; `--compare-ui` separately ranks full measured retained paths offline.
These trials do not authorize arbitrary input or install a production router.

## Mixed UI

[Retained queue host](collections/mixed.json): JS owns formatting, display and
callback handling. Median wall milliseconds from six runs, including startup:

| Host | JS only | One crossing per event | 64-event batches |
|---|---:|---:|---:|
| Node | 109.193 | 191.930 | 104.022 |
| Bun | 68.641 | 120.981 | 51.392 |

Batching reduced 3,072 request/reply crossings to 48 at the same 182,884
payload bytes. The host checked display and callback hashes, missing-worker
and post-dispatch failures. PSS after 2,048 events across three simultaneous
sessions (JS only / batched including children) was 87,100 / 91,948 KiB for
Node and 99,433 / 94,212 KiB for Bun. Memory savings depend on host retention.

[Browser trials](collections/browser.json) rendered 512 lists and checked all
3,072 callbacks per configuration in each browser. Times are single samples
in ms including Playwright transport and trace collection, excluding browser
launch. Fresh browsers isolate trials after a Chromium headless-shell crash
when reusing contexts. Each mode produced the same DOM and callback digest.

| Browser / app | Local | Structured 16 | Structured 64 | Packed JSONL 64 |
|---|---:|---:|---:|---:|
| Chromium queue | 91 | 501 | 397 | 132 |
| Chromium products | 99 | 548 | 425 | 132 |
| Firefox queue | 110 | 868 | 637 | 299 |
| Firefox products | 105 | 833 | 603 | 274 |

Local JS was fastest in every browser trial. Packing reduces transfer overhead;
these measurements cannot predict a native browser integration's performance.

## Reproduce

Prepare [M-series](SHARED.md) and [direct worker](DIRECT.md) local artifacts
including `resident_direct.py` and `compare_hosts.py`. From the workspace root:

```sh
S=ozma/scripts/intent_pilot/state_codegen
PY=ozagia/.venv/bin/python
BUN=$(command -v bun)
python3 "$S/collection_check.py" --python "$PY" --bun "$BUN"
python3 "$S/collection_variants.py" --python "$PY" --bun "$BUN"
python3 "$S/collection_memory.py" --bun "$BUN"
python3 "$S/collection_browser.py"
python3 "$S/mixed/run.py" --worker "$S/build/collections/queue/worker" --source "$S/apps/queue.js" --input "$S/build/collections/queue/events.jsonl" --bun "$BUN" --output "$S/collections/mixed.json" --repeats 6 --sample-after 2048
python3 "$S/acquisition.py" --bun "$BUN"
```
