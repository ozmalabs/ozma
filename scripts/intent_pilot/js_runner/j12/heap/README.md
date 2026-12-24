# J12 live-terminal V8 heap attribution (synthetic loopback only)

Separate heap study under `js_runner/j12/heap/` only. No sibling source file,
pinned package file or engine binary was modified, and nothing was committed.
The existing `../../session/newer/pty_engine24.py` is imported read-only with
Python bytecode writing disabled; its SHA-256 was unchanged before and after
the run. No application source was copied.

Pinned immutable inputs used read-only:

| Input | SHA-256 |
| --- | --- |
| embedded Node24 `ozma-js` engine | `39fc8a2de280e91d00d836e330ab744b9b95f5ecbeac6464a69b75676b46ca8f` |
| Copilot 1.0.63 original loader | `75608f8c286d520a1bec7296bcfbf3e19bc65a65d4ee75744ef0fc28325e479b` |
| Copilot 1.0.63 original entry | `b2904b2bf518a96c1bd2222b1419fbee0214820534db430c8dac48849baa934d` |
| Copilot 1.0.63 original app payload | `4e546b0f9bd7fefaf70613fa6ab6fa970bef0690694a0e6d7a80791b8a0abc03` |
| owned opt-in heap hook | `11215a3f4a930e8c1d76d25748503e3c4a3eaed7f76e9511be242ba3102e0cc0` |

Package tree digest and all three file hashes were checked before and after
(`package.unchanged: true`); optional native platform packages were omitted.
The engine reports Node `v24.22.1` and the original launcher fell back to the
original entry. No credentials, GitHub token, provider key/bearer token, tool
grants, ambient environment or external network were used. Runtime isolation
was disposable loopback-only `unshare -Urn` (`interfaces: ["lo"]`, no default
route, external connect denied).

## What was measured

The real live terminal (original loader -> original entry -> original app) was
driven through a 40x120 PTY for 30 synthetic turns, 1,000 generated lines per
reply, against the deterministic synthetic loopback provider. Every turn
produced its expected visible marker (`30/30`), one provider request and one
server response (`30/30`), no extra requests and no compaction events. The
session closed cleanly through the terminal exit command (`exit 0`, no
signal). The work directory stayed empty and folder confirmation was
session-only.

The runner-owned CommonJS hook is loaded only by an explicit `--require` flag
and is inert unless both `J12_HEAP_PROFILE=1` and a private control directory
are set. `NODE_OPTIONS` was not used. The hook opens no inspector or external
debugging port; it uses `node:v8` `getHeapStatistics()` and
`writeHeapSnapshot()` triggered at controlled turn boundaries by a parent
`SIGUSR2` plus a private trigger file (`3` and `30`).

Process selection was verified at runtime rather than assumed:

- The launcher process (original loader, same `ozma-js` `process.execPath`)
  records its identity and PID but is **not armed** and never snapshots.
- The terminal child spawned by the entry via `process.execPath` (direct child,
  `COPILOT_RUN_APP=1`, original entry script) verifies the launcher PID/PPID
  handshake, arms only itself, and writes the snapshots and statistics.
- Both processes resolve to the pinned `ozma-js` executable and Node
  `v24.22.1`; only one armed target identity exists; both have zero listening
  TCP sockets and no inspect/debug flags.
- Snapshot statistics PIDs match the terminal child at both boundaries.

Opt-in preflight controls passed: without the profile environment variable,
without `--require`, and in a wrong-role process, the hook created zero files
and the process exited zero. The hook memory guard aborts before writing when
heap/RSS limits are exceeded (separately tested with a 1-byte cap); the parent
also enforces a whole-tree PSS guard each turn. Raw snapshots were private
ephemeral files in a `0700` directory (`0600` files), parsed after the child
exited, deleted individually after Rust parsing, and the disposable root was
removed; `raw_snapshot_files_deleted: 2`, `raw_snapshot_files_remaining: 0`,
`182,101,443` raw bytes deleted. No raw snapshot remains in this directory or
under the private temporary area. The report contains aggregates only and is
recursively checked to contain no raw synthetic markers, contents, slash path
separators or snapshot filenames.

