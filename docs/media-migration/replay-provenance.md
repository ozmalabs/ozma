# G-core replay provenance (2026-12-24)

**Stale; G-core remains open.** From the checkout root:

```sh
./ozma-controller/gate/int1/check_replay_provenance.py /tmp/opencode/ozma-media-review.1FFgZfA8
# exit 1: stale
TMPDIR=/tmp/opencode python3 -B -m unittest -q ozma-controller/gate/int1/test_check_replay_provenance.py
```

The checker reruns `scripts/review_media_inventory.py`'s read-only review
against the source snapshot and both candidate variants. It ignores cached
`inventory-review.json`. The isolated outputs contain generated core and map
files only for this comparison. The controller inventory is recomputed with
the harness's `capability_map.inventory()` and checked against that review.
The harness and scenarios come from the checkout in all three comparisons.
These are prospective input combinations; no C0 execution is attested by M0.

| Source | `a3_inventory_sha256` (core.json) | `controller_inventory_sha256` | Files |
|---|---|---|---:|
| Saved `docs/controller-migration/core-replay/baseline/provenance.json` | `5b504329d0912e4873310925a8513af1de88dab55656b89b7a00d068fad3839e` | same | 369 |
| Checkout | `f1c5021806f7c2fcc98ee5a10deddd07df59c7c36042c3ae66db1ac95d483b07` | `347d84d1fcb8550812efa90cd06bbecd45fd7f64dfd4d764fbb92c28c7cd7a05` | 379 |
| Verified default and opt-in | `347d84d1fcb8550812efa90cd06bbecd45fd7f64dfd4d764fbb92c28c7cd7a05` | same | 379 |

Both columns differ from the baseline for each comparison. The other two
`core_replay.PROVENANCE_STRICT` keys match: `harness_sha256` is
`92044f7c62105bc0eb942e6af661b4446484f15d8cbafa7f3179e1290dfeeeef`
and `scenario_sha256` matches all 16 scenarios plus `_node_wire.json`.
The `45631025…` inventory in [core-replay.md](core-replay.md) describes
the earlier run. Equal file counts cannot establish source identity.

JSON includes full values, strict mismatches, changed scenario filenames and
informational differences (file count, core file digest and map inventory).
The map matches its corresponding core in every row. Separately, this check
requires each generated core and map inventory to match the controller tree;
the checkout fails that condition. Exit 0 means aligned inputs only, 1 means
stale, 2 means unusable evidence (including failed snapshot verification).
The review is pinned to this snapshot. A future source or generated-input
change requires a fresh review and updated review pins. The checker verifies
record names, profiles, format and step counts, without proving step contents,
runtime versions, coverage or binary identity. It writes no evidence.

## Evidence required before acceptance

1. Freeze a reviewed source revision with matching controller, regenerated
   A3 maps and core outputs. Retain the selected variant, hashes and toolchain.
   The isolated media review alone cannot repair checkout drift.
2. In a separate authorized capture workspace, recapture the complete Python
   reference (16 records / 307 steps), coverage and generated provenance
   together. Review record differences, runtime versions and all strict keys;
   verify repeatability and run the harness's `--check` there. Editing hashes
   alone would leave the original recordings unverified.
3. Rebuild and hash the controller and auth binaries from that frozen source.
   Repeat isolated full direct and edge INT-1 plus all five extra scenarios,
   retaining the judge report and independent `--all-c0` URL and synthetic
   proxy checks. Account for the earlier 17 rejected proxy steps (21 fields)
   and unsupported `focus_latency` expectation separately. Any acceptance
   decision remains with the gate owner.
