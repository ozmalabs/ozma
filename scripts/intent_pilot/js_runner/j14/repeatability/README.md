# J14 repeatability

From this standalone workspace, with completed captures only:

```sh
cargo run --release --offline -- ../../j13/capture/results ../capture/results
cargo test --release --locked --offline
cargo clippy --offline --locked --all-targets -- -D warnings
cargo fmt --check
```

The CLI reads `{report,context}.json` for archived A1/A2/B1/B2 and new
D1/D2. Tests use only the J13 archive and synthetic changes. Exit 0 emits
sanitized JSON even when records differ. Exit 1 emits the first rejected
arm and validation stage without input paths, free text or comparisons.
Usage errors exit 2. No capture files are written.

Four default trials (two new) yield six overlapping unordered pairs.
The two archived fixed-policy runs contribute one separate descriptive
control pair. Run counts follow the declared trial identities; independence
cannot be established from context metadata. No population inference,
causal attribution, semantic equivalence or performance ranking follows.

Validation reuses `../../j13/compare` report checks, mapping verified D labels
to the default policy in memory. It checks the 650 × 1000 fixture, 1M limit,
flags, all 651 ordered timeline entries, row completion timestamps and sizes,
including both calls at the duplicated turn. It recomputes the observer
summary and sorted JSON SHA-256. The expected text-only schema requires
direct current prompts, no future prompts or current/future replies, no
raw-only or excluded system markers, consistent counts, roles, direct and
quoted IDs, conflict flags and ambiguity codes. Quoted markers remain in
the projection. The digest binds records to the report; the separate J12
audit and capture provenance checks still apply.

`exact_records_equal` compares every parsed field of each ordered context
request, excluding the enclosing arm label. `projection_equal` compares turn
and ordered `(role, prompt_ids, reply_ids)` per message, preserving boundaries
and repeats. Neither comparison has access to original message text.
Request indices and turns are zero-based. Difference arrays use left/right
order; each reconvergence lists the first equal request after a gap.
`left_only` and `right_only` mean complete absence on the other side.
`shared_sequence_equal` filters out absent IDs before comparing order and
multiplicity within each marker kind. `repeated` lists both counts where
occurrence matching may be ambiguous. Observer ambiguity is reported
separately, including on runs whose records agree.