Profiling is kept separate from timing: snapshot writing blocks the child,
forces GC and perturbs heap/RSS (used heap drops after each snapshot), so this
run makes no timing, latency or memory-saving claim and is not a live-release
claim.

## Rust parsing and attribution

`parser/` is a standalone offline Rust crate (`serde`/`serde_json` resolved
from the existing Cargo cache) that streams the snapshot JSON from a buffered
reader and emits only sanitized aggregates. It parses my own only-produced
snapshot format `node_fields: type,name,id,self_size,edge_count,detachedness`
and `edge_fields: type,name_or_index,to_node`.

Attribution separates representations, retaining edges and content forms:

- **Direct leaf synthetic strings**: string nodes matched only by the unique
  synthetic workload patterns (row identifiers, prompt markers, reply end
  markers); counts and shallow `self_size` by V8 string representation and by
  observed form (`raw_reply_content`, `syntax_highlighted_row`,
  `rendered_bullet_row`, `rendered_prompt_row`, `plain_prompt_marker`,
  `reply_marker_only`).
- **Derived string fragments**: `sliced string` and `concatenated string`
  nodes whose internal `parent`/`first`/`second` edges retain a synthetic
  string or fragment. These are shallow fragments that retain their parent
  string, not independent freeable memory.
- **Disjoint categories**: `strings` (raw reply and plain prompt-marker leaf
  strings), `syntax_rows` (ANSI syntax/rendered/bullet/prompt-row leaf strings
  plus all derived slice/concatenation fragments), `arrays` (array nodes in
  the bounded <=3 strong-edge reverse retention neighborhood), and `other`
  (remaining non-string nodes in that neighborhood). Disjoint category totals
  are reported alongside the detailed leaf, derived-fragment, direct-retainer,
  object-role and neighborhood breakdowns.
- **Retaining edges**: direct parent node types, edge kinds, safe edge
  categories (SSE delta holder, message content, array element, slice parent,
  concatenation component, etc.) and object holder roles, without printing raw
  property names or values.
- **Retention chains**: shortest strong-edge path from snapshot root node 0,
  excluding weak edges; shape strings contain only sanitized node types and
  edge kinds, repeated steps are run-length compressed and long shapes are
  truncated. No property names, paths or raw content appear.
- **Dedup potential**: leaf string nodes grouped by snapshot string-table
  entry and truncation state. Untruncated exact duplicates and truncated
  possible-prefix duplicates are reported separately with observed extra-copy
  upper bounds. Derived fragments have unknown dedup potential because the
  snapshot omits slice offsets.
- **Ownership limitations / stop**: V8 owns string and heap storage; live
  references cannot be evicted by the runner; sliced strings retain parents;
  a shadow copy is not a memory saving. Native backing ownership was not
  established (`native_backing_ownership_established: false`,
  `stop_reason_code: "native_backing_ownership_not_established"`), so native
  eviction was not attempted. Launcher process, external allocations and shared
  file-backed pages are reported separately from V8 heap shallow bytes.

Important measurement limitation found via a snapshot control: V8 heap
snapshot string entries are capped at 1,024 characters, and distinct long
strings sharing a 1,024-character prefix can be conflated by the serializer.
Therefore long synthetic reply strings (shallow sizes tens to hundreds of KiB)
cannot be proven identical from the snapshot; dedup observations for truncated
strings are explicitly upper bounds with `validated_memory_savings: false`.

## Recorded sanitized results

Full report: [`results/j12_heap_report.json`](results/j12_heap_report.json).
Timing is intentionally not reported as a performance result.

