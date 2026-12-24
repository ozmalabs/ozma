# J12 placement: post-result `Array.prototype.join` substitution experiment

Separate experiment confined to `j12/boundaries/placement/`. No sibling or
upstream application/runtime/addon file was edited. The reused
`session/newer/pty_engine24.py` remains SHA-256
`c9b70483504628ee3d18fd9e0c583ed8f54f6376962e14957756920c70d2f7d8`, and the
pinned Copilot 1.0.63 package tree (316 files, SHA-256
`067ea5edc3979a266acf42298ea95308a5cb38a4c5df073807c6b5d2a29657f9`) and
embedded Node 24.22.1 engine were verified unchanged before and after every
run. The real `strings.node` addon was supplied only by absolute CLI argument;
this harness never inspects, hashes or waits for it and never writes its path
into a report.

## Preload behavior (`placement_preload.cjs`)

Opt-in and app-child-only, completely inert unless all explicit gates hold:

- `OZMA_J12_PLACEMENT=1`
- `COPILOT_RUN_APP=1` (actual application child, not the loader parent)
- `OZMA_J12_PLACEMENT_FIXTURE_ONLY=1`
- `OZMA_J12_PLACEMENT_MODE=count-only` or `native`
- in `native` mode, `OZMA_J12_PLACEMENT_ADDON` must be an **absolute** path
  (the CLI enforces `--addon /absolute/path`).

It wraps only `Array.prototype.join` and:

1. invokes the exact captured original once with captured `Reflect.apply`
   using the exact receiver and arguments, **outside** any try/catch, so
   original errors propagate unchanged and original results/identity pass
   through;
2. never inspects the receiver or arguments and never re-invokes getters or
   proxies; post-processing touches only the returned primitive string;
3. gates post-processing to primitive strings with length 16,384..1,000,000
   UTF-16 code units containing the owned synthetic code marker and ANSI
   formatting;
4. in `native` mode calls `nativeAddon.fromString(result)` with only that
   primitive string. It returns the replacement only when `exact === original`
   (strict equality); otherwise it returns the original and increments misses.
   Addon exceptions are swallowed for behavior preservation and counted
   separately;
5. runs all post-result work under a reentrancy guard. If the addon re-enters
   `join`, the original is still called once and post-processing is skipped and
   counted;
6. confirms actual native backing versus fallbacks using `global_stats()`
   around each addon call and at exit (process-wide delta across the child):
   `from_string_external` confirms real sealed backings;
   `from_string_fallbacks_capacity` / `_error` / `from_string_empty` confirm
   fallback returns. `returned_equal` counts all equal returns, so capacity
   fallbacks that return the original are never misreported as native-backed;
7. preserves descriptor attributes plus `join.name` and `join.length` and
   writes only counts/flags/digests-free metadata on normal exit; no content,
   arguments, receiver data, paths, addon path or addon error messages are
   stored.

## Harness (`run_placement.py`)

Reuses `session/newer/pty_engine24.py` helpers for `unshare -Urn`
loopback-only network policy, disposable HOME/work directory, whole-tree
memory capture, workspace checks and package/engine verification. It supplies
its own **owned synthetic identity fixture** loopback provider: Anthropic
Messages SSE replies containing synthetic code lines with the owned code
marker wrapped in ANSI color formatting and a unique end marker. This lets the
real application child produce large `Array.join` strings that meet the
marker-plus-ANSI gate, without accounts, credentials, real prompts, ambient
environment or tools.

Modes:

```sh
# Diagnostic count-only smoke on the real application child (no addon load)
python3 run_placement.py --mode count-only --turns 20 --lines 1000 \
  --settle 0.02 --checkpoint-every 5 --output results/count_only_smoke.json

# Real 25-turn paired control vs native, forward order
python3 run_placement.py --mode pair \
  --addon /absolute/path/to/j12/strings/strings.node \
  --turns 25 --lines 1000 --pairs 1 --order control-first \
  --settle 0.02 --checkpoint-every 5 \
  --output results/placement_pair_forward.json

# Reversed pair (native first, then control)
python3 run_placement.py --mode pair \
  --addon /absolute/path/to/j12/strings/strings.node \
  --turns 25 --lines 1000 --pairs 1 --order native-first \
  --settle 0.02 --checkpoint-every 5 \
  --output results/placement_pair_reversed.json

# Other useful forms
python3 run_placement.py --mode native --addon /abs/strings.node --turns 25 --lines 1000
python3 run_placement.py --mode control --turns 25 --lines 1000
python3 run_placement.py --net-check-only
```

