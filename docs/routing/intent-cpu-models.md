# CPU models for routing intent (2026-12-28)

The [executed CPU benchmark](../../scripts/intent_cpu/README.md) compares the
five downloaded models below with Ocelot's native grammar and the packaged
[MiniLM preview](intent-entry-preview.md). Only MiniLM ships in Setup.
Keep a useful offline path on the client
even if the controller is a small board or unreachable. Require a current graph
before resolving a proposal. Nodes handling input and media need no model.

## First experiment: Ocelot with an off-the-shelf model

Keep the bundled browser preview. For local desktop mapping, test a narrow
Ozma routing seed on Ocelot's Rust engine before training or bundling a larger
model. The existing `OcelotCognition` adapter in `controller/cognition.py` calls
an authenticated HTTP service with a media-oriented schema. It does not provide
the embedded offline routing path. Measure packaging and startup cost separately.

1. Give Ocelot a read-only snapshot of visible devices, current routes and
   available intent profiles. Preserve the user's words and mention spans.
2. Use MiniLM to suggest interpretations. Express routing constraints as seed
   rules and use Ocelot's admissibility grammar to generate candidate proposals.
   Require positive evidence for control. If a requested operation is unavailable,
   report that limitation; never substitute a more permissive operation.
3. If wording remains unresolved, optionally ask Decision 2.0 Kai a narrow
   question about the clause, such as which device “without input” applies to.
   Permit “unclear”. Ask the user when the missing information is a preference
   or an ambiguous device identity. Ozma retains final validation and approval.

Replay identical inputs and graph snapshots with MiniLM alone, MiniLM + Ocelot,
GLiNER2.5 Small + Ocelot, then add selective Kai calls. Use the same Ozma
validator throughout. Include “watch Atlas while controlling Vega”, its reverse,
and a graph where Vega lacks input. Score bindings and exclusions before and
after validation. Record the fraction invoking Kai and total CPU time,
including the Rust engine. This tests whether the extra runtime earns its cost.

## Candidate packs

These repositories list Apache-2.0. Sizes are decimal MB of weights, excluding
the runtime, working memory and context. Dates are repository creation months
for the specified artifacts. These are alternatives; install only what adds value.