| Metric | Turn 3 | Turn 30 |
|---|---:|---:|
| Raw snapshot bytes (deleted after parse) | 89,650,985 | 92,450,458 |
| Hook `getHeapStatistics` used heap before / after snapshot | 156,078,568 / 70,493,320 B | 187,787,608 / 91,937,736 B |
| Hook snapshot write elapsed (profiling pause) | 1,982 ms | 1,603 ms |
| Launcher PSS / anon / file | 16,481 / 12,832 / 3,649 KiB | 20,013 / 12,832 / 7,181 KiB |
| Terminal child PSS / anon / file / RSS | 365,830 / 354,244 / 11,586 / 445,304 KiB | 884,277 / 860,676 / 23,601 / 952,820 KiB |
| Whole tree PSS / anon / file / RSS | 382,311 / 367,076 / 15,235 / 502,640 KiB | 904,290 / 873,508 / 30,782 / 1,010,156 KiB |
| Snapshot nodes / edges / string-table entries | 905,162 / 4,562,799 / 193,529 | 918,458 / 4,614,798 / 194,931 |
| Heap shallow `self_size` total | 111,998,176 B | 133,442,592 B |
| Direct synthetic leaf string nodes / shallow bytes | 145 / 2,414,312 B | 1,368 / 21,001,024 B |
| Leaf truncated nodes / shallow bytes | 126 / 2,407,704 B | 1,235 / 20,972,256 B |
| `strings` category nodes / shallow bytes | 87 / 337,984 B | 842 / 3,100,920 B |
| `arrays` category nodes / shallow bytes | 546 / 157,760 B | 601 / 538,104 B |
| `syntax_rows` category nodes / shallow bytes | 4,004 / 2,202,600 B | 31,692 / 18,897,416 B |
| `other` category nodes / shallow bytes | 2,343 / 332,792 B | 4,748 / 464,944 B |
| Derived slice/concatenation fragments nodes / shallow bytes | 3,946 / 126,272 B | 31,166 / 997,312 B |
| Bounded (<=3 edge) neighborhood nodes / shallow bytes | 6,965 / 3,030,656 B | 37,868 / 23,000,904 B |
| Reachable leaf strings / unreachable | 145 / 0 | 1,368 / 0 |
| Shortest retention chain depth min / median / max | 6 / 11 / 24 | 6 / 11 / 264 |
| Truncated possible-duplicate groups / extra-node upper bound / extra-byte upper bound | 8 / 27 / 1,891,176 B | 62 / 207 / 12,061,816 B |
| Untruncated exact duplicate groups / extra bytes | 1 / 48 B | 1 / 48 B |
| Unique observed leaf string nodes (truncated + untruncated) | 91 + 17 | 966 + 131 |

Whole-run profiling memory: baseline tree PSS `252,143 KiB`, peak tree PSS
`904,948 KiB`, peak tree RSS `1,010,824 KiB` (includes snapshot pause effects,
not a timing comparison). Turn 30's synthetic content growth is carried mostly
by ANSI syntax/rendered terminal row strings and derived sliced fragments
(31,166 fragments), with raw reply strings plus many shorter marker/row pieces;
arrays and other containers add comparatively small shallow bytes. The most
common shortest retention chains run root shortcut -> closure property ->
object hierarchy -> message/array properties -> string (top shape count 750
leaves at turn 30, depth 11), while a second large class retains 450 leaf strings
through a shorter object property chain (depth 6). The `sse_delta_holder`
(750 objects) and `message_content_holder` (179 objects) roles show repeated
retaining edges across transport/render/content representations. Repeated work
is therefore visible in representations/retention, but no operation was
replaced because ownership of native backing is not established and V8 live
references cannot be evicted; this study stops at attribution/dedup potential.

## Controls and tests

`results/tests.txt` records three passing test groups:

1. Rust parser fixture: known synthetic strings (raw, ANSI syntax, prompt
   markers), arrays/objects, sliced and concatenated fragments, weak edge,
   truncated and untruncated duplicates; exact expected shallow attribution,
   dedup classes, retention depths and ownership stop; sanitization and
   malformed-snapshot negative controls.
2. Hook controls: real `process.execPath` launcher/terminal-child wrapper,
   launcher-not-armed and child-armed identity/PPID checks, 0600 snapshot and
   0700 control directory, real snapshot parse with zero synthetic false
   positives, memory-guard abort before snapshot write, and all three opt-in
   inertness controls.
