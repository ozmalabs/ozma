# W6 qualification run

Scope: [tiered intent I0–I3](../../../docs/ozma-web-client-intent-tiering.md#measurement-and-first-experiments), local cooperating service only. The baseline is the existing [site](../index.html). The two Rust clients must use the same `/history` and `/events` responses. The Discord login measurement, standalone corpus and JS runtime comparisons are outside this decision.

## Decision criteria fixed before B/C

1. Measure seven fixed backgrounds with the fixture as the eighth tab. Per topology, require median savings on eligible release above the largest absolute difference from six paired A/A windows before pursuing memory savings. A closed page gives an upper bound before adding the cost of a view.
2. Require independent offline semantics, a rejected wrong-answer canary, parity on every ledger row, no forbidden effects and no stale dispatches. Models and CLI tests alone cannot qualify the interactive client.
3. Compare A (ordinary browsing with B2), B (native plus retained page), C (native with cold avoidance or eligible warm release) separately per implementation, lifecycle and sequence. Six A/A pairs precede six matched permutations, 30 minutes per arm. Keep handoffs and unsupported work in the denominator. Confirm a winner for three hours under pressure and restore.
4. Require C integrated PSS savings beyond the worst absolute A/A difference in at least five blocks of six including mixed use. Separately require p95 channel-switch improvement beyond A/A variation in five of six for a speed claim. Both require no regression outside A/A variation for median completion, p95 input and energy, plus the [parent targets](../../../docs/ozma-web-client-plan.md#proposed-performance-targets-not-measurements). Missing measurements and short runs are inconclusive. Stop expansion if C loses after handoff.

## Baseline and integration checks

The [contract suite](contract/README.md) passed seven tests. Two origins and profiles isolate synthetic tenants because the original site hard-codes `demo` on the wire. A held-out revision, membership, empty/denied states and server effects matched the oracle. The Linux seccomp negative control denied socket and connect; strace saw zero network calls during replay. An otherwise valid payload with the wrong tenant's content passed local validation and failed the independent oracle. Authorization therefore remains a server conformance dependency.

Run from this directory with system Python, Playwright and the built pilot binaries:

```sh
cargo test --offline --manifest-path ../rust/Cargo.toml
python3 ../verify.py
python3 ../verify.py --executable "$HOME/.cache/ms-playwright/chromium-1255/chrome-linux64/chrome"
python3 ../heldout.py
python3 ../heldout.py --executable "$HOME/.cache/ms-playwright/chromium-1255/chrome-linux64/chrome"
```

Firefox 146.0.1 and Chromium 159.0.8154.6 passed the five-state, four-request workflow, negative response controls and offline replay in both CLI modes. The local chromium-1208 full executable closed during verification twice. Hardware energy (`intel-rapl:0/energy_uj`) was unreadable as the test user. Treat energy as unknown.

Both browsers also passed B-first held-out prediction, duplicate abstention, heartbeat exclusion and changed-row evidence invalidation. [Chromium's ledger](ledger/results/browser-only.json) passed 82 browser checks. The [separate Rust history study](../discord_bench/native/README.md) matched 9,378 viewport cases at 2.50 MiB final optimized PSS versus 23.69 MiB eager. That number excludes a graphical shell, browser and service integration; it cannot be substituted for a W6 arm.

`inflight.py` holds a real HTTP response after dispatch, sends disable to the interactive binary, releases the server and tries another read. It checks the reply stream and server request log, not pixels. The four dispatch boundaries are initial read, pagination, event delivery and channel switch. The 150 ms grace interval allows the input reader to see disable; this does not exhaust all possible thread interleavings.

```sh
cargo build --offline --release --manifest-path view/Cargo.toml
NO_AT_BRIDGE=1 xvfb-run -a python3 inflight.py >inflight.json
python3 ledger/ledger.py --output ledger/results/integration.json
xvfb-run -a python3 ledger/handoff.py --confirm-handoff --output ledger/results/handoff-integration.json
```

The [interactive Rust clients](view/README.md) passed [eight disabled-in-flight trials](inflight.json) and [100 handoff checks](ledger/results/handoff-integration.json) across both channels and modes. Full navigation uses a separate test bridge after explicit confirmation. The GTK window alone cannot launch the site. No AT-SPI bridge is needed for the in-flight protocol test; the separate integration ledger uses a private accessibility bus.

## Disposition: keep ordinary browsing available

### Headroom before adding the native view

[Headed Chromium](headroom/README.md), seven fixed background tabs plus W6, six A/A and six release pairs per topology. Positive values mean savings in three-second windows.

| Topology | Largest absolute A/A (MiB·s) | Median release saving (MiB·s) | Above noise | Decision |
|---|---:|---:|---:|---|
| Cross-site | 18.724 | 23.979 | 5/6 | Compare typed views diagnostically |
| Same-site | 30.779 | 15.610 | 1/6 | Stop |

Closing the cross-site fixture freed about 8 MiB on average over the median window, before paying for GTK. The separate B2 run passed 19 checks including real Chromium freeze, discard and fresh restore. It retained dirty and unknown pages. A single discard went from 484.86 to 472.37 MiB and restored to 480.52 MiB.

### Correctness and timing boundaries

[All 240 five-second arms](matched/results/cross-site/summary.md) finished, with 959/959 attempted workflows completed. The mean paired difference in steady median PSS for C versus A ranged from 7.8–13.0 MiB saved across mixed scenarios and 14.0–28.6 MiB across read-only scenarios. Retaining the page in B added 6.0–8.4 MiB in mixed use. These are short diagnostics; missing energy, native paint, incomplete recovery and the short duration preclude promotion. No 30-minute or three-hour run followed.

The [real GTK recovery run](recovery/results/interactive-report.json) passed 22/22 cases: eleven per mode, including failed reads, duplicate cursor, sequence gap, malformed or oversized input, delayed disable, restore failure and fresh interaction. The original E2 control results remain unchanged. Protocol responses and server counts do not prove pixel-level behavior or cover every tenant transition.

- [Integration ledger](ledger/results/integration.json): 486 checks passed after correcting focus and AT-SPI roles. The ten remaining unverified observations cover polite/atomic status announcements across five states in each mode. A description string cannot establish actual assistive technology announcements.
- [E2 recovery](recovery/results/e2-report.json): 85/100 passed. All 15 failures occurred in the unmodified browser fixture. The page drops focus to the body, accepts extra fields and oversized JSON, and permits late completion without a timeout state. Firefox also retried a dropped connection. Matching ordinary focus behavior in the parity ledger can still violate the stricter recovery requirement for a safe keyboard target. The 19 policy-model and 20 recovery-harness cases cannot establish client integration.
- [Short A/A run](matched/results/diagnostic/summary.json): six pairs of five-second Chromium windows for the mixed cold sequence, 48/48 tasks. Median of arm median PSS 398.1 MiB, largest absolute paired median difference 24.1 MiB and integrated difference 119.4 MiB·s. These short windows are diagnostic only. Native JSONL completion is not a compositor paint timestamp.
