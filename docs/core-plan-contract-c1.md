# Experimental C1 contract and fixture

The [shared JSON fixture](../tests/fixtures/core-plan/c1.json) exercises the
contract implemented by [`ozma_session::experimental_plan`](../ozma-session/src/experimental_plan.rs).
It uses invented resource, route and endpoint IDs and a fixed clock. This is a
repository-local contract for C2/C3/C5a experiments. The mapping below is a
separate proposal based on C0's loopback evidence; it does not change the JSON
fixture or qualify hardware.

## Identity and JSON

All IDs are opaque, case-sensitive strings. Resource identity is the pair
`(scope, resource_id)`; names and catalog matches are metadata. A connector ID
is local to its resource. Directional `port_id` is the existing routing port
ID, local to its graph device. A single connector can group `source` and
`sink` ports. The controller's `routing.core_plan_refs.directional_port_ref`
projects an existing `Port` using its `PortRef` and `PortDirection`, with an
explicit connector ID and scope supplied by discovery.

The app definition ID is the existing registry `app_id`. The app host scopes
the runtime `instance_id`; `window_id` is the existing logical window ID
(`main` for a default window). The full `WindowRef` distinguishes two running
instances even when they share a definition and window ID. A presentation
binding pairs that window with a receiver and its logical `display_id`;
rebinding can retain the full window reference while changing the binding.
Interaction endpoint identity is separately scoped by its resource. Neither
a presentation binding nor an interaction reference conveys authority.

Objects and enums use the field names and tags shown in the JSON fixture;
timestamps are RFC 3339, serialized in UTC, and ages are seconds. Ordered
alternatives are a JSON array in preference order. Required grants use the
existing session `PermissionSet` JSON array (set semantics). Load experimental
plan envelopes only with `version: ozma-core-plan-experimental-1`; the
reference check rejects unknown fields on C1's plan objects. Legacy
`SessionSpec` and lifecycle serialization remain on their existing paths.

## Consumer entry points

| Consumer | Entry point and obligations |
| --- | --- |
| **C2 Setup / admission** | Deserialize `Plan`, display its desired requirements, grant ceiling, scope and ordered candidates, and retain the accepted plan and candidate ID. `Plan::check_candidate` compares that candidate with the current request ID, resolved target/route/interaction, graph observation, operation evidence and actual `SessionSpec`/proposed target-local grant. It never selects a fallback; pass only a candidate covered by the user's approval. A changed candidate, expiry, changed observation revision, missing or excessive grant, or unsupported capability yields residuals. Pass the same checked grant to the existing consent, capacity, and input ownership path. |
| **C2 effective feedback** | Report `Feedback` for the admitted session and selected alternative, preserving `SessionState` and the target's existing Aperture `Receipt` if present. `Feedback::verification_residuals` correlates request, plan, alternative and session, and requires per-requirement effect evidence observed at or after admission and still fresh. `ready`, `streaming`, acknowledgement and policy receipts are insufficient evidence by themselves. Feed this API from trusted observer results; a claimed `verified` JSON tag does not authenticate the probe. |
| **C3 app/display** | Map registry `app_id` and logical window IDs into `AppInstanceRef`/`WindowRef` with runtime identity supplied by the host; use `PresentationBinding` with the existing `DisplayId` vocabulary. C3 owns saved placement compatibility and actual binding lifecycle. |
| **C5a model and provider projection** | `ModelObservation::unique_candidate` checks scoped model evidence and rejects ambiguity. Report `CapabilityObservation` separately for each target/capability using provider ID and scoped evidence; `check` verifies that evidence and executable support without conferring a grant. If no provider is bound, publish no executable finding. Use the routing port projection above to preserve compound connector identity. |

Plan validity is `[valid_from, expires_at)`. A complete observation can be
used up to and including `max_age_seconds`; a future observation, partial or
unavailable coverage, or a source/scope mismatch does not qualify. The plan's
graph revision is mandatory and opaque to the contract; the observation
producer must change it when relevant bindings change. Revalidation facts,
verified effects and approval status are supplied out of band by their
owners; this reference implementation does not establish their authenticity.

## Normal Setup effect feedback