3. Stored report: 30/30 marker, request/response and clean-exit accounting;
   boundary turns `[3, 30]`; both parser results present; category, dedup,
   retention and ownership fields; process separation, debug-port, network,
   guard, package/sibling immutability, raw-snapshot cleanup and recursive
   report sanitization checks; no `.heapsnapshot` files left under this study
   directory.

```sh
# from ozma/scripts/intent_pilot/js_runner/j12/heap
python3 run_heap.py --net-check-only   # loopback-only namespace check
python3 run_heap.py                    # 30-turn live profiling study (~1 min)
python3 test_j12_heap.py | tee results/tests.txt
```

The Rust parser is built automatically offline if absent
(`parser/target/release/j12-heap-parser`, ignored by the repository's target
ignore rule). The runner defaults to the existing pinned engine24 binary and
the pinned 1.0.63 package described by the immutable hashes above; it re-execs
itself under `unshare -Urn` and never writes to sibling directories.

## Targeted control: V8 default string slices vs `--no-string-slices`

New targeted control only; original heap study evidence files
(`results/j12_heap_report.json`, `results/tests.txt`, `heap_hook.cjs`,
`run_heap.py`, `parser/`, `test_j12_heap.py`) were hashed before and after and
were not rewritten (`original_evidence.intact: true`, 8 files checked). The
original report remains byte-identical. New evidence is in
[`results/j12_slices_report.json`](results/j12_slices_report.json) and
[`results/slices_tests.txt`](results/slices_tests.txt).

### Method and flag verification

`slice_control.py` runs two matched 30-turn, 1,000-line live-terminal arms on
the same pinned embedded Node24 host and original 1.0.63 loader/entry, inside
fresh disposable loopback-only `unshare -Urn` roots, with the same opt-in
`--require` heap hook plus a small opt-in `slice_probe_hook.cjs` observer:

- `default`: no extra V8 option (V8 reports `--string-slices` default enabled).
- `no_string_slices`: `--no-string-slices` passed before the loader and
  inherited by the process.execPath terminal child.

Capability preflight checked `--v8-options` lists `--string-slices` with
default enabled and that `--no-string-slices` is accepted and appears in
`process.execArgv`. If unavailable, the runner stops with
`status: "stopped_flag_unavailable"` and runs no arm (negative control tested
with a missing engine path).

The option was verified in the actual launcher and terminal child, not just
the parent command line: both processes wrote probe records with roles/PIDs/
PPIDs, `process.execArgv` option names, and `string_slices_mode`; both process
command lines contained `--no-string-slices` in the no-slices arm and not in
default; both reported the same V8 version (`13.6.233.17-node.58`). The
terminal child was again the direct `process.execPath` child of the launcher,
with no inspector/debug port. All four raw snapshots (two per arm) were parsed
by both Rust parsers, deleted before root removal, and no raw snapshot remains
(`raw_snapshot_files_remaining: 0` per arm; `186,477,204` and `182,443,399`
raw bytes deleted). No timing claims are made.

### Direct four-slice control

A tiny direct control created a 5,224-byte parent string and four JS slices
(`slice`, `substring`, `substr`, tail `slice`) with only the slices retained.
Both default and `--no-string-slices` produced the same result:

| Direct control metric | Default | `--no-string-slices` |
|---|---:|---:|
| Sliced string nodes (includes runtime builtins) | 10 | 10 |
| Large-parent sliced nodes (the four JS slices) | 4 | 4 |
| Large parent shallow bytes | 5,224 | 5,224 |
| Parent-only-slice-retained shallow bytes | 5,464 | 5,464 |
| Heap shallow total delta | — | +74 B |
| Raw snapshots deleted / remaining | — | 2 / 0 |

The direct control shows the option was accepted but did not remove JS
sliced-string nodes or copy their data in this embedded Node24 V8 build:
all four slices remained parent-retaining `sliced string` nodes and the large
parent remained retained through slice edges. `flag_effect` is
`no_observable_sliced_string_removal_or_copy`.

