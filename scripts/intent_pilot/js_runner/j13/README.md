# J13 · Copilot context membership

**Result: the two default runs differed.** The same one-turn shift previously
seen under the fixed policy also occurred under default. The fixed flags are
not necessary for the shift. Its cause and frequency remain unknown. Keep
the failed J12 qualification and RC2 unchanged.

## Four-arm capture

All four [captures](capture/README.md) completed 650 turns and 651 provider
calls each. The [Rust comparison](compare/results.json) accepted all four
evidence sets. A valid evidence set can still show unequal requests. A1/B1
failed the [strict paired audit](capture/results/audits/pair1_A1_B1.json);
[A2/B2 passed](capture/results/audits/pair2_A2_B2.json). Instrumentation
excludes these runs from performance comparisons.

Only request index 602 (turn index 601) differed. All indices are zero-based.

| Observation | A1 (default) | A2 (default), B1 and B2 (fixed) |
|---|---:|---:|
| Request bytes | 3,882,731 | 3,937,876 |
| Message count | 133 | 135 |
| Assistant-role reply IDs | 535–600 | 534–600 |
| Fixture input tokens | 970,682 | 984,469 |

A1 lacked assistant marker `ENDREPLY0534`. Prompt marker `CTXMARK_0535`
remained in the first user message. The next request and all subsequent
observed records matched across arms. The missing reply did not reappear:
the next request in every arm began its direct assistant history at 536.
In each arm, 587 calls included reply marker 62 in user-role content. Treat
this as quoted material. Matching observations cannot prove whole-body or
semantic equality. To recompute, run `cargo run --release --locked --manifest-path
compare/Cargo.toml -- capture/results` from this directory.

## Reproduce the offline checks

From this directory, run `cargo test --locked --manifest-path compare/Cargo.toml`
and `cargo test --locked --manifest-path history/Cargo.toml`. Both use the
archived J12 reports. No Copilot installation or account is required.

For the native fixtures use Linux x86-64, Rust, Python with `pexpect` and
`psutil`, and an absolute `ENGINE` path to the embedded Node 24 `ozma-js`
from the [conversation build](../conversation/demo/README.md). In a disposable
checkout, build the external control first. The test runner rewrites local
test reports; `--skip-benchmark` preserves the recorded benchmark.

```sh
cd direct
bash build.sh
cd copy_control
python3 tests/run_all.py --engine "$ENGINE" --skip-benchmark
```

## Research question

The [J12 confirmation](../j12/README.md) found a 55,145-byte difference in
one outbound request. Both arms showed the same visible reply markers and
the same number of truncations. The saved sizes cannot tell which earlier
replies the provider received. A later equal length cannot prove recovery.

## Historical evidence

The [six archived runs](history/README.md) yielded five identical sequences
of 650 per-turn request lengths. Only the second fixed-policy run differed,
at index 601. Its request shrank by 54,902 bytes while the others grew by
243 bytes. At index 602 those changes reversed, restoring equal lengths.
The fixture floors each request's length separately: `3,937,876 // 4 = 984,469`
and `3,882,731 // 4 = 970,682`, a difference of 13,787 synthetic input tokens.
This is provider accounting, not evidence of how Copilot chose the cutoff.
Summing the 650 per-turn requests gives 571,382,980 versus 571,369,193
fixture input tokens. The separate compaction-associated request adds
854,642 to both, giving 572,237,622 versus 572,223,835 across all 651 calls.
These totals count repeated context and do not measure unique content.

## Design

Compare two default runs (A1, A2) and two fixed-policy runs (B1, B2) in
A1/B1/B2/A2 order. The fixed settings are `--heap-growing-percent=50` and
`--max-semi-space-size=8`. Keep the original synthetic workload and isolate
each run. Record ordered synthetic prompt and reply IDs by message role at
the provider, including the extra compaction call. Retain no request bodies.
Use zero-based indices in evidence; request index and turn index diverge
after compaction. These instrumented runs are for correctness only.

Compare A1/A2 and B1/B2 for repeatability as well as all cross-policy pairs.
Keep lengths, marker membership, role and order distinct. Markers identify
fixture text present in a message, including possible quotations. They cannot
prove full text identity, semantic recall or the application's internal state.
Preserve the original strict audit result even if every new run matches.

In parallel, test direct construction of an owned synthetic reply in Rust.
The host can know the required format for this fixture. Copilot's arbitrary
model output and JavaScript formatting operations lack that guarantee. No
substitution in Copilot is authorized by the fixture experiment.

## Direct construction results

The [owned Latin-1 formatter](direct/README.md) generated 650 distinct
replies directly into Rust-owned storage. With all replies retained, peak
PSS was 63,608 KiB versus 90,750 KiB for the reusable JavaScript Buffer
control (29.9% lower). With only eight JS references retained, peak PSS was
67,054 versus 37,556 KiB (78.5% higher). Both native loops reached 33,726,400
live backing bytes. Dropping references did not promptly release the native
allocations in the synchronous loop. Per-turn memory sampling is included
in the original timings, so they cannot isolate formatting cost. The result
does not support general substitution or a bounded-residency claim.

The [async control](direct/async_control/README.md) separated timing and
memory runs. With a `setImmediate` yield per turn, the native loop took
58.7 ms versus 233.5 ms for the Buffer control in one trial. In separate
memory runs, native peak PSS was 63,564 versus 40,544 KiB. All 650 native
strings remained allocated until cleanup despite retaining only eight JS
references. Yielding is insufficient to guarantee prompt finalization. The
capacity probe threw `RangeError` after 807 strings; this is not a transparent
fallback for an application operation.

The [copy control](direct/copy_control/README.md) used the same Rust formatter
and copied the result into V8 with `napi_create_string_latin1`. Across 650
calls it copied 33,726,400 bytes. The temporary Rust allocation peaked at
52,056 bytes and was released before every return. Separate timing and memory
trials each used one event-loop yield per turn.

| Replies retained | Rust → V8 copy | Rust external | JS Buffer |
|---|---:|---:|---:|
| 8, peak PSS (KiB) | 39,968 | 63,820 | 40,605 |
| 650, peak PSS (KiB) | 79,881 | 63,785 | 80,175 |
| 8, loop time (ms) | 42.471 | 59.131 | 207.840 |
| 650, loop time (ms) | 73.349 | 56.277 | 242.668 |

For this fixture, copying avoided external finalizer delays with eight replies
retained. With all 650 retained, external storage used less memory. Copying
was within 2% of the JS Buffer's sampled peak PSS in both cases. One run per
configuration cannot establish a repeatable advantage over Buffer. Keep
compute and storage decisions separate; neither path is enabled for Copilot.
