# Ozma JS — Linux x86-64 experiments

[J12: terminal memory and lifetime](j12/README.md) investigates the cost of
the size policy separately from the two source previews below.

## RC2 — fixed local conversation

[Conversation source archive](conversation/ozma-js-conversation-source.tar.gz)
· [Instructions](conversation/README.md) · [Extracted-build evidence](conversation/release-check.json)

SHA-256: `e847bf1d3b10216b2ecce9a01e6a8965d73eca007630bccac75080fa1b5a9137`.
Two builds produced identical source archives. All eight extracted-build
combinations of official launcher/direct entry, path dispatch on/off and V8
size policy on/off returned exactly the fixed local reply. This release uses
Copilot 1.0.63 and embedded Node 24.22.1. It does not support arbitrary input
or a live account. The earlier preview below is a separate terminal demo.

The [Node 24 single-prompt comparison](conversation/controls/loader24/README.md)
completed 16/16 trials, four balanced blocks on a shared Linux host. Median
sampled peak process-tree PSS was 266.7 MiB disabled, 266.4 MiB with dispatch,
236.5 MiB with only V8 size policy and 236.4 MiB with both. Corresponding
median wall times were 1,382, 1,442, 1,627 and 1,510 ms. The roughly 30 MiB
difference tracks V8 policy. This sample does not show a separate memory win
for path dispatch or establish a long-session performance benefit.

### Continuous terminal comparison (separate from RC2's one-prompt demo)

The [100-turn Node 24 experiment](session/newer/results/engine24_summary.json)
used the official 1.0.63 loader without native path dispatch, 1,000 synthetic
code lines per turn and a million-token prompt ceiling. One run per policy:

| V8 policy | Sampled peak PSS | Last-turn PSS | Sampled peak RSS | Elapsed |
|---|---:|---:|---:|---:|
| Default | 957.3 MiB | 826.1 MiB | 1,002.9 MiB | 93.17 s |
| `--optimize-for-size` | 461.9 MiB | 430.5 MiB | 511.4 MiB | 182.80 s |

Each run printed 100/100 expected markers, completed one additional
compaction request at zero-based turn 62 and exited cleanly via `/exit`.
Request lengths, response lengths and marker checks agreed on all 100 rows.
This does not test summary quality. Peak PSS fell 51.7% while elapsed time
rose 96.2%; keep size mode opt-in. The earlier 650-turn runs timed out
under a different engine and context limit and remain unqualified.

## Source preview

The [source archive](ozma-js-preview-source.tar.gz) targets Linux x86-64 with
Python 3, npm, Rust/Cargo, g++, binutils and libseccomp. From a new directory:

```sh
tar -xzf ozma-js-preview-source.tar.gz
cd ozma-js-preview/preview
bash build.sh --online
bash demo.sh --out out --version
bash demo.sh --out out --interactive --low-memory
bash demo.sh --out out --interactive --disable
```

Build requires network access for pinned dependencies. CLI execution runs in
a disposable home with network restrictions. The PTY driver resizes and exits
automatically before folder approval. There is no sign-in or chat in this demo.
See [packaging details](preview/README.md). Removing the extracted directory
removes the local build. No installed Copilot command is replaced.

The Rust [selector](selection/README.md) checks the embedded graph and entry
pin. The [dispatch adapter](dispatch/README.md) handles eligible POSIX path
operations on the main thread, using an 8,194-byte fixed UTF-16 scratch buffer.
Other JS executes in embedded Node/V8. Stats count calls from all importers;
direct application attribution requires a separate diagnostic. `--disable`
turns off dispatch. `--low-memory` sets the V8 size policy independently.

### RC1 evidence

- [Rebuild](release-check.json): 61 source files, identical SHA-256 across
  two archive builds. A fresh extraction on this host built all three Rust
  components and ran nine combinations of flags and workloads.
- [Integrated run](qualification/results/qualification.json): direct,
  disabled and enabled modes agreed on help/version bytes. Both negative
  controls stayed on the compatibility path. The untimed help trace counted
  28 native operations, nine directly from the entry (all dirname).
- [Rendered PTY comparison](qualification/results/rendered_terminal.json):
  with stats off and the same empty work path, enabled, disabled and combined
  modes had identical raw streams, text, styled cells, cursor, margins and
  modes at 120×40 and after resizing to 100×32. The earlier test used separate
  work paths and attribution output; its raw bytes differed. This comparison
  covers the trust screen and exit, not subsequent interactions.
- In three pairs, dispatch increased peak process-tree PSS every time.
  Median enabled versus disabled peaks were 214.6 vs 199.3 MiB for help
  and 220.3 vs 203.5 MiB for the terminal. Other jobs were running and shared
  pages can affect PSS. This demonstrates dispatch, not a memory advantage.

### Packaged terminal results

[Four balanced blocks](residency/results/factorial.json), 16 launches of the
extracted archive. Measured at the trust screen after two seconds, all trials
passed network restriction, addon mapping, redraw, clean exit and identity checks.

| Mode | Median PSS (MiB) | Median RSS (MiB) | Median time to prompt (ms) |
|---|---:|---:|---:|
| `--disable` | 238.69 | 245.31 | 2853 |
| Dispatch | 253.84 | 260.46 | 2863 |
| `--disable --low-memory` | 207.50 | 214.09 | 2908 |
| `--low-memory` with dispatch | 206.04 | 213.51 | 2935 |

The baseline here is the embedded host. The median paired reduction for the
combined mode was 32.7 MiB with 84 ms added to startup. The size policy alone
accounted for 31.3 MiB. Dispatch alone added 15.1 MiB. The small difference
between the two low-memory modes is uncertain (one large file PSS outlier).
Use `--disable --low-memory` to isolate V8; use `--low-memory` to demonstrate
Rust dispatch as well. These numbers do not describe conversation memory.

See the [execution design](DESIGN.md) and [application graph](graph/README.md).
The static gate permits no whole-file replacements. The [session boundary
tests](session/README.md) verified the real 0.0.369 trust prompt, decline,
resize, clean interruption and help topics under Node, Bun and the embedded
host. That version has no documented account-free local provider. The 650-turn
[residency experiment](residency/README.md) uses a separate owned workload.

The [1.0.63 follow-up](session/newer/README.md) independently ran one prompt
with a synthetic loopback response. The direct `index.js` worked in the
embedded host; its npm loader requires Node 24, and ACP requested sign-in.
The 0.0.369 selector does not authorize dispatch for this newer entry.
See the [conversation qualification](conversation/README.md) for the distinct
1.0.63 profile, attribution requirements and release boundaries.

## Original compatibility-only control

Run `bash demo.sh` from this directory with npm, Cargo, a C++ compiler and Linux build tools. The script downloads pinned packages with install scripts disabled, verifies the entry and shared library, builds in temporary storage, and opens the original Copilot 0.0.369 terminal in an empty directory with a disposable home. Resize, then press Ctrl+C twice. Use `bash demo.sh --version` for the noninteractive smoke test. No GitHub software is included. Check the package's pre-release terms before use.

This is a startup demo only. Do not sign in, approve tools, or use private data. Proxy settings and a temporary home are not a network sandbox. The old JS release and third-party libnode build have not been qualified for account access. The current standalone 1.0.129 application is outside this demo.

The [Rust host](host/README.md) calls `node::Start` in-process. Node/V8 still executes all application JS. No graph substitution or residency optimization is active. [The PTY comparison](comparison.json) checks executable identity, resize, confirmation, two interrupts, clean exit and unchanged source. Startup PSS is one process sample per host, not an application benchmark. [Host checks](host/results/gate.json) include ESM, workers, fork and process tracing.
