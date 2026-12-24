# H1–H8: resident selection and graph-derived arithmetic

[M6](state_codegen/SHARED.md#persistent-placement-for-the-l-reducer) adds
explicit persistent selection for the L worker, with reset checks and bounded
child reuse. The older experiments below retain their fresh-worker semantics.

The [K-series resident experiment](state_codegen/SPECIALIZATION.md) adds an
optional generated implementation. Startup configuration supplies the package
directory and reviewed manifest digest. Each request rechecks the package,
the enabled/retained flags, the input domain and the placement cost. The host
stages verified bytes and spawns one worker per native session. The measurements
below continue to describe the default hand-written worker.

## Measured local sessions

The [resident report](results/resident.json) records 12 balanced comparisons
per stream. Each sample includes a fresh worker, input delivery, completion,
output collection and comparison. The Rust dispatcher remains alive, but the
worker and application state do not. Direct Node uses a subprocess pipe;
the dispatcher uses JSON lines and stages worker streams in temporary files.

| Stream | Direct Node | Warm native dispatch | Disabled, routed to Node |
|---|---:|---:|---:|
| Saved stream, 2,001 lines | 40.79 ms | 16.00 ms | 42.76 ms |
| New stream, 901 lines | 33.33 ms | 12.98 ms | 33.69 ms |

The native path won all 24 paired comparisons. The empty-cache first session
took **130.06 ms**; restarting with persisted projections and no Python
extractor available took **20.41 ms**. Both are single observations on the
saved input. Idle dispatcher PSS after the run was 1,941 KiB. Worker memory,
temporary file storage and the cold Python extractor are outside that sample.
The older [one-shot result](SELECTION.md) uses a different harness. These
numbers do not isolate caching from build profile or transport changes.

## How the decision works

1. Recheck the trusted local catalog and source hashes on each enabled request.
   The private, atomically written cache binds the executable, adapter,
   catalog (including the declared extractor), source digests and dependency
   edges. A worker edit invalidates the worker; a reducer edit invalidates both.
   Only dirty regions go to Ozagia. The Rust host compares cached projections
   to the approved imports and reducer view digest, even on a restart.
   Updating the installed extractor requires updating the catalog identity.
2. Check native source and executable bytes. The saved workload retains its
   full response pin. Other streams must pass `bounded-stream/1`: compact
   ASCII JSONL, canonical fields, safe integers, sequential writes, at most
   32 live keys, 512 bytes per line, 4,096 lines and shutdown last. The host
   caps decoded streams at 128 KiB, stricter than the 1 MiB validator. Contract
   replies are checked for framing, successful status and startup/shutdown.
   [Ten new workloads](results/contracts.json) covered 9,010 lines, two more
   examples covered boundaries, and 30 invalid streams were rejected. This is
   differential evidence; the contract does not prove all possible results.
3. Partition by shared host and dependency links. Maximize predicted net
   microseconds (`calls × (JS − native − bridge)`), with positive time and
   nonnegative memory savings per selected group. A host releases memory only
   when all its components migrate. Skip regions above 20 live components.
   A synthetic 1,000-host case verified 1,000 independent selections. The
   actual dispatcher uses a single worker invocation and an inclusive reducer
   cost. It uses prior ready and workload medians for the saved stream; for
   unknown streams it uses startup alone. Bridge cost defaults to zero and is
   overridable. These estimates exclude cold extraction and dispatcher costs.
4. An explicit disable or retained Node host bypasses analysis. Unsupported
   inputs within the transport budget, unqualified artifacts, failed selection
   and native launch failure use Node. After launch, child errors abort the
   session without retry. Use only owned local fixtures. This is an unsigned
   catalog and a local CLI, with no network service or live process migration.

The [generation experiment](generated_pilot/README.md) compiles allowlisted
integer operations and parameter edges directly from Ozagia graphs. Two JS
programs ran in Node and Firefox and matched generated Rust in 4,421 cases.
The generated programs are separate from the hand-written stateful worker.

## Reproduce from the workspace root

Use the [Node setup](node_pilot/README.md) first. A different compiler or
build path can change the executable pin. Review any change independently;
the host will keep using Node until a build is qualified.

```bash
P=ozma/scripts/intent_pilot
H=ocelot/runners/component_host
cargo build --offline --release --manifest-path "$H/Cargo.toml"
cargo test --offline --release --manifest-path "$H/Cargo.toml"
python3 "$P/contract_probe.py" --validator "$H/target/release/component_contract" --seeds 201 302 405 508 610 711 812 913 1014 1115 --ops 900
python3 "$P/resident_check.py" --host "$H/target/release/component-host" --python ozagia/.venv/bin/python
python3 "$P/generated_pilot/run_pilot.py"
"$H/target/release/component-host" "$P" ozagia/.venv/bin/python /tmp/opencode/ozma-host-cache.json
```

The final command reads one JSON object per line and emits one decision with
an `output` string per session. For example:

```json
{"enabled":true,"retained":false,"input":"{\"op\":\"ready\"}\n{\"op\":\"shutdown\"}\n"}
```
