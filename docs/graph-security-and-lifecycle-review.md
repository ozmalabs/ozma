# Graph security and lifecycle review

**Recommendation:** Adopt the SDK draft [Control contract](../sdk/spec/prose/core/control.md)
as the common boundary between graph authority, route planning and actual
enforcement. Keep existing transport, identity, consent and provider policy
systems. Treat a control as a resource in the same graph it governs, while
validating its authority independently of the candidate graph state.

## What the current plans cover and what they leave open

| Existing plan | Keep | Close the gap |
|---|---|---|
| [Security Architecture](security.md) and [authentication provenance](authentication-provenance-review.md) | Credential and peer identity, attestation, consent, scoped action admission | Transport identity is evidence, not authority over data. Enrollment, routine credential maintenance, policy changes, and recovery need distinct controls. Do not assume every legacy or provider path satisfies a transport requirement just because the architecture calls for it. |
| [Aperture policy](aperture-policy.md) | Intersect independent permission limits and explain missing authority | Evaluate native policies before intersecting their effective constraints. Boolean scope intersection alone cannot express redaction duties, missing evaluator evidence, or a retention and disposal conflict. Scope receipts rather than putting all decision details into one default log. |
| [Infrastructure Graph IR](infrastructure-graph-ir-proposal.md) | Scoped identity, owning authority, revisioned decisions, bootstrap and recovery | Apply those same rules to controls. Test cross-resource changes together so separate credential and policy edits cannot jointly eliminate the last usable recovery path. Graph readers must not infer hidden policy from error details. |
| [Mesh Sync](mesh-sync-plan.md) and [observation store](mesh-observation-store.md) | Content verification, replica reconciliation, bounded observations | File classes for hydration are not sensitivity labels. Metadata, digests, public mirror lookups, transfers and derivatives need admission of their own. Keep checkpoints that prevent resurrection without keeping prohibited payload or lineage. |
| [Privacy Architecture](privacy.md) | Distinguish payload from metadata and describe hosted visibility | Apply explicit audience and lifecycle to both. Window titles, identity links, traces, audit receipts and thumbnails may disclose as much as payload. A private path must qualify every receiver, processor and store, including local ones. |

**Worked check:** A local session asks to display a private window until it
closes. The route admits the renderer and local screen, but the available
fallback sends the window title to a hosted observer and persists a thumbnail.
Reject that fallback before sending either. If the local session terminates
while a device is disconnected, access must still end within the declared
bound. If verified cleanup is unavailable, show what access ended and which
copy's disposal remains unverified. Do not promise recall of anything already
disclosed outside enforceable control.

## What to adopt from existing frameworks

These are design comparisons and integration points, not compliance claims.

