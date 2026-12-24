# J14 · Default repeatability and placement eligibility

**Decision: keep RC2 unchanged.** Both new default captures completed 650
turns and 651 provider calls each. Each report passed individually. The
[strict D1/D2 comparison](capture/results/audits/D1_D2.json) failed on the
same request as J13. The [six-pair analysis](repeatability/results.json)
reproduced two distinct sequences of recorded context metadata:

| Default runs | Messages at turn index 601 | Direct assistant IDs | Request bytes |
|---|---:|---|---:|
| A1, D1 | 133 | 535–600 | 3,882,731 |
| A2, D2 | 135 | 534–600 | 3,937,876 |

A1/D1 and A2/D2 matched across all 651 records. Each of the four other
default pairs differed only at request index 602 (turn index 601). The
ordered prompt IDs matched, but assistant marker 534 was absent in A1/D1.
The records matched again at index 603. Each run had 587 calls with quoted
markers; these were preserved separately from direct assistant content.
The two archived fixed runs matched each other. Four default trials cannot
establish a population rate, and the observed split does not identify a cause.

From `j14/`, run `python3 -B -m unittest discover -s capture -p test_repeats.py`
and `cargo run --release --offline --locked --manifest-path repeatability/Cargo.toml -- ../j13/capture/results capture/results`.
The comparator's success means the evidence was valid, not that every pair
matched. See [capture](capture/README.md) for the original environment and
[repeatability](repeatability/README.md) for validation and interpretation.

J13 observed two histories under default settings. The first default run
omitted assistant marker 534 one request earlier than the second. The two
fixed runs matched the second default. [J13 evidence](../j13/README.md)
does not identify the cause or establish the frequency of this difference.

## Frozen comparison

Add two sequential default runs D1 and D2 using the same diagnostic capture.
Compare the four default runs A1, A2, D1 and D2 in all six combinations.
Those pairs share observations: the unit of replication is a run. Preserve
all differences, failures and incomplete observations. Treat B1 and B2 as
descriptive references. Record role, order, ambiguity and request lengths
separately; matching marker IDs do not prove matching message bodies.
Do not use instrumented runs to estimate performance.

From this directory run `python3 -B verify_reference.py` with Python 3,
Cargo and the locked J12 timeline and J13 compare dependencies cached.
It checks all four archived context hashes, rebuilds both offline validators
in a temporary directory and compares their full JSON outputs to the saved
results. Success requires reproducing the A1/B1 rejection and A2/B2 pass.

## Placement scope

The owned fixture permits an exact source contract and engine-owned output.
Application eligibility is a separate question. A synthetic result cannot
authorize a Copilot substitution. RC2 and its default remain unchanged.

The [application inventory](inventory/README.md) examined 37,427 functions
across the pinned npm loader, index and app bundles (9,921,703 bytes). None
contained the reviewed reply format. The app bundle had four parser errors;
raw byte checks also found no contiguous `ENDREPLY` or `const record_`.
The provider builds the synthetic replies outside Copilot. This screen does
not cover dynamically assembled equivalents or other potential operations.

The [owned placement](placement/README.md) matched all 650 output hashes
between default JS and opt-in Rust with V8-owned strings. The publication
checkout reproduced the native report byte-for-byte. The selector requires
the reviewed graph, source, executable, library, ABI and addon pins plus two
bounded integer inputs. The fixture covers 60 boundary cases, 31 invalid
calls and a fault after one real dispatch with no retry. It demonstrates
selection and fallback under trusted inputs, without authorizing application
placement or measuring speed.