### Live 30-turn comparison

| Metric | Turn 3 default | Turn 3 no slices | Turn 30 default | Turn 30 no slices |
|---|---:|---:|---:|---:|
| Snapshot bytes (deleted after parse) | 90,088,448 | 89,901,258 | 96,388,756 | 92,542,141 |
| Hook used heap before snapshot | 113,717,392 B | 118,113,784 B | 257,199,936 B | 168,196,408 B |
| Hook used heap after snapshot/GC | 70,579,376 B | 70,691,536 B | 96,519,344 B | 91,869,280 B |
| Sliced string nodes / shallow bytes | 5,400 / 172,800 B | 4,768 / 152,576 B | 32,674 / 1,045,568 B | 32,643 / 1,044,576 B |
| Sliced parent unique / shallow bytes | 1,304 / 1,414,520 B | 1,303 / 1,435,344 B | 1,437 / 8,486,184 B | 1,437 / 8,454,296 B |
| Large parent unique / shallow bytes | 16 / 1,320,688 B | 16 / 1,341,816 B | 70 / 8,378,472 B | 70 / 8,346,584 B |
| Large-parent sliced nodes | 4,011 | 3,383 | 31,212 | 31,181 |
| Parent-only-slice-retained nodes / shallow bytes | 65 / 1,328,800 B | 64 / 1,349,624 B | 198 / 8,400,456 B | 198 / 8,368,568 B |
| Parent reachable without slice-parent edges nodes / bytes | 1,239 / 85,720 B | 1,239 / 85,720 B | 1,239 / 85,728 B | 1,239 / 85,728 B |
| `string` nodes / shallow bytes | 103,517 / 31,738,439 B | 103,470 / 31,817,383 B | 108,313 / 51,858,343 B | 106,527 / 51,685,703 B |
| `concatenated string` nodes / shallow bytes | 21,563 / 690,016 B | 21,564 / 690,048 B | 41,568 / 1,330,176 B | 41,035 / 1,313,120 B |
| Heap shallow `self_size` total | 112,084,334 B | 112,196,512 B | 138,024,190 B | 133,374,256 B |
| Synthetic leaf strings nodes / shallow bytes | 146 / 2,433,584 B | 146 / 2,514,400 B | 1,388 / 20,944,896 B | 1,384 / 20,911,792 B |
| `strings` category shallow bytes | 334,376 B | 334,040 B | 3,101,656 B | 3,098,248 B |
| `arrays` category shallow bytes | 161,432 B | 131,824 B | 537,792 B | 538,128 B |
| `syntax_rows` category shallow bytes | 2,223,432 B | 2,284,488 B | 18,839,784 B | 18,809,128 B |
| `other` category shallow bytes | 354,152 B | 319,640 B | 464,976 B | 465,816 B |
| Derived slice/concatenation fragments nodes / bytes | 3,882 / 124,224 B | 3,254 / 104,128 B | 31,142 / 996,544 B | 31,112 / 995,584 B |
| Truncated possible-duplicate extra-byte upper bound | 1,912,136 B | 1,970,040 B | 11,963,008 B | 11,927,128 B |
| Terminal child PSS / launcher PSS / tree PSS | 372,624 / 18,350 / 390,974 KiB | 373,192 / 18,372 / 391,564 KiB | 989,442 / 18,354 / 1,007,796 KiB | 880,271 / 20,153 / 900,424 KiB |

Both arms completed 30/30 turns with 30/30 visible markers, 30/30 provider
requests and server responses, no extra requests, no compaction and clean
exit `0`. Visible response byte sequences, response marker sequences, request
marker sequences and request byte sequences matched between arms
(`matching_visible_responses: true`; response byte sequence SHA-256
`5d76b83ffaaa368c2231dfb084296b8e3bc5bea6fa54b23ffa6811d1ec2566a3` in both).
Turn-3 live slice counts varied somewhat between runs (render/streaming chunk
variation); turn 30 was nearly identical (32,643 vs 32,674, 99.9% remaining),
and the direct control isolates the flag with zero change.

