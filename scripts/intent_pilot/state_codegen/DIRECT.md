# L1–L5: direct execution of the bounded reducer

The measurements here describe the original L build. [M1](SHARED.md) has
since replaced the whole-module digest with reviewed region checks, and M6
adds explicit local placement of the qualified L artifact.

The [local report](direct/report.json) compares eight rotated runs per arm
and three Linux proportional set size samples per arm. Time includes process
startup, JSONL I/O and exit. PSS is sampled just before shutdown.

| Worker | Saved ms / KiB | Fresh seed 40009 ms / KiB |
|---|---:|---:|
| Node.js | 40.501 / 43,967 | 33.475 / 43,700 |
| K typed generator | 8.111 / 521 | 5.044 / 486 |
| Hand-written Rust | 4.174 / 550 | 2.959 / 582 |
| Direct generator | 3.582 / 466 | 2.558 / 470 |

The direct worker finished ahead of the manual worker in all eight paired
runs on each stream. This comparison applies to this machine and reducer.
The direct code exploits tighter assumptions than the general value runtime.

## Scope and lowering

`--direct` first requires the K inference checks. It also checks a reviewed
digest of ordered syntax, field roles, tokens and lexical bindings. Source
offsets, checksum BigInt literals and error-code arguments are excluded from
that digest. The [Rust lowering](src/direct.rs) reads those parameters from
the graph, follows the reducer branches and ordered reply pairs, and emits
[the worker](direct/main.rs). The typed state layout, sorted traversal,
ASCII key predicate, checksum recurrence and framing are specialized templates
for that shape. Changes outside the accepted family fail generation. Existing
generic and K generators remain separately selectable controls.

The decoder borrows canonical strings, checks exact integer tokens and writes
into a reusable output buffer. Keys may be written without escaping only after
the ASCII check. The supported input domain remains the bounded worker stream;
arbitrary JavaScript number rounding, lone surrogates and general JS object
semantics are outside this experiment. This binary has no resident execution
grant. The browser and production dispatcher paths are unchanged.

The four arms matched all 12 prior traces (12,773 lines each). A further 29
invalid inputs were compared with Node alone. Five altered graphs were
rejected. Changed multiplier and error-code graphs matched their own Node
output. The harness checks byte, frame and line-count aborts separately.

## Reuse

The [builder](src/bin/functions.rs) compiles two independent libraries,
[key validation](direct/kernel_key.rs) and [checksum](direct/kernel_checksum.rs),
and links the dependent application. The remaining reducer functions are
compiled together. Use a trusted local cache and trusted generated sources.
The single cold trial took 3,111 ms, reuse 52 ms and restoration 53 ms.
A multiplier edit rebuilt the checksum and main in 553 ms; an error-code edit
rebuilt only main in 498 ms. Damaging the executable rebuilt main. Damaging
the key library rebuilt that library and main. Both repaired outputs matched.

`--persistent` is an explicit offline worker option. Each shutdown drops the
entire application state, then emits the next ready frame unless the 64-session
limit was reached. EOF exits. An over-budget stream terminates the process.
The [session harness](persistence.py) compares nine fresh and nine persistent
samples per stream with the same asynchronous Python reader. It checks the
next ready frame, empty snapshots, missing keys and sequence restart. This
harness includes reader overhead, so compare times within this table only.

| Stream | Fresh process | Persistent through next ready |
|---|---:|---:|
| Saved | 4.819 ms | 4.194 ms |
| Seed 40009 | 3.348 ms | 2.535 ms |

Idle PSS was 426 KiB fresh and 450 KiB persistent. The worker retained the
same sampled idle PSS before and after the measured workloads. This short
experiment does not establish long-term memory behavior.

## Reproduction

Prepare the [manual worker](../node_pilot/README.md), the Ozagia environment
and the offline Cargo dependencies (`serde`, `serde_json` with `raw_value`,
and the generator dependencies). From the workspace root:

```sh
S=ozma/scripts/intent_pilot/state_codegen
python3 "$S/direct.py" --python ozagia/.venv/bin/python
"$S/target/release/functions" "$S/build/direct/base" "$S/build/direct/cache"
```

The second command reports the local executable path and verified cache hits.