| Framework | Useful precedent | Ozma application |
|---|---|---|
| [NIST SP 800-162 (ABAC)](https://csrc.nist.gov/pubs/sp/800/162/upd2/final) and [SP 800-207 (Zero Trust)](https://csrc.nist.gov/pubs/sp/800/207/final) | Decisions use subject, object, operation and environment; policy decisions and enforcement are distinct. Network location is not sufficient trust. | Make these inputs explicit. Find the actual enforcement point for each graph effect; retain authentication and consent as independent inputs. |
| [XACML 3.0](https://docs.oasis-open.org/xacml/3.0/xacml-3.0-core-spec-os-en.html), [OPA](https://www.openpolicyagent.org/docs/) and [Apache Ranger](https://ranger.apache.org/) | Delegate policy evaluation; keep outcome/obligations and provider enforcement distinct. Ranger is a precedent for tag-based policies at the data service. | Preserve native combining and error semantics. Qualify adapters for the duties and decisions they actually enforce; a tag or an external allow is not sufficient. |
| [Zanzibar](https://research.google/pubs/zanzibar-googles-consistent-global-authorization-system/) | Relationship-based access and consistency across authorization changes. | Borrow revision/freshness binding where a changed ACL must not be evaluated against stale relationships. Do not require that service model or use it as a substitute for retention and enforcement. |
| [FIPS 199](https://csrc.nist.gov/pubs/fips/199/final) and [Microsoft Purview sensitivity labels](https://learn.microsoft.com/en-us/purview/sensitivity-labels) | FIPS separates impact on confidentiality, integrity and availability; Purview illustrates classification labels that can drive protection. These are different classification models. | Carry namespaced, attributable assertions. Keep protection policy separate from the label and check the adapter's supported scope. Avoid one universal `public/internal/secret` switch. |
| [W3C PROV-DM](https://www.w3.org/TR/prov-dm/), [OpenLineage](https://openlineage.io/docs/spec/object-model/) and [W3C ODRL](https://www.w3.org/TR/odrl-model/) | Provenance and dataset/run lineage; ODRL expresses policy terms such as duties and prohibitions. | Preserve source and derivation separately from authorization. Protect lineage visibility and retention. Delegate native policy evaluation rather than assuming these models enforce their own assertions. |
| [Purview retention](https://learn.microsoft.com/en-us/purview/retention), [S3 Object Lock](https://docs.aws.amazon.com/AmazonS3/latest/userguide/object-lock.html) and [NIST SP 800-88 Rev. 2](https://csrc.nist.gov/pubs/sp/800/88/r2/final) | Retention, legal hold and deletion are distinct; Object Lock can protect individual object versions. Cryptographic erase can make data unrecoverable without destroying the medium. | Specify accepted disposal methods and evidence per copy. A key disablement or queued deletion is not proof of erasure. Keep attributable deletion provenance, including method, scope, key dependencies and what was actually verified. |
| [NIST SP 800-53 Rev. 5](https://csrc.nist.gov/pubs/sp/800/53/r5/upd1/final) | Control catalogue spanning access control, audit, and contingency planning. | Use as a review checklist and map evidence to applicable controls. Keep catalogue IDs separate from executable Ozma rule IDs. |

## Disclosure grain: precedents and available processes

Grain is a general property of authorized disclosure. Review systems that
change *what is disclosed*, not just how precisely one type is measured.

| Cross-domain precedent | What Ozma can adopt |
|---|---|
| [iCalendar `VFREEBUSY`, RFC 5545 §3.6.4](https://www.rfc-editor.org/rfc/rfc5545.html#section-3.6.4) | A purpose-specific representation of availability, distinct from calendar events and their contents. The time window and exact busy intervals are still disclosure choices. |
| [SCIM attribute projection, RFC 7644 §3.4.2.5](https://www.rfc-editor.org/rfc/rfc7644.html#section-3.4.2.5) and [Snowflake column-level security](https://docs.snowflake.com/en/user-guide/security-column-intro) | Field selection and policy-enforced masking are different. A caller can request fewer fields; the enforcement point must still decide what the caller may receive even if they request everything. |
| [AWS Clean Rooms analysis rules](https://docs.aws.amazon.com/clean-rooms/latest/userguide/analysis-rules.html) | Allow approved queries and constrained outputs without releasing source rows. The same separation applies to event detection from media and counts from logs. |
| [NIST SP 800-226](https://csrc.nist.gov/pubs/sp/800/226/final) | Evaluate repeated releases together. Rounding, redaction and rate limits may help but do not establish formal differential privacy or prevent inference on their own. |

### Worked examples: location and travel

| Reference | What exists today | What to adopt |
|---|---|---|
| [Apple Maps Share ETA](https://support.apple.com/guide/iphone/share-your-estimated-time-of-arrival-iph65c86df8c/ios) | A familiar recipient- and trip-scoped share. Apple documents that, on the Maps tracking path, location, route and ETA are visible until arrival. | Borrow the named recipient, trip boundary and visible end. Label an Ozma share “ETA only” only when it actually withholds location and route. |
| [Apple Check In](https://support.apple.com/guide/iphone/use-check-in-iphc143bb7e9/ios) | An arrival or timer workflow with conditional disclosure. If Check In does not complete as expected, the recipient can get Limited or Full details, depending on the sender's setting. | Treat a normal arrival notice and exceptional disclosure as separate actions. Preview the additional fields and obtain that permission before the trip, rather than expanding disclosure when an estimate fails. |
| [Android location permissions](https://developer.android.com/develop/sensors-and-location/location/permissions/runtime) | The user can grant an app approximate instead of precise location, even when precise is requested. | Reuse OS permission for acquiring input. Separately authorize a processor to use it and a recipient to see a specific result. Approximate coordinates are neither a semantic place status nor an ETA. |
| [Android geofencing](https://developer.android.com/develop/sensors-and-location/location/geofencing) and [OSRM Route service](https://project-osrm.org/docs/v5.24.0/api/#route-service) | Geofences can report entry, exit and dwell events. An OSRM deployment can calculate estimated travel duration from coordinates. | Use them as candidate processors: classify a place locally from qualified observations, or calculate an ETA with an authorized routing engine. Export the allowed event or estimate, not the engine's raw input or full response. An estimated duration may lack live traffic or reliable timing; disclose the supported quality. |
| [IETF GEOPRIV architecture](https://www.rfc-editor.org/rfc/rfc6280.html), [RFC 6772 §6](https://www.rfc-editor.org/rfc/rfc6772.html#section-6), and [PIDF-LO (RFC 4119)](https://www.rfc-editor.org/rfc/rfc4119.html) | Location-specific policy, shaping location disclosures, and rules for retransmission and retention. The format can carry rules to recipients; it cannot force an independent recipient to comply. | Reuse these distinctions at a location adapter. Model policy authority, source, authorized processor and recipient separately. Record what is enforceable at each boundary. |

### Design and validation process for any data type

1. **Describe the share in terms the sender can verify.** Name the recipient,
   output, cadence, and when it stops. Offer separate choices such as “ETA
   only,” “arrival notification,” and “live trip.” Validate those names and
   defaults with users in context, following [ISO 9241-210](https://www.iso.org/standard/77520.html).
2. **Trace authority and data flow before selecting a route.** List each
   input, processor, intermediate, recipient, and retained copy. Prefer
   local or already trusted computation if it meets the request. A hosted
   route calculator needs its own input grant. A permitted ETA output is
   not permission to send precise coordinates to a different service.
3. **Qualify the projection.** Produce the allowed answer at the authorized
   boundary and expose only that output. Check fields, precision, aggregation,
   time window, and update rate as appropriate. For example, publish free/busy
   without meeting titles, a detection event without frames, or a rounded ETA
   without the route. Notifications and change events are also disclosures.
4. **Test cumulative disclosure and failure.** Replay repeated polls,
   reconnects, timestamp changes, overlapping grants and retries. Ask what
   the recipient can infer from the entire sequence, including change timing
   and gaps. Test stale location, cancellation, arrival, expiry and a provider
   outage; do not fall back from an unavailable ETA to live coordinates.
5. **End the share and report what ended.** Stop new disclosure, revoke the
   share and apply the declared copy duties. An already delivered SMS,
   screenshot, or other independent copy may outlive the share. Show that
   boundary rather than promising recall.

## Event classes, occurrences and provenance: system precedents

No one format covers event identity, time, inference, disclosure, and
authorization to act. Reuse the existing mechanisms at the boundaries
where their semantics fit.

| System or standard | Available mechanism | What Ozma can adopt |
|---|---|---|
| [CloudEvents 1.0.2](https://github.com/cloudevents/spec/blob/v1.0.2/cloudevents/spec.md) and [AsyncAPI 3.0](https://www.asyncapi.com/docs/reference/specification/v3.0.0) | CloudEvents separates `source` + `id` (event identity) from `type`, optional `subject` and `time`, and payload or schema. AsyncAPI describes channels, messages and send/receive operations. | Map external envelopes and document supported event families without a closed enum. Keep source-qualified identity, event class, provenance, and authority separate. A CloudEvents `source` field is a claim, not sender authentication. |
| [IETF RFC 8639](https://www.rfc-editor.org/rfc/rfc8639.html) and [NATS authorization](https://docs.nats.io/learn/security/authorization) | RFC 8639 specifies filtered subscriptions, replay and subscription lifetimes for YANG notifications. NATS supports separate subject-level publish and subscribe permissions. | Borrow a scoped subscription lifecycle and independent publish/subscribe controls. A broker subject or filter does not by itself authorize individual fields, historical replay, or acting on the event. |
| [Amazon EventBridge event patterns](https://docs.aws.amazon.com/eventbridge/latest/userguide/eb-event-patterns.html) and [archive and replay](https://docs.aws.amazon.com/eventbridge/latest/userguide/eb-archive-event.html) | Content-based matching, optional archive selection and retention, and explicit replay. | Match one occurrence or a class using typed predicates. Treat archiving and replay as separate operations. Retain original occurrence identity on replay and recheck current permissions and lifetime; replay must not masquerade as a new physical event. |
| [iCalendar recurrence, RFC 5545](https://www.rfc-editor.org/rfc/rfc5545.html#section-3.3.10), [EventBridge Scheduler](https://docs.aws.amazon.com/scheduler/latest/UserGuide/schedule-types.html), and [Home Assistant triggers](https://www.home-assistant.io/docs/automation/trigger/) | Recurrence and timezone semantics, one-time/rate/cron schedules, and automations driven by explicit events, clocks, states and templates. | Use those as input mechanisms. Identify a scheduled occurrence by its schedule revision and intended slot; delivery time and execution are separate facts. Define what happens at timezone changes, missed runs, or retries. |
| [Apache Flink CEP](https://nightlies.apache.org/flink/flink-docs-stable/docs/libs/cep/) and [Apache Beam watermarks and late data](https://beam.apache.org/documentation/programming-guide/#watermarks-and-late-data) | Pattern detection over event sequences, event-time windows, watermarks and late-data handling. | Derive a new event with its own ID, the rule/model revision, input references, window, and completeness or confidence where relevant. A watermark helps decide when to evaluate a window; it does not prove an event never occurred. |
| [W3C PROV-DM](https://www.w3.org/TR/prov-dm/) and [SOSA/SSN](https://www.w3.org/TR/vocab-ssn/) | Attributable entities, activities and derivations; a vocabulary for observations, sensors, results and phenomena. | Separate observed facts from inferred outcomes and protect lineage. If a late observation changes a result, link a correction or retraction to the prior assertion; preserve what was known at the original decision. |

### Available process for implementing an event profile

1. **Define the event contract.** Name the class and version, identity scope,
   subject, payload and available projections. Define the time semantics:
   scheduled slot or phenomenon time, production and ingestion time, and
   the evidence cutoff for a derived assertion. An explicit announcement,
   an inferred arrival, and the result of sending a notification can each
   have their own occurrence.
2. **Separate matching from admission.** Select one occurrence or a typed
   class, then authorize publication, subscription and disclosure at their
   respective boundaries. Treat predicates, match counts and notification
   timing as potential disclosures. Gate source evidence independently of
   the public result. Do not infer action authority from a broker delivery.
3. **Choose an execution mechanism appropriate to the origin.** Use a
   scheduler for durable time rules and a bounded rule or stream processor
   for derivation. For inferred events, record supporting evidence and define
   what counts as enough coverage. An absence alert needs a declared window
   and coverage; missing or late data is not proof of absence.
4. **Make delivery, replay and effects explicit.** Deduplicate deliveries
   under the profile's identity scope. Separate a retry of the same event
   from a new occurrence and a historical replay. Admit each triggered
   effect under current authority and a stable occurrence/application key;
   deduplication alone does not prove that a physical action can be retried.
5. **Qualify across event families.** Test a single occurrence versus a
   class, daylight-saving and missed schedules, duplicate delivery, out-of-order
   evidence, correction, expired replay, and a match where the action is
   denied. Include events such as a button press, a scheduled report, a
   detected sensor condition and a derived error-rate alert.

## Implementation order

1. **Prove the model without providers.** Use draft SDK acceptance cases
   for recursive authorization, stale revisions, competing lockout edits,
   foreign obligations, private-window fallback, derivative restrictions and
   restore after expiry. Distinguish mandatory invariants from policy choices.
2. **Qualify one end-to-end private path.** Start with a single local renderer
   and session-scoped copy. Inventory every destination and side effect.
   Exercise capture, diagnostics, interruption, expiry and disposal. Show
   the operator exactly which stage was blocked or remains unverified.
3. **Exercise external authority and replicated storage.** First delegate
   one existing evaluator with an obligation, then qualify an existing store
   with retention/hold and restore. Test stale and unavailable authority, not
   only the happy path. Add a wire contract after the same records and
   enforcement boundaries work across more than one implementation.
