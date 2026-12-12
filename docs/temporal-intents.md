# Temporal and composite intents

**Status: core SDK proposal.** Time and lifecycle are part of an [intent](routing/intents.md).
The [Infrastructure Graph IR](infrastructure-graph-ir-proposal.md) tracks the
definition, its scheduler or event subscription, and the outcome of each
occurrence. A brief request can install a durable definition; a durable
definition can produce brief effects.

## Separate the time dimensions

| Dimension | Meaning |
|---|---|
| Request lifetime | The window to accept or retry the incoming request. Completing it can mean a timer or automation was installed; that does not mean its future effect happened. |
| Intent lifetime | One occurrence, a bounded interval, or a standing definition until edited, disabled, or withdrawn. |
| Activation | Now, an elapsed duration, a calendar time or recurrence, an event, or a guard over correlated evidence. |
| Effect and verification windows | Each occurrence has its own ID, validity, and outcome. An effect may be instantaneous, sustained, or shaped over time (a ramp or flash); verification can have separate timing bounds. |
| Continuation and exit | Apply once, maintain an invariant, or wait for the next occurrence. Define expiry, missed starts, overlap, cancellation and post-effect behavior where relevant. |

**One-shot does not mean revert.** Once the turn-on attempt finishes, the fans
can stay on until changed. Ozma does not keep turning them back on or schedule
an off action unless requested. In contrast, a standing preference can
re-resolve if the device is replaced or changed. Continuing an intent and
reverting a physical effect are independent choices.

| Request | Proposed interpretation |
|---|---|
| “Turn on the fans” | Apply a one-shot transition to the current fan bindings. For one-way control, distinguish `sent` from verified state. |
| “Make it so my mouse is green” | Usually a standing appearance preference on the logical mouse role, with reapplication dictated by policy. Context can make it a one-shot change instead. |
| “Flash my keyboard when the doorbell is pushed” | Install a standing event subscription. Each distinct press can produce a bounded flash, with a useful delivery window and explicit post-flash behavior. |
| “Set a timer for 30 minutes” | Install one elapsed-time occurrence anchored to acceptance. Return a timer ID and due time when installed; report notification as a separate outcome. |
| “Make my light slowly represent sunrise at 6 AM every day” | Install a recurring local-time schedule for a bounded light ramp. Resolve whether 6 AM is the start or target brightness, how long the ramp lasts, and what happens afterward. |

Keep the interpreted timing, scope and lifecycle in the approved intent.
Surface material assumptions and clarify when context cannot settle them.
Resolve named roles within the approved scope as occurrences run. Changing a
binding leaves the schedule intact; changing the schedule creates a revision.

## Standing preferences belong to a principal

A preference can itself be a standing intent. Attach a personal preference to
the user's scoped identity, not to the device, sensor, or item being viewed.
“Always show me temperatures in Fahrenheit” can apply across authorized devices
and locations. “Use Fahrenheit for ambient temperatures and Celsius for
everything else” is a domain-specific preference with a fallback. Define scope,
exceptions and lifetime; a one-off request “show this in Celsius” need not
rewrite the standing profile. Use session or installation defaults when the
viewer is unknown. Do not infer a personal preference or identity from location.

For presentation, use explicit request, then the applicable identity preference
(more specific before general), then a known preferred locale, then the current
interaction or site locale, then a declared product fallback. For example, a
US interaction can default to Fahrenheit; a user with an Australian locale
can default to Celsius even while in the US. Either can explicitly choose
Fahrenheit, or use different units for ambient, equipment and other readings.
Locale choices are defaults and can be overridden. If equally applicable
identity preferences conflict, use a declared resolution rule or report a
conflict when it matters; do not choose from catalog load order.

Keep **how to display a value**, **how to interpret an unqualified input**,
and **what physical quantity an intent specifies** distinct. Preferences may
declare both display and input defaults. For “set the thermostat to 72,” use
an explicit unit or the applicable input preference, state the resolved unit
when material, and clarify before acting if plausible units would change the
effect and context does not settle it. Store the resolved quantity and its
unit provenance in the accepted revision, so travel or a later preference edit
does not turn a 72 °F setpoint into 72 °C. Source observations retain units;
presentation converts according to the viewer's preference, not by rewriting
the sensor, stored measurement or state of the device.

