# Human–computer interaction across the Ozma mesh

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
authenticate inputs, enforce replay protection, persist occurrence decisions
where required, and establish a new transport epoch on restart. Distributed
ownership, partition recovery and actual notification delivery remain open.
For each new modality, test the same intent with a second endpoint, a private
field, an unavailable action, a busy foreground and a safe exit. Speech,
physical controls and nonvisual feedback require their own delivery adapters.
