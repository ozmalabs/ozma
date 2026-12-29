# Human–computer interaction across the Ozma mesh

**Beauty and engagement are design goals.** Specify how the interaction should
feel at rest, in use and on return. Apply the [interaction design research and
review criteria](interaction-design.md) alongside functional acceptance.

The [Intent UI integration plan and checks](intent-ui-integration.md) connect
Display actions to the controller's existing intent fulfilment path. Mesh
ownership governs who can invoke each action and where.

An activity belongs to its owner. Each endpoint offers an appropriate view
and a bounded set of interactions. A build can run on a workstation while a
panel shows progress and a personal desktop offers review. Closing the panel
should leave the build alone. The same principle applies to a call, a film,
a timer, or a remote session. Evaluate whether the person achieved their goal
and whether the interruption was welcome.

![Shared workshop panel and personal workspace, native fixture renders](mesh-hci-preview.jpg)

## Contract for P1, F3 and F5

1. **Owner and audience.** Resolve authority, room and recipient outside the
   renderer. Filter the activity catalogue, live fields and actions separately.
   Use opaque keys. Missing admission lists assume an already filtered trusted
   local catalogue. Never send a private catalogue to a shared client and rely
   on hiding its cards. Refresh on audience change, revocation or expiry.
2. **Role.** Each role specifies ordered activity rows and a starting key.
   Devices can expose different roles for the same process. No TV app or stock
   launcher is required by the shared layer. The TV adapter adds its own escape.
3. **Visibility.** `home` shows controls, `ambient` exposes approved glance
   fields with local navigation to controls, `quiet` yields no surface until
   explicitly invoked. An occupied or uncertain foreground also yields no
   automatic surface. Hosts must supply `occupied` from current evidence;
   offline fixtures assume idle. A null result must not blank a running app.
   If an earlier Ozma view needs withdrawal, dismiss only that owned view.
4. **Adaptation.** Fixed preserves the baseline, explicit allows feedback,
   context uses the current activity for initial focus, adaptive also permits
   choice-informed discovery. Explicit focus outranks context. Evaluate on
   entry, never steal focus during interaction. TV discovery honours hides
   in every mode. Persistence requires a separate decision.
5. **Action.** A focus hint never executes an operation. The authenticated
   host checks grants, replay, generation, availability and confirmation at
   invocation. Separate request acceptance from observed completion. Keep
   existing applications and their process lifetimes independent of each view.

## Implementation and checks