Shared displays and delegated services need an authorized presentation
context. Do not leak personal preferences to other occupants or use their
existence to confer access. A standing preference changes interpretation or
representation within scope; it does not authorize an actuator command or
override a required engineering or wire unit.

**Fixture:** two users view the same ambient and equipment measurements with
different preferences, then one travels, makes a one-off override, and changes
their standing profile. Verify distinct presentations over unchanged source
records. An already approved setpoint stays fixed; an ambiguous new setpoint
holds for clarification rather than silently using the wrong unit.

## Composition: calendar → task → deadline → escalation

“Add a calendar item for Thursday to remind me to take out the bins, and
flash all the lights red if I haven't done it by 10 PM” creates linked steps
with a common request and stable task ID:

1. Resolve the concrete Thursday, time zone, authorized calendar and reminder
   time. Create the item once and retain its provider ID.
2. Record the task and a way to mark it done, such as user confirmation or a
   task provider's completion record. Dismissing the reminder is a separate
   event unless the user selects it as completion evidence.
3. At 10 PM, evaluate completion as of the cutoff. If incomplete, start a
   bounded red flash for the authorized household lighting scope. If complete,
   skip. If evidence is unavailable, record `unknown` and follow the declared
   fallback. “No completion recorded” can be an explicit guard if the ledger
   has sufficient coverage. Define whether and how late evidence can affect
   the decision or subsequent effects.

Represent dependencies, triggers and guards explicitly. Calendar creation
can succeed while the lighting rule remains uninstalled; receipts must show
both, and retries preserve each step's identity. “All lights” is a scoped
selector, not a grant. Report per-light residuals. Release a temporary lighting
effect without overwriting concurrent user changes.

## Time, execution, and evidence

- **Clocks:** Use monotonic time for running durations where available and
  retain durable due/start evidence and a restart policy. For local recurrence,
  retain the calendar rule and IANA time zone. Define skipped or repeated local
  times, zone changes, recurrence exceptions and missed slots. Expose
  uncertainty if clock quality prevents a deadline or ordering decision.
- **Execution:** Represent scheduler ownership and durable occurrence state
  in the mesh graph. Derive stable occurrence keys from the intent revision
  and source-qualified event ID or scheduled slot; serialize claims at the
  authorized owner and fence previous executors at the write boundary before
  permitting failover. For overlap choose drop, restart, bounded queue, or
  bounded parallel execution. Correlate causes and bound self-trigger loops.
  Recheck grants, validity and target dependencies at execution. Handle
  failover and missed or overlapping occurrences according to policy. A retry
  after uncertain delivery requires idempotency or readback; occurrence
  deduplication alone cannot guarantee exactly-once physical effects.
- **History:** Record installation, scheduled time, trigger evidence, actual
  execution, and fired, skipped, missed, uncertain or verified outcomes in the
  [observation store](mesh-observation-store.md). Preserve old occurrences
  when the definition changes. Withdrawal stops new claims; cancellation of
  an already active effect is a separate operation.

On recovery, replay the recorded decisions and activity results for the pinned
definition; do not re-run historical effects to reconstruct state.

## First acceptance slice

Use a controllable clock and restartable scheduler. Show that the one-shot
fan request never reasserts after independent control, a standing preference
survives rebinding, duplicate doorbell events yield one bounded occurrence,
and a timer resumes according to policy after restart. Exercise sunrise across
a daylight-saving change. For the calendar workflow, exercise complete,
incomplete, unknown and late completion evidence, plus calendar success with
incomplete rule installation and recovery without duplicate calendar items.

## F5 occurrence and attention exercise

Use a simulated clock and one consented reminder. Persist occurrence identity,
timezone, deadline, cancellation and the policy revision used at dispatch. Keep
scheduling separate from recipient selection and notification.

Replay a repeated local hour, a skipped local hour, restart after enqueue, and
cancellation while a device is offline. Declare the missed-occurrence policy
before testing. Verify no repeat delivery on reconnect and surface unresolved
outcomes. Measure scheduler wakeups and backlog drain time under a burst.
