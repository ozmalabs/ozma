# PagerDuty feature parity plan

**Target:** Ozma can cover the work teams use PagerDuty for, from ingest and
on-call paging through coordinated response, communications, automation and
review. Track the full product surface, including adjacent paid features;
ship and verify it in slices. This is a product target, not an alpha claim
or a requirement to reproduce PagerDuty's UI, pricing or proprietary methods.
References: [PagerDuty plans](https://www.pagerduty.com/pricing/),
[incident documentation](https://docs.pagerduty.com/incident-management/incidents/overview),
and [SDK incident response draft](../../../sdk/spec/prose/profiles/incident-response.md).

PagerDuty is the incident-operations benchmark. Ozma's incident can concern
any scoped situation the mesh is authorized to respond to, including home,
physical, personal and service events. The mesh adds observation points
outside the subject: a peer can notice a server has stopped responding even
when the server cannot send an alert. A peer's vantage and dependencies
matter; two observations over the same failed path are not independent
confirmation. A single owner is a complete response policy. Use a roster
only when the people responsible want one, including for a home system.

Ozma already has `controller/alerts.py` for attention overlays with
acknowledgement, dismissal and expiry, and `controller/notifications.py` for
event-pattern routing to webhooks, email, Slack and Discord. These are starting
points. Neither surface by itself establishes a durable incident, on-call
schedule or escalation system.

| Capability | Parity target and verification |
|---|---|
| [Event ingestion](https://docs.pagerduty.com/developer/events-api-v2-overview) | Service-scoped integration endpoints and adapters, manual trigger, trigger/acknowledge/resolve, stable correlation keys, filtering, deduplication and idempotent retries. Verify out-of-order delivery, duplicate signals and integration-secret rotation. |
| [On-call and escalation](https://docs.pagerduty.com/incident-management/schedules/escalation-policies) | Team and service ownership, rotations and handoffs, timezones, overrides, escalation tiers and repeats, no-coverage handling, maintenance and paging tests. Verify daylight-saving changes, override precedence and acknowledgement during escalation. |
| Paging and responders | App push and desktop/local surfaces, email, SMS, voice and chat where qualified; per-responder rules, acknowledgement, timeout, reassignment, add responders and a supportable live-call workflow. Verify fallbacks, delivery evidence, recovery after outage and duplicate-send boundaries. |
| [Event orchestration](https://docs.pagerduty.com/ai-automation/aiops/event-orchestration) and [noise reduction](https://docs.pagerduty.com/ai-automation/aiops/noise-reduction/alert-grouping) | Route, enrich, suppress and group events, service dependencies and correlation, maintenance windows, previews and traces. Verify tenant isolation, authorized redaction, false grouping and explainable results. |
| [Incident workflows](https://docs.pagerduty.com/ai-automation/automation/incident-workflows) | Major incident declaration, responders and roles, conference/chat links, timelines, action/runbook integrations, approvals and automated remediation. Verify that actions and reruns are independently authorized and attributable. |
| [Status and stakeholder communications](https://docs.pagerduty.com/incident-management/communicate/status-pages-overview) | Private stakeholder notices, templates and audience-specific updates, public/private status pages and subscriptions. Verify separation of public status, restricted evidence and recipient history. |
| [Analysis and review](https://docs.pagerduty.com/incident-management/analytics) | Incident and on-call reporting, response times, noise and coverage trends, post-incident reviews and exports. Verify metric definitions and reproducible results from authorized timelines. |
| Administration and integration ecosystem | Roles and team scoping, federation and provisioning, audit and retention, API and webhook administration, integrations and configuration automation. Inventory supported integration contracts and coverage rather than counting connectors without testing them. |
| Advanced product surfaces | Track AIOps and assisted response, service intelligence, automation and adjacent offerings visible in the plan catalogue as separate workstreams. Break them into named workflows and acceptance criteria before claiming parity; do not count a generic assistant or connector as a replacement. |

## Delivery and qualification

1. **Mesh-observed incident and direct response:** use an outside peer to
   detect a home server losing reachability, record the observation and its
   limits, and notify the owner directly. Acknowledge, resolve and retrigger.
   Exercise observer failure or partition, restart, and retries. Use
   existing Ozma surfaces as delivery adapters.
2. **Operate with a team or shared rota:** add a schedule with overrides,
   two escalation steps, no-coverage handling and acknowledgement races.
   Qualify paging channels, handoffs, responders, grouping and orchestration,
   incident workflows, timelines, and stakeholder updates against real
   on-call exercises. Keep local and hosted authority
   explicit; a relay or provider failure must be visible.
3. **Broad parity:** verify supported integrations, status, automation,
   analytics, administration and advanced workflows against a dated inventory
   of the PagerDuty features teams depend on. For each item record supported
   outcome, differences, qualification evidence, and gaps. Track separately
   semantic coverage, interoperability with PagerDuty, and operational
    reliability; a documented design is not qualified parity.

### Acceptance for the first slice

With a home server and a separate observer, configure a reachability rule
and one authorized recipient. No roster or escalation policy is required.

| Exercise | Expected evidence |
|---|---|
| The observer loses reachability to the server. | One durable incident records the observer, path and time. The owner gets a scoped notification describing the reachability loss without asserting the server is down. |
| The observer drops offline, or two observers share a failed dependency. | The incident timeline shows the limits of coverage. Missing observations and correlated failures are not reported as independent evidence of a server failure. |
| A signal is retried or the incident service restarts. | The same occurrence is correlated to the existing incident. Pending delivery is recovered without creating a second incident; delivery failures remain visible. |
| The owner acknowledges, then resolves after recovery; the fault recurs. | Acknowledgement and resolution are separate attributable transitions. Dismissing a notification does not change incident state. A new failure after resolution is evaluated under the recurrence policy. |

### Local direct-owner slice

`controller/direct_owner_incident.py` uses a local SQLite database bound to one
owner, one observer, and one subject incarnation, with fixed vantage and path.
Callers supply principals from a trusted local boundary and use a private
database directory; these methods do not authenticate principal strings.
The observer supplies a restart-stable, increasing occurrence sequence and an
observation timestamp on the same time basis as owner transitions. The store
records reachability and observer unavailability separately. The owner can
acknowledge or resolve by stable request ID. A new failure observed after
resolution can open a linked recurrence. The store does not infer a subject
failure, expiry of observation coverage, or a second vantage from silence.

Trigger and pending notice commit together. `dispatch_one()` handles one job
at a time; only a definitive no-write outcome allows another attempt, up to
three total. The local adapter writes to an owner-only
inbox, with acceptance recorded in the same transaction. Acceptance does not
prove that the owner saw the notice. If execution stops after reserving an
attempt without a clean outcome, the reservation is visible as `uncertain`
and is not retried automatically. Owner transitions cancel pending notices;
dispatch rechecks state before writing and does not recall accepted notices.
Exercise the store and fault-injected local adapter with:

```bash
python -m pytest -q controller/tests/test_direct_owner_incident.py
```

The existing `node.offline` event is emitted on node removal and carries just
the node ID. An integration needs an authenticated external observer source with
a stable occurrence key, subject incarnation, vantage, observation time and
coverage; node removal is not that evidence. `NotificationManager.on_event`
uses pattern-based fanout and returns after scheduling tasks, with transport
errors potentially swallowed. Before connecting delivery, add a recipient-bound
adapter with explicit accepted, definitely-not-accepted and uncertain outcomes,
plus an authenticated responder path that binds the owner's principal. The
local slice does not subscribe to the controller event bus or send to providers.

Track [Events API v2](https://docs.pagerduty.com/developer/events-api-v2-overview)
compatibility separately. The native home-server exercise does not qualify a
PagerDuty endpoint or integration. An interoperability claim requires testing
the claimed wire operations, authentication and correlation behavior on the
specific integration path.
