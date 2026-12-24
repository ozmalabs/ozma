# E7/E9 report: shared physical memory of real module packs

## Scope

Independent Linux controlled experiment inside `ozma/scripts/intent_pilot/claude_bench/acquire/memory/`. It measures physical memory of concurrent, independent owned worker processes mapping checksum-addressed immutable packs built from the real public Claude Code mod tree at `/tmp/opencode/claude-code-bench`.
The upstream plugin suite, Claude executable and upstream checkout were not run, timed or modified. This is not a plugin-suite timing result.

## Inputs and packs

- Upstream revision: `c0b4966359f4063b7c3fbf190e8fa3aa31c10c60` (clean before/after: True/True).
- Selected real module source tree: 2913 files, 2513776 bytes, tree SHA-256 `065026cc67217f22db9a93a53d9059a8463e41681f5ae5c5b50319edb669c15e`.
- Packs: 8 content-addressed files, 2816961 payload bytes (2817377 pack bytes), manifest `evidence/packs.json` SHA-256 `2f633f2a07c04e7b344d1b7de04a97e4374a7342f25c498db7e38bf856309cf3`.

| Pack | Files | Payload bytes | Pack bytes | SHA-256 (filename) |
|---|---:|---:|---:|---|
| agents-md | 59 | 49698 | 55007 | `9f6fd04bdbd232f1a4fefe2d3b5d40de27ed25c39f0a115c60cee92b905f4da1` |
| diff | 648 | 366402 | 427855 | `c57fdedb75a2e55c33aa19f9f5cd17c6c9cc4005b2dfc0db6f645ce2be5eae57` |
| easel | 1817 | 623360 | 820954 | `d1868285bbec9765f821e04995aa8fce77d8dbd6764be1411f51b4c50208edda` |
| hipaa-default | 9 | 11652 | 12459 | `99b44e909c5df3fdc4e89f57d93aabcfaac2d9a85c77fa80114b715bcb18a16b` |
| privacy | 13 | 41444 | 42551 | `16b4931f152d753a6ef9722ebe4208eeeb7261b32eab7014b66e53daf3b3ff91` |
| sec-default | 153 | 229045 | 244959 | `d7bf9915b02cd4b3a841ca0eab788be055be79a16a1c9383753d317eaeb4a464` |
| telemetry | 213 | 119642 | 140932 | `70b20b244813cecec805edf673a2be5eeb1a628f81083051f2c07b72f5ae398d` |
| types | 1 | 1072533 | 1072660 | `e31204887996f7a282f50510623e2b2d07f95d9dc84ea7669d95e217322eec1c` |

Each pack is a read-only (`0444`) file named by the SHA-256 of its payload. The Rust worker maps the file with `mmap`, verifies the embedded digest, the filename digest, the header/entry structure and every per-file SHA-256, and touches all mapped pages. Packs are built from real `mods/<mod>` files excluding upstream `tests/` directories.

## Method

- 8 concurrent independent worker processes per arm, each with its own empty mutable state directory and its own state file; all workers are held at a file gate while `/proc/<pid>/smaps` is sampled.
- Shared arm: every app maps the same immutable pack paths (`MAP_SHARED`). Private arm: each app maps its own byte-identical copy (`MAP_PRIVATE`, distinct inodes) created from the same packs.
- Primary memory metric: sum over apps of `Pss` for the pack VMAs in `/proc/<pid>/smaps`. `Pss` charges shared physical pages proportionally across mappers, so summing PSS estimates unique physical memory; summing per-process `Rss` or `Shared_Clean` would double-count shared pages. Whole-process `smaps_rollup` PSS is also recorded.
- Measurements are taken after startup loading and again after repeated re-mapping/re-verification cycles while the same mappings stay resident.

## Startup memory result (KiB)

| Metric | Shared packs | Private copies |
|---|---:|---:|
| Apps | 8 | 8 |
| Expected pack pages per app | 2768 | 2768 |
| Sum pack-VMA PSS | 2752 | 22144 |
| Sum pack-VMA RSS | 22144 | 22144 |
| Sum pack-VMA Shared_Clean | 22144 | 0 |
| Sum pack-VMA Private_Clean | 0 | 22144 |
| Sum whole-process rollup PSS | 4569 | 23959 |
| Per-app pack-VMA PSS | 344.0 | 2768.0 |

