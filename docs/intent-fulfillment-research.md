# Intent fulfillment: precedents and SDK design

See also [voice, intent and attention gaps](voice-intent-attention-gap-review.md)
for a comparison of science fiction, assistant product promises, and HCI
research with acceptance cases for the next interaction slice.

Ozma needs a discoverable answer to “what outcomes can this resource help
fulfill, and how?” Shared transport compatibility is only one part of that
answer. Frigate, a camera and Jellyfin can all provide video; only some of
their operations can supply a current view of a particular door. This is a
design assessment, not a change to the SDK's normative contracts.

The first [draft declaration](../sdk/spec/prose/core/fulfillment-declaration.md)
is available to the voice terminal as `fulfillment` registrations. A configured
`intents` entry has `phrases` and a typed `intent` with `scope`, `outcome`,
`subject`, `evidence`, optional `destination` and optional `source`. Each
registration supplies its provider and exact operation; the terminal uses
an operator-configured allowlist and tries eligible registrations in order.
`personal_phrases` and `correction_phrases` map exact phrases to intent keys,
with stated mappings taking precedence over configured correction evidence.
These local configuration maps do not learn from speech or identify speakers.

The runtime pilot binds `frigate.view`, `camera.view` (local RTSP restream),
`jellyfin.play`, and `home-assistant.state` under the local
`ozma.voice-local` contract, revision `1`. Verified live playback with
registered Frigate and Jellyfin intents; use fixtures for provider
substitution and fixture power. Advancing frames are not evidence of a
bounded camera-to-display delay. Workflow updates have an in-memory run ID
and sequence, with optional private SQLite update receipts (`workflow_journal`).
The foreground Seerr watcher can publish Radarr queue blockers and download
ETAs when `seerr.radarr_origin` and `OZMA_RADARR_API_KEY` are supplied. The
queue is not evidence of a source search returning no results. The watcher
can be recovered with `--resume-watches` when `pending_movies` names a
private local SQLite database. Recovery polls Jellyfin without resubmitting
an acquisition. Playback is claimed before dispatch; a crash during dispatch
can leave the outcome unknown and recovery does not replay it. With
`seerr.watch_external_requests` enabled the worker also follows new Seerr
movie requests belonging to the configured user, starting from a saved cursor.
`seerr.autoplay_requested_movies` opts those requests into playback within
the original request's window, on an idle display. Keep this worker running
under the local operator account; paused intervals do not extend the window.

Configure `correction_store_path` and explicitly select a terminal profile
with `--profile`. `--correct-to INTENT` records a spoken phrase as evidence
for that configured intent. `--list-corrections` and `--forget-correction
PHRASE` inspect or remove it. Counts break ties only when one interpretation
has stronger support. The profile selector assumes a trusted local operator.

Third-party catalogues can be bound via `catalogs` entries with `provider`,
`endpoint`, and `destinations`. A trusted adapter implements `POST /search`
(title, kind, destination) and `POST /play` (opaque reference, scoped subject,
destination). Only offers marked `included` can autoplay. An optional
`catalog_receivers` entry restricts codec and dimensions per destination.
This interface still requires an authorized catalogue and receiver adapter
for each actual subscription.

For planning, the optional `planners` array registers scoped offers accepted
by the SDK planner-offer schema, with `operation` pinned to
`ozma.planner-local` revision `1`. The terminal supplies `declared-order`
and `provider-order`. With several eligible bindings, it tries permitted
offers in configured order and dispatches only an unexpired proposal from
the permitted projection. Without an explicit planner list it uses declaration
order. Single admissible bindings dispatch directly. Other operation
implementations can be bound through the resolver's planner-handler map. To
opt into an HTTP planner, register an offer using `ozma.planner-http` revision
`1` and bind its ID in `planner_endpoints` and `planner_providers`; the
latter lists provider names that planner may see. Only enable trusted
endpoints in this local operator scope.

## Deployed patterns and standards

