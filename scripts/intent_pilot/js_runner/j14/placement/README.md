# J14: one owned placement

`reply.js` is the entire JS operation: two primitive integer numbers, turn
0–9999 and lines 0–1000 inclusive. Signed zero formats as zero. Wrong types or
arity throw TypeError; other out-of-domain numbers throw RangeError. The
formatter emits the fenced TypeScript records and four-digit ENDREPLY marker
from J13. Only this fixture participates. No application loading, instrumentation,
runtime default changes, or performance claims.

From this directory, with the Ozagia venv Python, the J13 direct sources and
the reviewed Linux x86-64 engine pair available:

```sh
PY=/path/to/ozagia/.venv/bin/python
ENGINE=/path/to/ozma-js
NODE=/path/to/libnode.so.137
"$PY" run.py "$ENGINE" "$NODE" > /tmp/default.json
"$PY" run.py "$ENGINE" "$NODE" --native > /tmp/placed.json
cmp evidence.json /tmp/placed.json
```

The offline build uses rustc 1.100.1 (20ddd0171), compiling unchanged
`j13/direct/src/lib.rs` and `copy_control/addon/src/lib.rs` in a disposable
directory with relative paths for repeatability. No existing addon is used.
The Rust selector pins this specific build, both engine hashes, the Node/V8
and module/API versions, source SHA-256 and a reviewed Ozagia syntax projection.
The projection records declaration, parameters, ordered statements, calls,
assignment and template expressions. It intentionally misses literal changes;
the source pin covers them. Rust checks each argument's IEEE-754 bits and
arity before selecting a call. Non-numbers get a sentinel without coercion.
Only `--native` plus an affirmative decision reaches `process.dlopen` and
J13 `reply`; `napi_create_string_latin1` copies into V8. Every refusal runs the
same compiled JS with the captured arguments. A refused positive probe runs
JS then fails the certification command. Build, transport or loader failures
are harness errors. No exception after dispatch triggers a replay.

## Snapshot and trust boundary

* One valid UTF-8 source snapshot feeds Ozagia, JSON transport, hashing and JS
  compilation. The launcher replaces its temporary source file and the addon
  file after snapshotting. Neither path is reopened for placement.
* Engine, libnode and addon snapshots use sealed memfds. The executable runs
  by fd and hashes via `/proc/self/exe`. A private library directory resolves
  the engine's libnode dependency to its inherited fd; the harness verifies
  its executable mapping (Linux memfd device 00:01 and inode). The exact
  hashed addon fd feeds `dlopen`. The suite checks mapping absence before
  acceptance and presence after dispatch. Requires executable memfds and procfs.
* Trust the launcher, Ozagia, Rust compiler and selector, JS harness, OS,
  loader, system dependencies, private temporary directory, process and stock
  intrinsics. The engine must already be trusted to execute the harness; its
  identity gates placement, not startup. Source is owned, executable JS even
  on refusal. No hostile code, descriptor manipulation or concurrent writers
  inside this boundary. Graph facts and digests are supplied by trusted code;
  this is neither a sandbox nor independent attestation.

## Evidence

`evidence.json` records the opt-in run. `hashes[i]` is the SHA-256 of the
UTF-8 output for turn i, 1000 lines, i=0…649. All 650 distinct results and 60
boundary cases matched JS by strict equality. The default run produced the
same hashes with no addon load. The opt-in report reproduced byte-for-byte
from a fresh source-only copy. Negative tests cover opt-out, edited literal,
changed arithmetic, missing graph, simulated engine/library/ABI/addon identity
mismatches and 31 unsupported calls including a coercion trap. Stats cover
710 calls before the fault test. A test wrapper throws after one further real
copy; the original error escapes and the counter advances exactly once.
The compiled JS invocation count must stay unchanged across the fault, even
if a replay would return normally and the original exception were rethrown.
