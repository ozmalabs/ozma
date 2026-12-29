# Intent UI integration plan

Goal: exercise one existing typed intent through two independently authorised
surfaces. Keep provider selection, evidence and routing in their existing owners.

| Step | Existing boundary | Acceptance |
|---|---|---|
| 1. Trace entry points | [Setup preview](../controller/ui/src/pages/SetupPage.tsx), [voice terminal](../controller/voice_terminal.py), [routing](../controller/routing/intent.py) | Preview remains advisory. Use the same `Intent` and `fulfill` as the terminal. Leave stream constraints with routing. |
| 2. Bind controls | [ActionRef](../ozma-display-ir/src/model.rs), [compiler](../ozma-display-ir/src/translate.rs), [publisher](../controller/appliance_publish.py) | Preserve key, ID, label and declared permissions. Keep static parameters and provider metadata local. Reject ambiguous bindings. |
| 3. Consolidate execution | [Ownership](../controller/mesh_activity_owner.py), [fulfilment](../controller/intent_fulfillment.py) | Check the current view, modality, lease, sequence and permissions; delegate eligibility, matching, fallback and result semantics to `fulfill`. No synchronous callback bypass. |
| 4. Exercise continuity | [Workbench](../web/display/mesh-workbench.json) | Keyboard and touch resolve the same outcome across a transfer. Reject delayed input and lost grants. Never repeat an uncertain effect. |
| 5. Gate regressions | [Executable review](tv-home-review.drawio) | Run offline integration checks before Home and the aggregate report. Keep household trials manual. |

Scope: local controller and Display snapshots with synthetic providers. No live
application actions, automatic monitoring, new intent grammar or SDK change.

## Execution and host contract

The five steps above are implemented for a local workbench example. The
[shared fixture](../tests/fixtures/display_ir/mesh_intent.json) uses an
existing `ActionRef` with a host convention: `params.intent` identifies one
configured typed `Intent`. This is a local mapping, not a normative SDK field.
The Rust compiler emits the public `compiled` action. The Python projection
must match it. The intent key and provider list stay with the controller.

1. Register [`IntentAction`](../controller/mesh_intent.py) with trusted
   action metadata, typed intents, declarations, operation handlers and
   predicates for permission strings and provider grants. Use the resulting
   registration as a `ComposedOwner` operation. Keep plain callbacks for
   existing synchronous local controls. Do not register a second callback
   for the same intent or derive permissions from client-supplied data.
2. After consent and attachment, reconcile links before projection. Bind the
   view generation, authenticated modality and increasing sequence to the
   transport session. Pass the decoded `ActionInvoke` to `dispatch_invoke`.
   Dynamic parameters are unsupported. The application host must supply the
   sequence; the Display idempotency key is not an ordered sequence.
3. The link consumes the sequence once and passes the typed intent to
   `fulfill` in declared order. Authority, current view and grants are checked
   before each provider. Transfer can stop fallback; it cannot undo an effect
   already started. A provider must check authority at its own final commit
   when it queues work. Keep results with the original authorised recipient.
   `LAUNCHED` remains distinct from `FULFILLED`; exceptions yield `UNKNOWN`.

## Verification

- `python -m unittest controller.tests.test_mesh_intent` exercises the browser
  wire encoder, controller decoder, desktop keyboard, panel touch, transfer,
  permission withdrawal, conflicting IDs and unknown outcomes.
- `cargo test --locked --offline -p ozma-display-ir --test mesh_intent`
  checks the same fixture against the Rust Widget IR compiler separately.
- `python -m pytest -q controller/tests/test_intent_fulfillment.py` covers the
  existing resolver and terminal. Run the [review DAG](tv-home-experience.md#review-process)
  to include ownership and browser regressions.

The example uses simulated input and providers. Transport session binding,
live provider registration and physical UI qualification remain host work.
Setup's semantic preview and the stream routing engine are unchanged.