| Repository | Model and format | MB | Question to test |
| --- | --- | ---: | --- |
| All installs, including low-memory clients | Existing all-MiniLM-L6-v2 INT8 ONNX + rules | 23 | Can common single-device requests be previewed while typing? |
| Aug 2026 | [GLiNER2.5 Small](https://huggingface.co/fastino/gliner2.5-small-v1) 74M FP32 | 296 | Can English entity, relation and attribute extraction preserve per-device constraints? Test full CPU reference before exporting. |
| Oct 2026 | [Decision 2.0 Kai](https://huggingface.co/onnx-community/Decision-2.0-Kai-0.6B-ONNX) Q8 ONNX data | 610 | Can multiple typed questions resolve roles in one pass? The [401 MB Q4 GGUF](https://huggingface.co/vllm-sr/Decision-2.0-Kai-0.6B-GGUF) documents a special runtime. |
| Oct 2026 | [GLiClass v4 Edge](https://huggingface.co/knowledgator/gliclass-v4-edge) Q8 ONNX | 647 | Can instruction-conditioned scoring of Ocelot's proposed interpretations beat Kai? |
| Nov 2026 | [BotPsy 0.8B](https://huggingface.co/qvac/BotPsy-0.8B-GGUFs) Q4_K_M | 529 | Does tool-call generation recover requests missing from the candidate set? Measure thinking-mode cost; published GGUF results used H100s. |

Verify the full extraction path: the GLiNER2.5 Small LiteRT port documents
entity spans only. Kai's ONNX CPU comparison covers 11 questions and checks
numerical agreement, not routing quality. Test native CPU and browser WASM
separately. For a larger generative comparison, [LFM3 1.7B](https://huggingface.co/LiquidAI/LFM3-1.7B-GGUF)
QAD Q4_0 is 1,050 MB. Review [LFM Open License §5](https://huggingface.co/LiquidAI/LFM3-1.7B-GGUF/blob/main/LICENSE)
before distribution: commercial use has a $10M annual revenue threshold.

Prefer ONNX Runtime where supported. Pin compatible CPU builds for GGUF trials. Verify each architecture,
chat template and schema on each target. Run on the user's machine with an
explicit local integration; browser Setup currently keeps text in the browser.
Sending prompts to a separate controller would require a visible opt-in.
Offer optional installs and offline import with pinned revisions, signed manifests,
size and hash checks, license/notice files, atomic activation and rollback.
Recommend an installed pack using available memory and a timed local trial during
streaming. Allow override. On failure retain the bundled preview and rules; never
silently download or fall back to a cloud service.

[MOBIUS-1 Flash](https://huggingface.co/vllm-sr/mobius-1-flash-INT4)
is interesting for scoring many candidate routes in one pass. Its 9B decision
model has a specialized runtime; the published 6.4 GiB INT4 figure and latency
are GPU results. Revisit after demonstrating a supported CPU path and measuring
resident memory and latency. Borrow the decision pattern now: ask which known
intent fits and which requirements are excluded or unresolved.

## Local probe

Verified packaged hashes with `npm run verify:intent-assets` in `controller/ui`.
Model, vocabulary, config and WASM assets total about 34.4 MB. Ran the TypeScript
preview in Node 20.5.1 with local file loading, single-thread ORT WASM, Ryzen 9
5900X, the four descriptions from `controller/routing/intent.py` and devices Atlas
and Vega. Initial request including candidate setup took 537 ms; median of 18
subsequent calls was 10 ms. This excludes browser startup and UI debounce.

For a second pass, replaced Atlas and Vega with “the remote computer” only in
the query passed to `embed`, preserving original target resolution and thresholds.
Each cell counts matching intent and target across the three phrases in its row.

| Expected | Phrases | Current | Substitution |
| --- | --- | ---: | ---: |
| control | Send keyboard and mouse to Atlas; Use my keyboard on Atlas; Move my mouse to Atlas | 0 | 3 |
| preview | Show a thumbnail of Atlas; Give me a quick preview of Atlas; Let me glance at Atlas | 0 | 1 |
| observe | Watch Atlas without controlling it; Monitor Atlas read only; I want to see and hear Atlas | 1 | 2 |
| desktop | Open a full remote desktop on Atlas; Work interactively on Atlas; Show Atlas and let me type | 0 | 2 |

All misses were abstentions. These are illustrative labels for a small hand-written
probe. Crucially, substitution changed “Do not control Atlas” from abstention to
`control` on Atlas. “Watch Atlas while controlling Vega” yielded `observe` with
no target after substitution. Do not ship substitution alone or lower thresholds
based on these results.

## Minimum mapping contract and evaluation

1. Resolve mentions against the current graph. Keep original spans for binding.
   Test entity normalization alongside explicit handling of negation, conflicting
   clauses, missing devices, duplicate names and unsupported constraints.
2. Constrain proposals to available intent names, mention references, requested
   and excluded media/input, and unresolved fields. Include an abstain option.
   Example: “Watch Atlas without controlling it” suggests `observe`, Atlas,
   HID excluded. “Watch Atlas silently” needs clarification if the only matching
   profile includes audio. Never silently discard a constraint.
3. Let the resolver bind IDs, check permissions, capability and route feasibility,
   and render a reviewable plan. Revalidate on confirmation. No model writes
   graph edges or activates a session. Discard stale previews on edits.
4. Compare rules, current preview, improved preview and each pack on held-out
   phrases with unseen device names. Score exact operation + endpoints + constraints,
   abstentions and incorrect grants of control separately. Require zero control
   suggestions on the view-only and prohibited-control regression set. Measure
   cold start, warm p50/p95, peak memory and impact on input latency and dropped
   frames while streaming. Promote a pack only if it improves complete proposals
   without increasing unsafe suggestions. No GGUF candidate has passed this yet.