Private/shared PSS ratio: **8.05x**; PSS saving: **19392 KiB (18.94 MiB, 87.57%)**. After repeated loading the private/shared ratio was 8.05x.

## Startup and repeated loading evidence

| Arm | Startup wall ms | Per-app startup median/max ms | Repeat wall ms | Repeat median ms | Repeat cycles | Pack verifications |
|---|---:|---:|---:|---:|---:|---:|
| shared | 27.848 | 19.191/24.119 | 81.957 | 19.45 | 24 | 192 |
| private | 27.673 | 19.547/20.67 | 76.615 | 19.523 | 24 | 192 |

All workers reported ready at startup, all startup pack metadata matched the manifest checksums, and every repeated remap/re-verification succeeded. Timings are supporting evidence of loading/reloading only; no plugin-suite timing is performed.

## Drift and negative controls

| Arm | Startup sum PSS KiB | After-repeat sum PSS KiB | Delta KiB | Tolerance KiB | Stable VMAs/sizes | OK |
|---|---:|---:|---:|---:|---|---|
| shared | 2752 | 2752 | 0 | 28 | True/True | True |
| private | 22144 | 22144 | 0 | 221 | True/True | True |

Negative drift/tamper controls (Rust `verify` worker; all expected to fail):

| Control | Rejected | Return code | Diagnostic |
|---|---:|---:|---|
| tampered_content | True | 3 | error: payload checksum mismatch: header 9f6fd04bdbd232f1a4fefe2d3b5d40de27ed25c39f0a115c60cee92b905f4da1 got 585ddf7a9db90c80f7842cdea3639df7e8b39e56df79d30055 |
| wrong_filename_digest | True | 3 | error: filename digest mismatch: filename 0000000000000000000000000000000000000000000000000000000000000000, content 9f6fd04bdbd232f1a4fefe2d3b5d40de27ed25c39f0a |
| truncated_pack | True | 3 | error: pack length mismatch: header 55007, file 54997 |
| writable_pack | True | 3 | error: pack is not immutable (mode 644): /tmp/opencode/ozma-claude-bench-memory-jz6vc0l1/negative/writable/9f6fd04bdbd232f1a4fefe2d3b5d40de27ed25c39f0a115c60cee |
| wrong_expected_digest | True | 3 | error: expected checksum mismatch: expected 0000000000000000000000000000000000000000000000000000000000000000, got 9f6fd04bdbd232f1a4fefe2d3b5d40de27ed25c39f0a11 |

The baseline valid pack verification passed, and an attempted writable open of an immutable pack was blocked by mode `0444`. All private copy inodes are distinct from each other and from shared inodes (64 unique private inodes for 64 copies), so the private arm is a true non-sharing negative control.

## Isolated mutable state and pack integrity

- State isolation: True (shared), True (private); each app had one distinct `state.json` in its own directory with its app ID and final counter 5.
- Immutable packs unchanged: True (shared), True (private); checked 8 shared and 64 private files.
- Upstream worktree clean after experiment: True.

## All checks

- `upstream_unmodified`: **True**
- `concurrent_apps_mapped_packs`: **True**
- `checksums_verified_from_mmap`: **True**
- `repeated_loading_verified`: **True**
- `shared_pss_near_one_copy`: **True**
- `private_pss_near_n_copies`: **True**
- `sharing_reduces_physical_memory`: **True**
- `inodes_isolate_private_copies`: **True**
- `drift_bounded_both_arms`: **True**
- `negative_controls_rejected`: **True**
- `isolated_mutable_state`: **True**
- `packs_immutable_and_unchanged`: **True**

## Limits

- PSS is Linux `/proc/<pid>/smaps` accounting and is quantized in KiB; individual VMA PSS values are rounded, while summed PSS tracks shared physical page residency. Page-cache state is warm because pack files were just written; this experiment demonstrates sharing vs copies, not cold disk I/O time.
- The worker is a small dependency-free Rust process, not Claude Code or a JS runtime. Only the pack mappings' PSS and whole-process rollup are reported; runtime heap and JS module graphs are outside this independent controlled experiment.
- No plugin suite is run or timed, and no upstream file is modified. Private copies deliberately use distinct inodes; reflinks or dedup filesystems could behave differently and are not assumed.
