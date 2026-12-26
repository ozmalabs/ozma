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

This is a local Display implementation. The example does not discover live
processes, transfer input ownership or route notifications between devices.
For each new modality, test the same intent with a second endpoint, a private
field, an unavailable action, a busy foreground and a safe exit. Speech,
physical controls and nonvisual feedback require their own delivery adapters.