### Finding: no slice removal, no parent release, no copy substitution

The embedded Node24 V8 build accepted and propagated `--no-string-slices` to
the terminal child, but the option did **not** remove JS sliced-string nodes
in this build: sliced strings remained at both live boundaries (and in the
direct control all four JS slices stayed parent-retaining `sliced string`
nodes). Consequently:

- Large synthetic parents were **not released**: parent-only-slice-retained
  shallow bytes were `8,400,456` default vs `8,368,568` no-slices at turn 30
  (and `5,464` vs `5,464` in the direct control), and large-parent shallow
  bytes stayed essentially unchanged (`8,378,472` vs `8,346,584` at turn 30).
- No slice-to-copy substitution was observed: the direct control kept the same
  sliced nodes and parent retention with only a `+74` B heap shallow delta;
  live `string` shallow bytes moved `+78,944` B at turn 3 and `-172,640` B at
  turn 30 while sliced nodes remained present.
- Post-GC used-heap deltas were small and not consistent across boundaries
  (`+112,160` B at turn 3, `-4,650,064` B at turn 30) while sliced strings
  remained; they are not attributable to slice removal, so no release or
  copy-savings claim is made. `slice_removal_effect` is
  `sliced_string_nodes_not_removed` at both boundaries.

Tests (`test_slice_control.py`, `results/slices_tests.txt`) cover flag
capability and unavailable-stop control, the Rust slice-parent retention
parser fixture and negative control, probe-hook opt-in/wrong-role controls,
and stored-report verification of child flag propagation, parity, original
evidence hashes, raw cleanup and sanitization.

```sh
# from ozma/scripts/intent_pilot/js_runner/j12/heap
python3 slice_control.py
python3 test_slice_control.py | tee results/slices_tests.txt
```

## Files

| File | Purpose |
| --- | --- |
| `heap_hook.cjs` | Owned opt-in CJS `--require` hook: role/PID handshake, `getHeapStatistics`, controlled-boundary `writeHeapSnapshot`, memory guard, private files |
| `run_heap.py` | Loopback-only live PTY runner, process verification, controlled triggers, memory guard, Rust parser invocation, raw cleanup, sanitized report writer |
| `parser/Cargo.toml`, `parser/Cargo.lock`, `parser/src/main.rs` | Offline Rust `serde_json` snapshot parser and aggregate emitter |
| `test_j12_heap.py` | Parser fixture, hook/guard/opt-in controls and stored-report checks |
| `results/j12_heap_report.json` | Original sanitized aggregate report only (unchanged) |
| `results/tests.txt` | Original test output summary (unchanged) |
| `slice_probe_hook.cjs` | Opt-in observer recording launcher/terminal-child option names and string-slices mode |
| `slice_control.py` | Matched default vs `--no-string-slices` live control, direct four-slice control, flag verification and comparison report |
| `slice_parser/Cargo.toml`, `slice_parser/Cargo.lock`, `slice_parser/src/main.rs` | Offline Rust parser for sliced-string parent retention and root reachability with/without slice-parent edges |
| `test_slice_control.py` | Flag capability, slice parser fixture, probe-hook opt-in and stored slice-report tests |
| `results/j12_slices_report.json` | Sanitized targeted string-slices control report |
| `results/slices_tests.txt` | Targeted control test output summary |

## Limits

- Synthetic deterministic workload only; no real inference, account,
  credentials, tools, source modification or external network.
- V8 heap shallow `self_size` only; launcher, external/native allocations and
  shared file pages are separate; snapshot self-size is not whole-tree PSS.
- Snapshot string cap/truncation prevents proving long-string identity or
  exact dedup savings; extra-copy bytes are observed upper bounds only.
- Profiling snapshots trigger GC and perturb heap; this run is not a timing or
  savings comparison.
- Native backing ownership is not established; no eviction or wrapper is
  applied, and a shadow copy is not counted as a memory saving.
- No compaction, size-policy arm, 650-turn sustained control or live-release
  claim is part of this heap study.
