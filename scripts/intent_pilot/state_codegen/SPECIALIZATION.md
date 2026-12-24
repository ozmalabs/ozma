# K1–K10: typed generation and resident qualification

`specialized.py` uses the same graph as the [generic generator](README.md).
`--typed` selects the alternate lowering. The original mode remains available
for comparison. Both targets are scoped to the owned CommonJS reducer.

## Local results

All five modes matched Node byte for byte on [12 streams](specialized/qualification.json)
with 12,773 output lines per mode. The [report](specialized/report.json) records
these medians (process time in ms / sampled proportional set size in KiB):

| Configuration | Saved | Fresh (seed 40009) |
|---|---:|---:|
| Node | 39.151 / 45,287 | 31.632 / 45,755 |
| Generic generated Rust | 19.114 / 529 | 11.084 / 573 |
| Typed generated Rust | 8.002 / 489 | 5.150 / 529 |
| Hand-written Rust | 4.324 / 585 | 2.902 / 557 |
| Node forwarding to typed Rust | 32.159 / 39,589 | 28.216 / 40,007 |

Typed generation took 1.85× and 1.77× the hand-written time. Forwarding kept
most of Node's memory cost. PSS varies with shared pages and excludes the
separate dispatcher. Warm opt-in dispatch took 13.447 ms versus direct Node
40.895 ms for saved input, and 7.415 versus 32.085 ms for a different unseen
stream (seed 98133). The idle dispatcher measured 3,123–3,131 KiB.

[Build trials](specialized/build.json) took 2,962 ms cold, 55 ms unchanged,
493 ms for an application edit, 55 ms on restoration and 1,030 ms after a
runtime edit. These are individual wall times. Both corruption trials repaired
the damaged artifact. [Inference](specialized/inference.json) found two row
writes and two guarded increments. Ten changed graphs were rejected for typed
generation; the generic path reproduced the changed version step. Among 30
invalid resident inputs, 29 fell back to Node and one exceeded the byte budget.
A deliberately failing child aborted without replay.

## What changes

- Infer the stored row layout and increment sites from syntax, bindings and
  reducer constraints. Check both row fields at insertion, guard numeric
  increments and use a `BTreeMap<String, Row>` for the keyed table. The
  generator requires an immediate key sort after collection: callers cannot
  observe the difference between insertion and tree traversal order there.
  Row reference identity is unsupported.
- Emit immutable reply literals with static keys, borrowed map lookups and
  direct condition branches. Match the nested checksum recurrence by binding,
  operator and operand order. Walk UTF-16 units once and retain the graph's
  multiplier and mask. Nonmatching loops keep their generic operations.
  A separate counted-loop projection preserves the final induction variable
  and rechecks length before each iteration. It declines counter reassignment.
  The mutable state wrapper and some expression paths still use dynamic values.
- Compile the runtime as a Rust library and the application as a dependent
  binary. The cache records source, toolchain, lockfile and artifact checksums,
  and serializes builds with a file lock. Use a trusted local cache. Changes
  to one application function rebuild the application pack, not just that
  function. Compiling and linking remain outside the resident request path.

## Qualification protocol

Each build compares the nine earlier regression streams, a 1,201-line fresh
workload, a 32-key reverse insertion/deletion/reinsertion case, and a 4,096-line
read workload. The harness compares exact stdout across Node, hand-written
Rust, generic generation, typed generation and Node forwarding to the typed
worker. It also feeds the responses through the graph-derived trace checks.
For each benchmark stream, the five arms run in ten rotated orders, forward
and reverse. Elapsed samples cover process launch through exit. Linux PSS
samples include the forwarding child and are taken just before shutdown.
Separate resident timings include request transport and manifest verification.
None of the standalone execution timings include compilation or packaging.

The arithmetic controls change the checksum multiplier and replace the multiply
operation with addition. Each edited implementation must agree with its own
Node trace. Addition must bypass the fused multiply loop. The build checks also
edit a rejection code, restore the original source, change the runtime, and
damage one cached executable. The corruption trial uses a disposable cache.

## JIT qualification

The existing standalone x86-64 Linux Ocelot probe can check inclusive input
ranges and propagate bounds across integer expressions before compilation.
The [range experiment](../results/jit-ranges.json) passes eight checks and
rejects eight unsupported or unsafe requests. Enumerating 64 additional input
pairs for `(x-1)*(y+2)` confirmed the signed interval `[-20,15]`. An increment over the entire
safe-integer range fails at its upper endpoint. Restricting the upper bound
by one passes. Declared bounds require runtime argument checks. The existing
production `CompiledWhere` guard still declines the variable expressions.
The stateful worker uses ahead-of-time Rust compilation.

The probe also evaluates both existing browser list-window graphs at all 14
saved argument triples, using singleton intervals. These 28 checks cover the
original and changed arithmetic in the offline probe. Browser callback and DOM
ownership stay with the [existing browser host](../browser_generated/README.md).

## Reproduction

From the workspace root, prepare the [manual worker](../node_pilot/README.md)
and [isolated Ocelot build](../HOSTS.md) with `--with-index`. Use an offline
Cargo cache and the Linux tools from the earlier experiments.

```bash
P=ozma/scripts/intent_pilot
H=ocelot/runners/component_host
cargo build --offline --release --manifest-path "$H/Cargo.toml"
python3 "$P/state_codegen/specialized.py" --python ozagia/.venv/bin/python --host "$H/target/release/component-host"
ozagia/.venv/bin/python "$P/state_codegen/jit_check.py" --binary "$BUILD/target/debug/component_jit_probe" --ranges
```

`build/typed/package` contains the local executable and evidence. An operator
can provide `--candidate DIRECTORY MANIFEST_SHA256` after the resident host's
three normal arguments. The test supplies that pin locally. Never accept a
pin from the untrusted request stream. The manifest is unsigned and applies
only to the saved stream and the existing bounded-stream contract. The
default remains the hand-written worker. A changed executable or dependency,
unqualified input, expensive bridge, explicit disable or retained host sends
the request to Node before dispatch. Execution failures never replay input.

For a subsequent standalone rebuild, the persistent cache is separate from the
temporary directory used for corruption controls. The builder only accepts
trusted, generated Rust source. It reports the artifact location and the pack
identities; it does not qualify a changed artifact for resident use.

```bash
S=$P/state_codegen
"$S/target/release/subpacks" "$S/build/typed/typed.rs" "$S/build/typed/pack-cache"
```