All arms use only the synthetic loopback fixture, session-only folder
confirmation, no credentials, no ambient environment, no tool grants, and
clean `/exit`; `control` runs without any preload. `--addon` must be absolute
and is passed unmodified to the app child environment; the harness does not
check existence or wait for it.

### Memory accounting

Rows and peaks include:

- `pss_kib`, `pss_anon_kib`, `pss_file_kib`, `pss_shmem_kib`, `rss_kib`;
- `sealed_memfd_mapped_bytes`: sum of `/proc/<pid>/maps` mappings matching
  `memfd:ozma-j12-strings` across the entire process tree (includes
  page-rounded mapped backing, not just faulted pages);
- `sealed_memfd_uncharged_bytes = max(0, mapped - pss_shmem_kib*1024)`;
- `adjusted_total_bytes = pss_kib*1024 + sealed_memfd_mapped_bytes -
  pss_shmem_kib*1024`. This adds the full sealed backing while subtracting
  `Pss_Shmem` that was already charged in PSS, avoiding double-counting
  faulted sealed-memfd pages. It is a sampled accounting metric, not a
  production residency proof.

## Results

### Diagnostic count-only smoke — 20 turns x 1,000 lines

`results/count_only_smoke.json`: 20/20 turns, 20 requests, 20 responses, zero
extra requests, clean `/exit` status 0, marker parity checks all true, package
and engine unchanged, disposable cleaned, no trusted folder persisted, no
tool grants/credentials. Elapsed 22.35 s (diagnostic only), peak PSS 560,442
KiB, peak adjusted total 573,892,608 B, zero sealed-memfd bytes and zero
`Pss_Shmem` (no addon loaded).

Preload observations (count-only): observed join calls 351,099; in-range 686;
eligible outputs 665; missing code marker 21; missing ANSI 0; below minimum
350,413; above maximum 0; returned_equal/misses/addon attempts 0. This shows
the actual application child produces hundreds of gate-eligible `Array.join`
outputs on the owned synthetic fixture.

### Real addon paired runs — 25 turns x 1,000 lines each arm

Both pairs completed 25/25 turns in both arms, exactly 25 requests and 25
responses per arm, zero extra requests, all marker/byte rows identical, clean
`/exit` status 0, clean disposable workspace, no trusted folder persisted, no
credentials/tool grants, package tree unchanged. Neither arm had errors/misses
in correctness; `global_stats()` confirmed actual native backings versus
capacity fallbacks.

Forward pair (`results/placement_pair_forward.json`, order control then
native):

| Metric | Control (no preload) | Native | Native minus control |
|---|---:|---:|---:|
| Elapsed s | 28.396 | 27.584 | -0.812 |
| Peak PSS KiB | 653,817 | 656,907 | +3,090 |
| Peak RSS KiB | 744,696 | 767,616 | +22,920 |
| Peak Pss_Shmem KiB | 0 | 7,384 | +7,384 |
| Peak sealed-memfd mapped B | 0 | 7,561,216 | +7,561,216 |
| Peak adjusted total B | 669,508,608 | 672,672,768 | +3,164,160 |
| Last-turn adjusted total B | 669,508,608 | 660,132,864 | -9,375,744 |

Native observations: 850 eligible outputs, 850 addon attempts, 850
`returned_equal`, 0 misses, 0 addon errors; **155 native-backed confirmed**
and **695 capacity fallbacks confirmed** (global stats delta:
`from_string_calls=850`, `from_string_external=155`,
`from_string_fallbacks_capacity=695`, `fallbacks_error=0`, `empty=0`,
`sealed_copy_bytes=from_string_copied_bytes=16,592,620`, `total_backings=155`,
`live_backings=64`, `unmapped_backings=91`, `mapped_bytes=7,266,448`).
Marker parity all true.

