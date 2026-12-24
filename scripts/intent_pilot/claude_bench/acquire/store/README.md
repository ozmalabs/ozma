# pack-store — persistent checksum packs and resident JSONL catalog

`acquire/store/` is a self-contained Rust offline CLI used by the Claude Code
acquisition experiment. It pins individual reusable entry packs, verifies the
current source closure and cached artifact on every hit, and uses atomic
catalog replacement so a changed leaf invalidates exactly the closures that
contain it. No upstream mod file is edited.

## Build and test

```sh
cd ozma/scripts/intent_pilot/claude_bench/acquire/store
cargo test --offline
cargo build --release --locked --offline
# binary: target/release/pack-store
```

The crate is intentionally offline (`serde`, `serde_json`, `sha2` only) and
has a committed `Cargo.lock`. Integration tests spawn the real release/debug
binary with piped JSON lines.

## Interface

```text
pack-store CACHE
```

`CACHE` is created if absent and canonicalized, so every returned artifact path
is absolute. The process is a resident JSON-lines server: it reads one JSON
object per stdin line, writes exactly one compact JSON line per request, and
flushes after every line. EOF exits successfully; blank lines are ignored.

Install:

```json
{"op":"install","app":"diff","root":"/absolute/work","entry":"mods/diff/hooks/register.ts","files":["mods/diff/hooks/register.ts","mods/diff/hooks/leaf.ts"],"artifact":"/absolute/tmp/entry.js","recipe":"opaque string"}
```

Lookup (same request without `artifact`):

```json
{"op":"lookup","app":"diff","root":"/absolute/work","entry":"mods/diff/hooks/register.ts","files":["mods/diff/hooks/register.ts","mods/diff/hooks/leaf.ts"],"recipe":"opaque string"}
```

Responses are one flushed line. A hit:

```json
{"ok":true,"hit":true,"path":"/absolute/cache/packs/<artifact-sha256>","sha256":"...","bytes":123,"key":"...","app":"diff","entry":"mods/diff/hooks/register.ts","files":2,"verified":true}
```

A miss still succeeds as a protocol operation:

```json
{"ok":true,"hit":false,"path":null,"reason":"artifact_drift"}
```

Miss reasons include `input_unavailable` (missing input/root), `no_pack`
(closure or recipe not installed), `catalog_mismatch` and `artifact_drift`
(cached bytes missing or checksum mismatch). Malformed requests return
`{"ok":false,"hit":false,"error":"..."}` without changing the store.

`install` verifies the current inputs and supplied artifact, writes the pack
if needed, and returns its cached path. `hit` is `true` only when the exact
pack was already pinned and verified (reuse); a newly pinned or repaired pack
returns `hit:false` with `installed:true` and the verified `path`. This lets a
cold installer read the path while a warm installer observes reuse.

## Store layout and persistence

```text
CACHE/
  packs/<artifact-sha256>   immutable content-addressed artifact bytes
  catalog.jsonl             one JSON record per line, sorted by key
  .catalog.lock             short-lived cross-process mutation lock
```

Each catalog record pins `schema`, `key`, `app`, `entry`, opaque `recipe`,
sorted `files` (`path`, `sha256`, `bytes`) and `artifact_sha256` /
`artifact_bytes`. `key` is SHA-256 over the canonical descriptor (app, entry,
recipe, sorted file pins); the root path is deliberately excluded so the same
snapshot at another root reuses the same pack. The entry is always included in
the closure even if omitted from `files`.

The catalog is resident in memory and refreshed when its on-disk inode or
fingerprint changes. Mutations are serialized with `.catalog.lock`, write packs
via temp-file + fsync + rename, then atomically replace `catalog.jsonl` via
temp-file + fsync + rename. Malformed catalog lines are ignored on load and
rewritten out on the next mutation; they can never produce a false hit.

## Verification and invalidation

- **Current inputs**: every lookup re-reads and SHA-256 hashes every file in
  the closure under the current `root`, including the entry. Missing files,
  path traversal, symlink escape and changed leaf bytes fail closed.
- **Current artifact**: every lookup re-reads the cached pack and verifies
  both its byte length and SHA-256 before returning `hit:true`. Corrupted or
  deleted cached bytes miss with `artifact_drift`; reinstalling a verified
  artifact repairs the content-addressed pack.
- **Closure / DAG invalidation**: each pack records its complete closure, so a
  changed leaf invalidates every pack whose closure contains that path (for
  example, a shared type declaration invalidates all dependent apps) and
  leaves independent apps hitting. No partial absorption is possible because
  the descriptor key changes with the leaf hash.
- **Atomic transitive updates**: old packs and records are never deleted or
  overwritten in place. Installing a new snapshot atomically adds a new pack
  and catalog record; an older snapshot at another root still hits its original
  pinned artifact. Packs shared by identical artifact bytes are stored once.
- **Snapshot reuse and concurrent apps**: the root path is not part of the
  key, so an identical source tree at a different root hits. Multiple resident
  processes sharing a cache serialize catalog updates with the lock and reload
  each other's records without losing packs.

## Incremental vs whole measurement

`bench.py` copies the real pinned Claude Code checkout
`/tmp/opencode/claude-code-bench/mods` into a disposable directory (upstream
remains clean), pins four real app closures (`diff`, `easel`, `agents-md`,
`telemetry`), and derives deterministic artifact manifests from the real file
checksums so the measurement isolates store verification/invalidation from
esbuild. Each app closure includes its `hooks/` tree and shared
`mods/types/claude-code.d.ts`. It toggles the real diff leaf
`mods/diff/hooks/views/layout/cell-width/first-wide-point/first-wide-point.ts`.

```sh
python3 bench.py --repeats 3
# writes evidence/benchmark.json
```

Recorded result (`evidence/benchmark.json`, 3 repeats, medians, Linux x86-64):

| Measurement | Median |
|---|---:|
| Cold install all 4 apps (fresh cache) | 148.149 ms |
| Restart process, verify all 4 lookups | 69.971 ms |
| Warm resident, verify all 4 lookups | 63.102 ms |
| Snapshot reuse at another root, all 4 lookups | 66.325 ms |
| After one diff leaf change: all 4 lookups + install diff only | 102.109 ms |
| After one diff leaf change: one-pack diff lookup + install only | 46.693 ms |
| Whole reacquisition after leaf change (fresh cache, all 4 apps) | 133.263 ms |

Relative to whole reacquisition, incremental one-pack acquisition is 0.3504×
(64.96% less wall time) and verifying all closures plus installing only the
affected pack is 0.7662× (23.38% less). Invalidation checks in the same report
confirm the changed diff leaf affects only `diff`, while a changed shared
`mods/types/claude-code.d.ts` affects all four apps, the old pinned diff pack
is still reusable at the unchanged root, and the other root's snapshot reuses
packs. Source revision was `c0b4966359f4063b7c3fbf190e8fa3aa31c10c60`, and
the upstream checkout was clean before and after the run.

The manifest artifacts measure pack-store work (input hashing, artifact
verification, catalog/pack persistence and selective invalidation), not
esbuild or Claude test execution. The store never runs the builder or upstream
tests; callers verify the artifact content semantics before installing it.
