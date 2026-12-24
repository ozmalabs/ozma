# Ozma JS: execution and release gates

The Linux preview targets the official JavaScript distribution of Copilot
0.0.369. The standalone 1.0.129 executable cannot be passed to this runner as
JavaScript. The user must be able to reproduce the comparison from the same
application files. A new application hash requires a new review.

## Execution boundary

1. Extract syntax with Ozagia offline. Rust records the reviewed entry hash,
   module imports and operations. A member named `basename` or `dirname` alone cannot
   establish which function runs. Never authorize a rewrite from that name.
2. Check the pinned entry and explicit policy before starting the application.
   Select the adapter only in a controlled demo. An unknown application, a
   disabled policy or absent component must leave the compatibility path
   available. No automatic restart or redispatch after an application error.
3. The Rust host embeds Node/V8 for ESM, CommonJS, event scheduling, built-ins,
   workers and object identity. Keep the entry bytes and imports unchanged.
   Adapt the POSIX path module in the demo process. This is a process-wide
   binding shared by importers, not per-call-site code generation. Function
   identity, reflection and stacks can differ. No application-wide equivalence
   follows from identical `--help` output.
4. For the narrow fast path, read the original string as bounded UTF-16 units.
   Find a range without interpreting backslashes or normalizing Unicode. Return
   a JS string owned by V8. Keep no argument references or user data. Delegate
   suffixes, invalid inputs and out-of-budget values to the original API.
   Compare unusual inputs and exceptions against the embedded engine itself.
5. Attribute direct application calls separately from total native calls.
   Diagnostic stacks are expensive and may contain sensitive paths. Collect
   counts only in a separate run, never in a timing comparison.

The initial candidate was `basename`. A diagnostic on the compatibility engine
found one indirect basename call during help and version startup. Of 27 dirname
calls, nine came directly from the entry file. Qualify both operations under
`posix-path-v1` and report direct hits by operation. Treat the POSIX double
slash root and invalid/surrogate-containing strings as explicit test cases.

## Evidence and decision

`--disable` disables the native path adapter. `--low-memory` independently
requests `--optimize-for-size` on the embedded V8 runtime for the pinned
application. Neither option changes the JS file. Keep the size policy opt-in:
the [six matched terminal pairs](residency/results/copilot_pty.json) ended at
the unaccepted confirmation screen. Median paired settled PSS was 31.4 MiB
lower and median paired startup latency 55 ms higher. These trials predate
dispatch integration. Compare all four configurations before extrapolating.

The [pinned application graph](graph/report.json) returned 16 trees for
25,286,481 JS bytes. Two trees contain errors, including six error nodes in
the main bundle. The package has 42 binary/wasm boundary assets. The static
whole-file gate approved zero files and zero entry closures. Keep all three
entries on the compatibility engine. Only the independently tested POSIX API
binding may be nominated for this experiment; the graph cannot establish
equivalence for arbitrary code inside either bundle.

| Question | Required evidence |
|---|---|
| Does the application run? | Original entry hash, same help/version bytes, real terminal redraw and clean exit. |
| Did Rust execute? | Loaded addon and measured calls, separated from selector output and module loading. |
| Did Copilot directly call it? | Immediate caller belongs to the pinned JS entry. Report unknown if unsupported. |
| Is it faster or smaller? | Matched disabled/enabled runs, complete process tree, startup costs, overhead, repeatable benefit beyond noise. |
| Does history residency apply? | A verified owner can release the original representation while preserving all future observations. An independent fixture cannot establish this. |
| Is a live preview safe? | Supported account and provider path, cancellation, approvals, tools, recovery, compatibility with updates and an independently validated runtime distribution. |

Keep native placement opt-in even when dispatch works. The string round trip
can cost more than the original operation. Never infer that Rust owns the
JavaScript heap, or count mapped history alongside a retained eager copy as a
memory saving. The source demo excludes the application and runtime binaries.