Reversed pair (`results/placement_pair_reversed.json`, order native then
control):

| Metric | Control (no preload) | Native | Native minus control |
|---|---:|---:|---:|
| Elapsed s | 28.386 | 28.441 | +0.055 |
| Peak PSS KiB | 686,367 | 693,394 | +7,027 |
| Peak RSS KiB | 792,148 | 806,264 | +14,116 |
| Peak Pss_Shmem KiB | 0 | 8,012 | +8,012 |
| Peak sealed-memfd mapped B | 0 | 8,204,288 | +8,204,288 |
| Peak adjusted total B | 702,839,808 | 710,035,456 | +7,195,648 |
| Last-turn adjusted total B | 650,288,128 | 656,345,088 | +6,056,960 |

Native observations: 848 eligible outputs, 848 addon attempts, 848
`returned_equal`, 0 misses, 0 addon errors; **186 native-backed confirmed**
and **662 capacity fallbacks confirmed** (global stats delta:
`from_string_calls=848`, `from_string_external=186`,
`from_string_fallbacks_capacity=662`, `fallbacks_error=0`, `empty=0`,
`sealed_copy_bytes=from_string_copied_bytes=21,222,630`, `total_backings=186`,
`live_backings=62`, `unmapped_backings=124`, `mapped_bytes=8,066,324`).
Marker parity all true.

### Interpretation (no assumed benefit, no deployment)

- Correctness/completion parity held in both directions, zero addon errors,
  zero misses, and all returned strings were strictly equal to the original.
- `global_stats()` confirmed genuine sealed-memfd backed external strings for
  155/850 and 186/848 eligible outputs. The remainder hit the process-wide
  live-backing capacity (64) and safely returned the original primitive; these
  are counted as capacity fallbacks, not native substitutions.
- Measured peak memory including sealed memfd minus `Pss_Shmem` already
  charged was **higher** in the native arm in both orders (+3.0 MiB forward,
  +6.9 MiB reversed on peak adjusted total; peak PSS +3.0 MiB/+6.9 MiB). The
  forward last-turn adjusted total was lower, but that direction did not
  replicate in the reversed pair (+5.8 MiB), so no benefit is claimed. Elapsed
  difference was small and inconsistent in sign. These are single-pair raw
  descriptive samples on a shared host, not a performance or residency claim.
- Native substitution remains opt-in, fixture-only, app-child-only and not
  deployed by default; no application files were changed.

## Tests (`tests/test_placement.py`)

10 tests, all passing (~10 s), run inside a private `unshare -Urn` namespace
with disposable directories:

- transparent fixture baseline-vs-preload byte-identical stdout, exact
  return/error identity, getter/proxy called once, empty/large gates at 16383,
  16384, 1,000,000 and 1,000,001 units, missing marker/ANSI exclusions, addon
  mismatch/throw fail-safe, reentrancy guard, name/length/descriptor checks;
- mock addon `global_stats()` confirmation: 5 native-backed, 1 capacity
  fallback, 1 mismatch miss and 1 addon error counted separately;
- count-only no addon load, relative addon path fail-closed, inert gates
  (missing app-child, fixture-only, opt-in, or invalid mode) with no report and
  no addon load;
- CLI absolute-addon validation, network policy check, live 1-turn pair with
  mock addon and marker parity;
- stored count-only smoke and both real pair reports: sanitization (no paths,
  content, markers or addon path), package/engine hashes, 25/25 turns, marker
  parity, clean exits, workspace checks, global stats consistency, sealed
  memfd/Pss_Shmem accounting formula;
- pinned reused `pty_engine24.py` hash.

## Limits

- Synthetic owned fixture workload only; no account, real model, tools or
  update compatibility.
- Single host and single pair per order; memory/time numbers are descriptive
  and noisy, not evidence of benefit.
- The sealed-memfd backing is charged by mapped extent (page-rounded) and
  `Pss_Shmem` is subtracted once; host kernel accounting details may vary and
  the metric is not a heap snapshot or ownership proof.
- The preload wraps only `Array.prototype.join` and only acts in the explicit
  app child; all other paths remain unchanged.