The [controller](../controller/mesh_hci.py) and [browser](../web/display/mesh-hci.js)
project the same trusted input into rows, start, visibility and glance keys.
`build_surface` compiles a native Display snapshot. See the standalone
[workbench fixture](../web/display/mesh-workbench.json) and the [TV adapter](../controller/tv_home.py).
The [review DAG](tv-home-experience.md#review-process) compares both engines
across 288 combinations using Node and Python, then exercises the browser UI.
Try `?profile=gaming&visibility=quiet&adaptation=context&activity=computer`
in the TV preview. Enter reveals the gaming layout with PC focused; Escape
hides it. `?profile=tv&visibility=ambient` shows the clock before TV controls.

## Activity and attention exercise

[`MeshActivities`](../controller/mesh_activity.py) is an in-memory coordinator
for one trusted host. Bind endpoints with separate read, control, input and
notification sets. Feed `observe` from an authenticated owner adapter with a
strictly increasing revision and a bounded lifetime. Expiry drops the view
and keeps the revision watermark. Only owner evidence can end an activity.

### Recognising a live activity

On home and explicitly invoked surfaces, `definition.meta.ozma_ir.composition.activities`
optionally maps each visible label field to a presentation hint. Plain profiles
without a composition carry the same map at `definition.meta.ozma_ir.activities`
so their layout remains unchanged (`ir.composition?.activities ?? ir.activities`):

```json
{"build.label": {"id": "ae591598beae466396c47008b1c32ff1", "mode": "view"}}
```

Look up `{build.label}` by its field name on the base card and any scoped
controls. Use the same visual cue for the same opaque ID (32 lowercase hex
digits). `control` means the snapshot includes at least one action for this
activity; `view` means it includes none. Keep disabled cards disabled and
resolve only existing actions through the authenticated host. Ignore missing
or malformed hints. Ambient pages omit these hints, and the normal audience,
read, role and attention checks still apply.

The ID survives progress, dismissal, handoff and authorised rebind. Rebinding
withdraws the old endpoint's controls and requires a fresh projection. Expiry,
end, replacement, privacy changes and host restart retire the ID. Owners must
signal `replaced=True` when reusing a live key for a different activity.
Discard stale hints with their snapshot; never use them for input, routing,
automatic focus, notifications or recovery.

### Control and attention

`claim` requires explicit consent. During `prepare` the source retains input.
Pass the returned local offer object to `accept` within ten seconds with both
destination readiness and consent. A declined, revoked or expired offer cannot
be reused. Reproject after a control change. `surface` returns a new definition
version per view; retain that version for `resolve`. `dismiss` releases input
without closing the owner's process. A changed endpoint binding or control
transfer conservatively invalidates active projections. Reproject them before
accepting more input. A passive view receives no wire actions. On explicit
wake request an invoked projection before enabling control.

`route` selects the first eligible visual destination in the host's approved
order. Unknown occupancy, quiet mode, missing grants or incompatible ambient
fields suppress the destination. A reservation blocks duplicate selection
until the original deadline. Use a stable occurrence ID and deadline; no
fallback broadcast or automatic replay. A reservation is not a delivery
receipt. Check recipient grants again immediately before actual delivery.

Run `python -m unittest controller.tests.test_mesh_activity` for the synthetic
workshop handoff, failed preparation, expiry, private transitions, occupied
screen routing and stale input checks. These run inside the review DAG.
The coordinator has no network listener or device operations. The host must
authenticate inputs, enforce replay protection and establish a new transport
epoch on restart. The following exercise models multiple controllers locally.
Network integration and actual notification delivery remain open.

### Two controllers and one application owner

[`ActivityOwner`](../controller/mesh_activity_owner.py) serializes control of
one activity at the process that can perform the operation. Each controller
has an independent `MeshActivities` registry. The host binds a `Seat` to an
authenticated peer and endpoint and checks grants using `admitted`. Supply a
fresh unique instance ID on every owner restart or activity replacement and
retire the prior executor before enabling the new one. One live executor is
an assumption; this exercise provides no election or split-brain recovery.

1. Acquire with consent, attach through `ActivityLink`, then project the view.
   Use `dispatch` for every effect. A local `resolve` alone cannot authorize it.
2. Prepare a transfer at the owner. The source retains control until the
   destination confirms readiness and consent. Acceptance changes the term
   immediately. If local admission then fails, request fresh control; never
   silently restore the old term. Offers last at most ten seconds.
3. On disconnect, drop local control and retain only fresh observations.
   Stop renewals. The owner waits for release or expiry (15 seconds by default,
   measured on its own monotonic clock) before granting a competing claim.
   Reconcile before rendering controls and on grant changes. No queued replay.
4. At execution the owner checks the seat, instance, term, current grant and
   increasing sequence. A trusted synchronous callback runs on the same serial
   loop. Exceptions consume the sequence and report an unknown outcome. Check
   actual application state before considering further action. Transport replay
   checks, renewal scheduling and asynchronous effect handling belong to the host.

Run `python -m unittest controller.tests.test_mesh_owner` for simulated links,
clock expiry, delayed input, grant loss, restart and late disconnect. These
checks use no sockets and carry no application data between machines.

### Join, leave and execution destination

For an application with one whole-activity controller, instantiate
`ParticipatingOwner` instead of `ActivityOwner`. Register `participate(seat, key)`
for membership and destination visibility, `admitted(seat, key)` for control,
`can_move(seat, key, destination)` for execution moves and a trusted synchronous
`move(destination)` callback. Supply the initial `destination` as an application
display label (1–64 printable characters, nonblank). Use unique, audience-safe
labels for approved destinations. Resolve them inside the application; never
use browser text as a network address or a command.

1. Offer **Join** on an eligible view. After an explicit choice, call
   `link.join(consent=True)` on the authenticated link. This checks live read
   access and application membership policy. A participant can follow the
   activity without taking control. **Leave** calls `link.leave()` and releases
   that seat's control and outstanding offers without stopping execution.
   Dismissal, rebind, replacement, expiry and disconnect also clear membership.
2. Acquire and attach separately as above. Both seats must join before a
   transfer. `prepare` and `accept` change only the controller. A move needs
   a separate explicit confirmation and destination readiness. Call
   `link.move_execution(version, sequence, destination, ready=True, consent=True)`
   from a current interactive control view. Use the same increasing sequence
   as `dispatch`. A successful move preserves the controller and changes the
   execution label. Reproject after membership, control or destination changes.
3. Return `True` only for confirmed execution at the requested destination,
   `False` for definite refusal with no change. An exception or ambiguous
   result consumes the sequence and leaves the destination unknown. Further
   effects are blocked until the application reads back settled state and calls
   `owner.observe_destination(label)`. Never resubmit an interrupted request.
   On disconnect the old term remains reserved until expiry but cannot issue
   effects or renew. Reconnect requires fresh join, control consent, binding
   and projection. The host must discard old transport messages.

For joined seats the existing `meta.ozma_ir.composition.activities` table
(or `meta.ozma_ir.activities` on plain profiles) adds two fields:

```json
{"build.label":{"id":"ae591598beae466396c47008b1c32ff1","mode":"view","role":"participant","destination":"Workshop"}}
```

Show `role: "participant"` for a joined observer and `role: "controller"`
for a joined seat with a projected action. `destination: null` means location
unconfirmed. Unjoined views omit both fields. These are presentation hints;
join, leave and move are authenticated host operations outside Display actions.

`python -m unittest controller.tests.test_activity_participation` exercises
these transitions with simulated applications and links on one event loop.
It models lost acknowledgements and partitions during commit. Transport,
application migration, crash recovery and browser event wiring remain host
responsibilities. Keep this whole-activity owner separate from scoped leases.

### Composing interaction across endpoints

Use `ComposedOwner` in place of the whole-activity owner when a single
process exposes independent controls. Register 1–16 named synchronous
operations or `IntentAction` registrations and an `admitted(seat, activity, scope)` predicate. Give each
endpoint explicit `(activity, scope, modality)` entries in `capabilities`,
alongside its existing read, control and input grants. A passive endpoint
gets read access only. Never run a separate whole-activity executor for the
same instance. The host supplies the operation callbacks once at registration.

Acquire `owner['text']` and `owner['volume']` independently, and attach each
through its own `ActivityLink`. Dispatch the current Display version, action
number, modality and sequence without an effect argument. Each capability
has its own lease, consent, transfer, sequence and revocation checks. A new
term can displace the old local claim before its disconnect arrives. Refresh
the source and destination views after transfer. Other endpoints keep their
existing action numbers until their own view changes. Reconcile all links
before projection and retire the entire owner on application replacement.

`CompositionTest` uses synthetic text and volume callbacks on the workbench
fixture. It tests transfer while a dial remains active, passive observation,
two controls on one endpoint, expiry and revocation. The callbacks record
operation names only. Text payloads, audio routing, hardware input and
cross-machine transport are outside this exercise.

### Provider updates and local restart policy

Pass `journal=ActivityJournal(path)` from `controller.mesh_activity_store`
to `MeshActivities` for one local SQLite authority. Use a private directory,
one journal per controller lifetime, stable opaque owner/activity/occurrence
keys and a reliable system clock. Close the journal on shutdown. Opening a
replacement increments the authority epoch; stale instances fail on the next
checked operation. Host dispatch must still validate its transport epoch.
The database retains revision watermarks (including ended activities), the
last issued Display version and up to 1024 occurrence IDs with wall-clock
expiry. It never persists display text, remote sessions, interaction grants,
offers, subscriptions or pending deliveries. Rebind and request fresh owner
observations after restart. A host must not replay cached provider snapshots.

Call `take_notice(occurrence, destination)` once immediately before sending.
Rebinding, dismissal, replacement, privacy changes and expiry cancel pending
delivery. After a crash even an unsent reservation stays suppressed until its
original deadline. This favours avoiding repeated interruptions over guaranteed
delivery. Never reuse an occurrence ID with a later deadline. Wall-clock jumps
can change the retention interval. No multi-host locking or durable scheduling
is provided.

`controller.mesh_activity_providers.observe_job` accepts explicit owner job
events, never scans processes. Signal a new instance with `replaced=True`.
`MoonfinActivity` requires a dedicated `read_only` key. Feed current Sessions
arrays to `update`, or explicitly await `sample(router)` from a trusted host.
Successful unchanged observations renew expiry. Provider errors propagate
without extending freshness. Only generic private play/pause state reaches the
registry. Neither provider starts a background loop. Tests use synthetic
observations and temporary databases (`controller.tests.test_mesh_recovery`).
For each new modality, test the same intent with a second endpoint, a private
field, an unavailable action, a busy foreground and a safe exit. Speech,
physical controls and nonvisual feedback require their own delivery adapters.
