# Person IR: people as first-class graph participants

**Status: SDK proposal.** A person is a first-class entity in the Ozma graph,
not an extension of a device, login or installation. A person can have scoped
identities, participate in roles and relationships, express standing intents,
and choose which facts a system may use about them. The graph can represent a
person without requiring a profile, login, body measurements or an enduring
identifier visible to other systems.

## Representation at the person's aperture

Represent a person through composable, namespaced, versioned profiles and
typed claims. The SDK supplies the common envelope (scope, subject reference,
semantics, provenance, validity and access policy); it does not require a
universal human schema or a fixed list of traits. A profile may contain a
coarse measurement, range, preferred result, or scoped reference to a richer
private model. Unknown or withheld fields remain unknown or withheld, not
default characteristics. Carry authorized opaque references without granting
other participants the right to inspect or infer their contents.

| Separate record | Examples |
|---|---|
| **Person and identity bindings** | A private person reference, work account, short-lived guest identity, or mesh principal; link them only where authorized. Authentication of an account is evidence about that account, not proof of every fact about the person. |
| **Person-owned preferences and intents** | Standing desk posture, coffee recipe, ways to display values, or “ask before adjusting a shared device.” Preserve context, exceptions and overrides. |
| **Optional fit or accessibility facts** | Approximate dimensions and proportions, declared reach or positioning preferences, or an accessibility preference. Keep the bounds, source, units and confidence; no requirement for exact measurements or an explanation of why a preference exists. |
| **Context and authority** | Who is present or using a role, which target is in scope, and whether the requested calculation, disclosure and actuation are permitted. Occupancy is not identity; identity is not consent. |

Profiles can evolve without renaming the person or changing historical
receipts. A measurement may become stale; a declared preference may change;
one interaction may use a one-off override. Do not infer a medical condition,
body profile or social identity just because a person selected a particular
result. Support local manual setup and anonymous or installation defaults
when personalization is absent or declined.

## Bring the calculation to the private data

No profile data or computation needs to exit the person's chosen network.
Make local storage and execution available, with access bounded by purpose,
recipient, data fields, time and result disclosure. A requester can describe
its device geometry, supported adjustment ranges and interlocks to an
authorized evaluator **on the person's network**. The evaluator uses just the
required person facts and can return a purpose-scoped result, such as a bounded
seat preset for that vehicle, without exporting body measurements or a portable
identity. If even the output is not authorized to leave, keep the recommendation
local or offer manual setup. A derived preset can still reveal information;
apply an output aperture, avoid unnecessary precision and do not publish it
by default to general logs or telemetry.

Treat permission to read the source, execute the calculation, disclose the
result, and actuate the destination as distinct decisions. Validate the remote
capability description and request binding before computing a setting. Bind an
exported result to its target, intended operation and validity, and retain
only the receipts needed to explain it. The receiving device or operator owns
its execution and safety rules. Revocation or expiry stops future authorized
use; retention and deletion rules must account for any already disclosed
outputs. A general graph must not silently accumulate private profile copies.

## Worked examples

| Intent | Resolution using the person's profile |
|---|---|
| **“Set up this car seat for me.”** | Use approximate proportions and a preferred posture against the car's actual adjustment geometry and qualified fit model. The result can work on a vehicle the person has never used. Prefer a bounded initial preset and allow manual adjustment. Applying it requires the correct seat, safe local state and delegated actuation; an unsupported axis or insufficient fit evidence can yield advice or manual setup. |
| **“Set my hot desk to my usual standing setup.”** | Bind the booked desk to the present user's profile, use the above-floor range and workspace geometry, and project the preferred working height rather than reusing a motor position from a different desk. Respect shared-space policy, local interlocks and a manual override; restore or release only under the applicable policy. |
| **“Make my usual coffee.”** | Express drink type and preferred attributes as a portable order. Translate to an eligible machine or service and disclose only the requested order details. If a machine cannot meet a requirement, use a declared substitution policy or ask about the difference that matters. Preference alone does not authorize a purchase or establish allergy safety. |

All three use the existing [intent lifecycle](temporal-intents.md),
[authority and context model](authentication-provenance-review.md) and
[physical device bindings](physical-ir.md). The relationship is to the person
and desired outcome; the actuator coordinates, origin of the drink or choice
of controller remain implementation details unless the person pins them.

## Deterministic conformance

Use invented people, coarse synthetic fit data and provider doubles. Resolve
the same person-scoped preference against two different seat geometries and
two desk bindings. Assert different valid settings without changing the intent
or exporting measurements. Cover absent fields, an anonymous user, unsupported
motion, independent manual adjustment, denied disclosure, and a destination
that receives only the permitted result. Check that audit projections have no
raw measurements or cross-context identifier, and that the same coffee intent
can map to different supported providers. No real vehicle, biometric records,
personal data, or cross-network service is needed.

## X2 local disclosure exercise

Start with synthetic participants and compute availability locally. Share one
time-bounded availability result with a named recipient. Keep source schedules
and unrelated relationships private.

Change consent during a pending query and replay an expired request. Verify that
delivery and cache reads apply current scope, that inferred availability is
distinguishable from a declaration and that the participant can correct it.
Record which fields crossed the boundary.