The existing session status response returns the accepted request, plan,
alternative and session in `setup.feedback`. Setup displays the associated
`setup.residuals`. The node records `input` as `acknowledged` after an
authorized keyboard or pointer event returns success from the target's
configured sink.
Ordinary input and the latency probe share this path. `ReleaseAll`, rejected
events and failed sink calls do not create an acknowledgement. The report
describes the current owning connection; it is not an audit history or carried
to another session at handoff. No key data is retained for this report.

There is no production observer of application-level input effects in this
path. The input residual tells the operator to check that the intended
application reacts. The input-latency ack reports sink acceptance and the
latest producer frame sequence; an encoded frame can change independently
of input. Aperture receipts still describe permission or quality policy.

The native receiver's decoded pixels, and the browser client's first
successful draw to its Setup canvas, are receiver-local observations. Failed
canvas draws do not count as presented. The node only knows its own video
send status, so `picture` keeps a receiver-observation residual, even when
the session is streaming. The browser's local status is displayed separately;
it is not submitted as trusted node feedback or evidence of a physical display.

The remaining gate is an authoritative receiver observation and a target
application effect observation, correlated to the admitted session and
alternative. The fixture in [`core-c4-handoff.md`](core-c4-handoff.md) can
check this boundary with an explicit workload; a generic production target
has no such observer today. No new transport messages or session routes are
required for the acknowledgement slice.

## C0 loopback mapping

Source: [C0 baseline](core-build-baseline.md) (`8761ce7da`). Use a fixture graph
scope such as `fixture:c0-xvfb`, assigned by the controller for this isolated
graph. Keep `Device.id` verbatim as `ResourceRef.resource_id`. In any shared
store, qualify the scope by controller and fixture run, or start a new
observation epoch when the controller is rebuilt from empty state. Names,
socket addresses and process IDs do not establish identity across runs.

| C0 boundary | Proposed C1 mapping | What C0 established |
| --- | --- | --- |
| Setup source and admission target | Setup's source is `(fixture:c0-xvfb, controller)`. `Alternative.target` is `(fixture:c0-xvfb, target:c0-xvfb._ozma._udp.local.)`. Keep `node:c0-xvfb._ozma._udp.local.` as a separate resource: it represents the registered runtime that admits the target's session. Resolve that binding through the registered node ID; the three roles stay distinct even on one host. | Fresh registration added node and target, with `controller` appearing only after activation rebuilt the graph. After rebuild the graph still returned no HID/video/audio pipelines. There is no C0 `route_id` to carry into a graph-approved plan. The successful native probe used the Setup HTTP session APIs independently of a selected route. |
| Graph ports and connectors | Preserve `PortRef(device_id, port_id)` and `source`/`sink` as reported. For example, the builder's `controller/hid_out` is a source, `node:…/hid_in` a sink, `node:…/hid_usb_out` a source and `target:…/hid_usb_in` a sink. For video the *media source* is the target side (builder `target:…/video_out`, when present), even though the Setup request starts at the controller. Assign a `ConnectorRef` only when there is a binding to a named logical or observed physical connector. | These are builder definitions, including legacy UDP/USB paths. C0 did not prove the USB connector or a port-to-native-session binding. Leave those `DirectionalPort` projections absent rather than passing a guessed connector ID; the standalone synthetic fixture still exercises connector sharing. |
| Desktop capture and interaction | Treat `Xvfb :193` as the backing for a target-local logical capture connector (for example `capture:x11-desktop` under the target). Bind a directional source port only from an observed graph `PortRef` for that capture. `screen0` is the requested session track and `video0` labels the received video; neither is a graph port or connector ID. For the authorized loopback control case a fixture-only `InteractionEndpoint` can use the target resource and `input:fake-recording`, bound by the node's selected sink. Preview has no interaction binding. | X11 capture and the recording sink were exercised, but the graph-to-capture binding was not established. The recording endpoint does not establish an executable keyboard/pointer capability on the target desktop. |
| Presentation receiver and app | A C0 feedback observer can use a separate fixture resource such as `receiver:ozma-client-probe`; it is the CLI decoder, distinct from the target's capture connector and the Setup controller. Do not make an app `PresentationBinding` from `screen0`, `video0` or `:193`: the CLI probe has no registry `WindowRef` or logical `DisplayId`. For C3/C4, keep the browser scroll workload on a fixed app host; bind the same instance/window to separate native scene and browser canvas receiver resources, each with its own logical display ID. | The CLI decoded to PPM. The two browser contexts, registry/scene/video join, rendered receivers and presentation handoff are follow-on fixtures, not outcomes of that probe. |