| Precedent | What it exposes | What to reuse in Ozma, and where it stops |
|---|---|---|
| [Apple App Intents](https://developer.apple.com/documentation/appintents), [Home Assistant intent handlers](https://contributors.home-assistant.io/core/internals/intents/) | Typed actions or intent names, typed entities or slots, and a binding that executes the action. Siri, Shortcuts and Assist are examples of ways to invoke them. | Separate interpretation from typed target resolution and dispatch. An app shortcut or handler is not, by itself, a cross-provider proof of equivalent outcomes. |
| [ONVIF profile overview](https://www.onvif.org/wp-content/uploads/2022/04/onvif-profile-feature-overview.pdf) | Separate capability sets for video streaming (T), edge recording and retrieval (G), and analytics metadata and events (M), with mandatory and conditional features. | Closest camera precedent: discover and qualify each role independently. A live-view capability does not prove history coverage, and neither proves that two bindings depict the same door. |
| [W3C Web of Things Thing Description 1.1](https://www.w3.org/TR/wot-thing-description11/) | Properties, actions and events, typed data, semantic annotations, and forms describing protocol operations. | Good adapter input for discoverable affordances and binding. Add Ozma outcome semantics and evidence where an affordance only describes an interface. |
| [ROS 2 Actions](https://design.ros2.org/articles/actions.html) | Discoverable named and typed actions with goal IDs, goal acceptance, progress feedback, cancellation, and final results. | Model accepted, progressing, and completed separately and correlate them. A provider's final result is scoped to its action, not automatically to the larger user's goal. |
| [Kubernetes Gateway API implementation conformance](https://gateway-api.sigs.k8s.io/docs/implementations/list/) | Multiple implementations of versioned resource and feature contracts, with conformance reported by profile and feature. | Qualify substitution by feature, not just schema or provider name. A declarative infrastructure controller's ongoing reconciliation is not the default lifecycle for a one-shot human request. |
| [RFC 9315, Intent-Based Networking](https://www.rfc-editor.org/rfc/rfc9315.html#section-5) | Distinguishes intent ingestion, translation and orchestration from monitoring, assessment, and corrective action; explicitly calls for capability exposure. Informational RFC. | Carry an explicit outcome through planning and independently assess it. Reuse Ozma's temporal model to distinguish one-shot, bounded and standing intent. |
| [SDP offer/answer, RFC 3264](https://www.rfc-editor.org/rfc/rfc3264.html) | Common media formats and stream parameters negotiated by communicating peers. | A useful analogy for the carriage layer: negotiating compatible video says nothing about what its frames depict or whether they are live. |

## Semantic service and planning references

- [OWL-S, W3C Member Submission](https://www.w3.org/submissions/OWL-S/)
  separates a discovery profile (what the service does), a process model
  (how it behaves), and grounding (how messages get sent). This maps closely
  to an Ozma fulfillment declaration, service contract and binding. Reuse the
  separation without making OWL or a reasoner a prerequisite.
- [WSMO, W3C Member Submission](https://www.w3.org/submissions/WSMO/#capability)
  separates user goals from capabilities and distinguishes information
  preconditions/postconditions from conditions and effects in the world.
  This is especially important for Ozma: returning `accepted` is a change in
  what we know, while a lamp turning on or frames appearing are effects.
  Where vocabularies differ, use explicit qualified mappings, as WSMO uses
  mediators. These submissions are historical designs, not W3C Recommendations.
- Ghallab, Nau and Traverso, [*Automated Planning: Theory and Practice*](https://projects.laas.fr/planning/aptp/),
  gives the vocabulary of actions, preconditions, effects, time and resource
  constraints. Start with declared compositions and bounded checks; the model
  need not commit Ozma to unrestricted planning over every available action.
- Lucy Suchman, [*Human–Machine Reconfigurations: Plans and Situated Actions*](https://cambridge.org/core/journals/natural-language-engineering/article/humanmachine-reconfigurations-plans-and-situated-actions-2nd-edcambridge-uk-cambridge-university-press-2006-isbn10-052167588x-isbn13-978-0521675888-326-pages/E4490956F1991C9B72E0B12B2C924BD0),
  is a counterweight to treating a plan as a complete account of a person's
  situation. Preserve the request and its context; recheck relevant changes
  and ask only when ambiguity would change the result or its consequences.
- Don Norman, [*The Design of Everyday Things*](https://jnd.org/books/the-design-of-everyday-things-revised-and-expanded-edition/),
  is useful for the attention side: the person needs to understand what
  happened relative to their goal. “The request is in; the movie is not ready”
  conveys a different outcome from “Playing.”

## Combine these in the SDK

1. **Outcome profiles** define typed requirements and what evidence can
   satisfy them. Define semantics such as subject, live versus recorded,
   source time, coverage, and presentation separately from codecs and ports.
2. **Scoped fulfillment declarations** identify which requirement a node can
   satisfy or contribute to, for which subjects and conditions. Point to the
   exact [service contract and operation](../sdk/spec/prose/core/service-contract.md)
   or qualified composition. Declare prerequisites, material effects, and
   evidence or progress the operation can supply. Existing service contracts
   retain responsibility for invocation and provider outcomes.
3. **Resolution and admission** select a qualified [planning service](../sdk/spec/prose/core/intent-planning.md)
   when planning is needed, then validate its proposal independently. Find
   semantic matches before constructing routes, and check that each contribution preserves the required meaning across
   conversions. Apply [Fabric assurance](../sdk/spec/prose/core/fabric-assurance.md)
   and Control to discovery and effects, then rank eligible routes according
   to cost, quality, latency and preferences. Keep unsupported, unknown and
   denied distinct without disclosing restricted resources.
4. **Execution and attention** capture goal-correlated provider feedback and
   separately assess the original outcome. Use temporal intent and attention
   to decide whether to report a blocker, ask for consent, offer a reminder,
   or confirm fulfillment. A provider operation cannot extend a user's timing
   or permission merely by remaining pending.

### Multi-stage fulfillment and streamed replies

One intent can outlive the initial answer. Compose stages such as resolve a
movie, request acquisition, observe download progress, verify availability,
and present playback. Publish [correlated updates](../sdk/spec/prose/core/attention.md#progress-blockers-and-final-outcomes)
as those stages produce evidence; do not block the first answer on completion
or make the conversational stream itself own the background work.

For example, after Seerr accepts a request, say “I've requested it. I'll give
you an estimate when I have one.” Say “I'm downloading it now” only when a
transfer is observed. When the provider supplies a fresh ETA, send a second
update: “The download should finish in about eight minutes.” Say “ready to
watch in eight minutes” only if the estimate includes any remaining import
and availability delay. Finally, verify Jellyfin availability and apply the
separately admitted choice to offer playback or start it. The same sequence
can report a blocker or terminal failure instead of an estimate or success.

“Every time I download a movie, autoplay it” installs a [standing follow-up
intent](../sdk/spec/prose/core/temporal-intent.md#standing-follow-up-intents).
It supplies the playback choice for later qualifying acquisitions, without
skipping consent to request each acquisition. The movie becoming playable
creates a new occurrence for that user's rule, distinct from the original
viewing request and its timing window. Test another household member's movie,
duplicate availability events, a busy display, and pausing the rule before
readiness. Preserve the per-request “when available” choice as an independent
way to express a one-shot follow-up.

Example: Frigate and a direct camera can declare `live view` for the same
scoped subject when the view and freshness are qualified. A decoder can
contribute a format conversion that preserves the subject and source time.
Jellyfin can supply the resolved edition of a movie through the same renderer;
Seerr can contribute acquisition, but its success cannot satisfy playback.
Use ordinary typed selectors and pinned references first. Natural-language
inference may propose a subject or outcome, not establish binding equivalence
or grant an operation.

### Open-ended intents across domains

The resolver must not assume that an intent is a media route, a device
command, or a member of a fixed list of spoken requests. Meshes can register
versioned outcome profiles and compose typed contributions across them. Use
the smallest set of contributions that satisfies the actual request; a
single authorized observation needs no workflow for its own sake. The two
examples below use the same declaration, matching, admission and evidence
rules as the camera and movie examples.

| Request | Contributions a resolver can discover | What counts as fulfillment |
|---|---|---|
| “Put salad ingredients on the shopping list” | Resolve the intended shopping list. Produce an ingredient proposal from the selected recipe, the user's configured default, or an inference proposal. Bind a list write that can add those items in the required scope. Ask a targeted question if the kind of salad, destination list, or applicable preferences materially change what gets added. | The authorized list records the added items. A generated ingredient list, a successful recipe lookup, or a submitted write is not proof the list changed. Report partial writes and avoid duplicates on retry according to the list provider's contract. Adding to a list does not order groceries. |
| “How much power does the front light use?” | Resolve the light independently of its switch or meter. Discover fresh telemetry attributable to that fixture, or a qualified measurement or estimate over the requested interval. A smart plug, circuit meter, or lamp rating may contribute different evidence. | Answer with the requested quantity, units, time basis and evidence: e.g. “8 W while on, measured just now.” Instantaneous watts, energy in kWh over a period, and a rated maximum are different claims. A whole-circuit reading does not establish the fixture's individual use, and a reading of zero while off does not answer what it uses while on. Label estimates and ask which quantity is meant when the distinction matters. |

Inference can propose ingredients or clarify what a person means by “power.”
It does not invent list state or a measurement. A complete read can be
answered directly; a composed write reports which effects happened and only
asks for attention when a decision, blocker, or outcome warrants it.

### Service access and endpoint-bound fulfillment

A logical service, an entitlement to use it, and the endpoints that can
exercise that entitlement are separate graph facts. For example, a Netflix
subscription can be discoverable as a mesh-wide source for eligible users and
receivers, or usable only through one or more signed-in devices. Model these
as different bindings to the same service, not as different playback intents.
An account being present in the mesh does not imply a shareable stream,
credentials that can move, or permission to route rendered output elsewhere.

An endpoint-bound offer can say “start playback **on this TV**” without
offering a video stream to the rest of the mesh. A separately qualified offer
could expose playback to a set of supported receivers. Scope each binding's
account/profile, eligible endpoints, supported operations, and evidence. Keep
content availability for the selected profile, entitlement, and current
endpoint readiness distinct. Where restrictions apply, admit only an allowed
presentation path; selecting and controlling an app is not the same capability
as capturing or forwarding its protected output.

For “play this on the desk display,” an eligible playback path to that display
can fulfill the intent. If the only offer is playback on the lounge TV,
report the destination constraint and offer that TV as a choice. If the user
left the destination open, the resolver can select the eligible TV under
the user's policy. Test the difference by keeping the entitlement fixed and
varying only the eligible endpoints or the requested destination.

### Named sources and dynamic provider selection

An intent can name a provider (“Play Hercules on Disney+”), express a
preference (“Disney+ if it's there”), or leave the source open (“Play
Hercules”). Preserve the difference. An explicit requirement narrows provider
discovery and cannot silently fall back. A preference ranks eligible offers;
an open source is resolved from current offers and policy. Resolve the
provider name separately from the output destination (“on the lounge TV”).

Interpret a title using the request and permitted context: who is asking or
which profile is active, where they asked, when, and the current activity or
conversation. Context can suggest that “Hercules” means a movie instead of a
series or something else. It is not identity or authority, and a likely
media type does not settle which movie edition was meant. Use a saved
preference or sufficiently grounded context when it resolves the choice;
otherwise ask a short question such as “Disney's animated Hercules or the
2014 film?” If a provider was named, its authorized catalogue offerings can
also help resolve the title.

Once the work or edition is resolved, discover authorized movie offers from
providers such as Disney+, Netflix and Jellyfin. Evaluate them against the
applicable profile, catalogue region, entitlement, eligible device and
requested output. Look up availability through qualified catalogues or
provider interfaces; cache only with declared scope and freshness. Keep
listed, playable with the current subscription, requires payment, and unknown
separate. A service with no qualified search or entitlement check cannot be
assumed to have the title; lack of evidence is not unavailability. If the
content is available only on a different device or incurs a new cost,
offer that option where permitted rather than silently changing the request.

For an open-source request, changing catalogue availability or endpoint
readiness should be enough to change the chosen provider without editing the
voice interpreter or the intent type. Test the same utterance with the
resolved edition available from one provider, available from several, and
available only on an ineligible endpoint. Then repeat with a named source and
verify that the resolver does not substitute another service without consent.

### Personal phrasing and fulfillment defaults

“Play Simon & Garfunkel” can resolve to an artist and a playback intent,
without specifying a recording or album. One replaceable music policy is to
produce a varied queue from that artist, weighted toward popular tracks. The
artist identity, the queue policy and the selected source are separate. An
explicit album, edition, track order, or provider overrides the corresponding
default; such details should not be invented when the interpretation is
uncertain. If a randomized selection is used, record the resolved queue (or
the policy, inputs and seed) so retrying the same occurrence does not
silently substitute a different queue.

A person can teach Ozma that their phrase “play Spunkel” means “play the
1966 Simon & Garfunkel album *Sounds of Silence*.” This is a mapping to a
typed intent with a pinned subject, not merely a spelling correction or an
alias for the artist. A separate alias could map “Spunkel” to the artist if
that is what the person wants. Personal phrasing can be a pronunciation,
nickname, shorthand, or deliberately nonliteral phrase; the person defines
its meaning. Provide a way to review, revise or remove the mapping, and
scope it to that person or their explicitly chosen shared context. Do not
diagnose a speaker or require them to explain their reason for an alias.

Preserve explicit qualifiers in the current utterance. If they conflict with
an alias's pinned meaning, ask or apply the user's explicit override rather
than silently dropping the qualifier. If the profile is unknown on a shared
surface, do not guess which person's mapping applies. Test the same phrase
under two user profiles, and verify that a provider missing the 1966 album
does not silently play a different album or an artist mix.

If Ozma starts an artist mix and the user says “No, I meant *Sounds of
Silence*,” correct this play request and retain a scoped signal for similar
future utterances, where profile learning is enabled. Give it less weight
than an explicitly saved command, and don't generalize it to all music.
Multiple consistent corrections can make the album a stronger suggestion;
“Always play *Sounds of Silence* when I say Spunkel” explicitly installs the
mapping. Test one correction, conflicting corrections, an existing stated
preference, and an unattributed correction on a shared microphone.

## First evidence to require

Include the [cost of switching](../sdk/spec/prose/core/fabric-assurance.md#cost-of-switching)
in admission and the [cost of asking](../sdk/spec/prose/core/attention.md#clarify-first-or-act-with-easy-correction)
in the interaction policy. For the same plausible but uncertain media match,
test an idle personal output and an occupied shared one. Verify that the
first can act with easy correction and no required reply, while the second
asks before displacing activity. Check that a small quality improvement
does not keep switching an already usable route back and forth.

- Substitute a qualified direct camera for Frigate on the same view without
  altering the intent. Reject correctly encoded stale footage or a different
  field of view. Preserve source time through conversion.
- Discover media versions without conflating bitrate or codec with content
  identity. Record acquisition accepted, resource available, and rendering
  started as distinct milestones, including late readiness and revocation.
- Repeat the substitution test for a non-media outcome: a direct light binding
  and Home Assistant may set the same lamp, but a similarly named entity, a
  toggle, and a state-only observer cannot substitute for a set-state action.
- Compose a recipe or ingredient proposal with two interchangeable shopping
  list providers; verify the intended list, partial writes, and retry behavior.
  Run a device power query with a fixture meter, a shared circuit meter, and a
  nameplate rating; check that the resolver preserves attribution, quantity,
  time basis and the distinction between measurement and estimate.
- Change the provider registration without editing the voice interpreter.
  Verify that wrong-subject, unsupported, expired and insufficiently evidenced
  mappings do not become executors through label similarity or shared schema.
