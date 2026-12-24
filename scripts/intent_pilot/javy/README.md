# Javy portability control

Use Node 20 and [Javy v9.1.0](https://github.com/bytecodealliance/javy/releases/tag/v9.1.0).
The test used the upstream `javy-x86_64-linux-v9.1.0.gz`, verified against
the release asset's published SHA-256 before extraction:
`a68b122d48eb3dfc1b801d4e14c39271fde3638243d3272d206e376ac9189e39`.
Run from `scripts/intent_pilot`:

```sh
(cd reducers && ./build.sh)
python3 javy/check.py --javy /path/to/javy
```

The same `reduce.js` processes one JSON document under Node directly and in
a statically linked Javy module hosted by Node WASI. No directory is preopened.
The host runs only this owned script. It is not a security boundary for untrusted
modules. The runtime uses Javy 9's `Javy.IO` stream interface.

[Local run](../results/javy.json): Node v20.5.1, Javy 9.1.0, 1,360,153 bytes
of static Wasm. Both paths matched both valid edit/delete/append cases and
rejected six variants (wrong tenant, sequence gap, stale revision on each
channel). Each sample starts a fresh process. Alternating invocation order,
median wall time across the eight inputs was 22.23 ms for Node and 67.26 ms
for Node hosting Javy. Includes process startup, module load, JSON and I/O;
excludes building the module. No resident-memory or warm reuse claim.

The [repeat](../results/javy-repeat.json) adds a separate correctness check:
Javy compiled the same JS used in the [three-way reducer test](../reducers/README.md)
and matched all 307 native output bytes. The repeat timings (22.11 and 70.43 ms)
still refer to the JSON workload only.

Keep JavaScript portability as an experimental option. This run gives no
reason to launch a new Javy host per interaction. Test a persistent instance
and account for shared runtime costs before deciding on a residual JS path.