Keep the evidence boundaries explicit:

- **Plan observation:** the controller graph and feasibility/explain results
  cover only their observed snapshot. C0 has no graph revision bound to the
  session or approved pipeline; an HTTP 200 after rebuild does not fill that
  gap. The controller must supply an opaque revision and observation time for
  the relevant graph; missing coverage is partial or unavailable. Do not reuse
  the C0 baseline date, synthetic fixture TTL or an N1 revision for that check.
- **Admission:** the controller proxy and target-local approval establish
  session policy and lifecycle for the probed scope. Preserve the actual
  permissions and Aperture receipt independently of effects. The reported
  `2000` kbps quality envelope and `4000` kbps effective receipt disagree; leave
  the encoder rate unresolved. The fixture requires no microphone, USB or
  power grants.
- **Picture:** C0's CLI PPM and recognized X11 marker verify only
  capture-to-decoded-pixels on loopback. For an equivalent C1 feedback record,
  use a trusted decoder/marker probe with the exact admitted session and
  alternative, observation time and a freshness bound set by its producer.
  The historical C0 result itself has no accepted alternative and cannot be
  converted to fresh plan feedback. It provides no browser render, physical
  display or handoff timing evidence.
- **Input:** the `ReleaseAll` acknowledgement and recording sink establish
  acceptance at the sink, not a changed target app. Leave the target input
  requirement unverified until a target observer correlates an authorized key
  or scroll to a changed marker. The next encoded frame is insufficient.

The direct `/ui/setup` browser entry returned 404 in C0, so the browser/tray
journey remains open. QEMU is a proposed alternative for target-observed
input. Physical USB permanence, real dock connector/port identities and
Si7021 bus/provider bindings require separate observations. For the dock,
identify the unit first, then group observed directional graph ports under
that unit's connector; an interface may later be related to one of those
attachments. The Si7021 transcript qualifies simulated I/O, while `0x40`
requires an explicit bus binding to identify a live endpoint. A model match
or compiled artifact alone supplies neither the binding nor the grant.

## N1 identity and evidence handoff

The vocabulary follows the N1 experimental fixture at `42a296d95`: stable
`(scope, resource_id)`, connector versus directional ports, evidence with
`source`, `scope`, `status` (`complete`, `partial`, `unavailable`),
`observed_at`, `max_age_seconds`, optional `revision`, and residuals with
`requirement`, limiting `reason` and possible `recourse`. Normalize evidence
timestamps to UTC and treat absent revision and `null` alike for unversioned
evidence. C1 does not import the N1 model or equate `exact` analysis and
command acknowledgement with verified effects. N1's `scoped-rename-reimport`
case retains `(ns:blue, if:7)` across a rename and treats `(ns:red, if:7)` as
distinct. In `connector-directions`, `(device:sw1, if:trunk)` is the interface;
`connector:1` and the ingress/egress port strings are separate references.

For C0, use a distinct N1 scope for the isolated Linux network namespace
(for example `ns:c0-xvfb:<run>`). If a scoped rtnetlink capture is added, use
the Linux importer convention `(namespace scope, linux:ifindex:<observed index>)`
for `lo`, with `lo` as the name. The scope must distinguish namespace
lifetimes; an ifindex alone is not durable across recreate/reimport of a
different interface. C0 reported `lo` as the only link but did not record an
N1 inventory or an ifindex, so the concrete interface reference and freshness
are unresolved. The controller API, node API and QUIC listener can share
`lo`; their addresses are connection data and do not identify an interface,
connector or media port.

Join the contracts only through an explicit observed relation when needed:
an N1 interface `(scope, resource_id)` can back a C1 transport attachment with
its own full `ConnectorRef` and observed directional `PortRef`s. Preserve the
two owner scopes and the relation's provenance; do not derive the link from
equal strings, interface names or addresses, or assign a physical connector
to loopback. N1 ingress/egress and C1 source/sink are relative to their own
graphs; resolve direction only for a known attachment. Neither worktree has
such a relation for C0. This is the proposed mapping for integration/N1
review; no cross-workstream identity or hardware qualification is implied.

Run the fixture checks from the repository root:

```sh
cargo test --locked -p ozma-session --test core_plan
python3 -m pytest tests/unit/test_routing/test_core_plan_refs.py -q
```
