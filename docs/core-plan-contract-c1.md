# Experimental C1 contract and fixture

The [shared JSON fixture](../tests/fixtures/core-plan/c1.json) exercises the
contract implemented by [`ozma_session::experimental_plan`](../ozma-session/src/experimental_plan.rs).
It uses invented resource, route and endpoint IDs and a fixed clock. Hardware,
fixture defaults and live verification boundaries are pending C0. This is a
repository-local contract for C2/C3/C5a experiments.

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

## N1 overlap and remaining gates

The vocabulary follows the N1 experimental fixture at `42a296d95`: stable
`(scope, resource_id)`, connector versus directional ports, evidence with
`source`, `scope`, `status` (`complete`, `partial`, `unavailable`),
`observed_at`, `max_age_seconds`, optional `revision`, and residuals with
`requirement`, limiting `reason` and possible `recourse`. Normalize evidence
timestamps to UTC and treat absent revision and `null` alike for unversioned
evidence. C1 does not import the N1 model or equate `exact` analysis and
command acknowledgement with verified effects. N1's interface `resource_id`
names the interface, whereas a C1 connector's parent resource names the graph
device. The integration lead and N1 owner still need to agree on the concrete
resource-scope mapping and evidence producers for C0's selected fixture.

Run the fixture checks from the repository root:

```sh
cargo test --locked -p ozma-session --test core_plan
python3 -m pytest tests/unit/test_routing/test_core_plan_refs.py -q
```
