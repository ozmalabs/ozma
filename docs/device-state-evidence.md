# Device state, confidence, and reconciliation

**Status: proposal.** Device existence, control capability, and knowledge of
current state are separate facts in the [Infrastructure IR](infrastructure-graph-ir-proposal.md).
A reachable, controllable device can have unknown current state. Model state
capabilities **per property and provider**, because one device may report
power, cache mode in a gateway, and expose no way to read fan speed.

## State capabilities

| Capability | What Ozma can establish |
|---|---|
| **Unobservable through this provider** | The device or control interface has no readable state. Keep requests and delivery receipts as history; optionally estimate state from independent evidence. No receipt proves the resulting physical state on its own. |
| **Stored or shadow state** | The device, remote, or gateway can return a value it stored. Record whose copy it is and what fed it. Reading a cache now does not make its contents current; reconcile against fresh readback or independent observation when available. |
| **Active readback** | A qualified poll samples a stated property. Record when and where it was sampled and whether the response is live or cached. A poll can fail or return partial coverage; neither establishes that the device or previous value is absent. |
| **Push or passive observation** | A device can report changes, or a separate observer can measure an effect. Keep the observation's scope and account for missed events, resets or periods without coverage. Event delivery without an initial snapshot may leave other properties unknown. |

These capabilities can coexist. An installed power sensor, tachometer, or
receiver is a separate observation provider with its own binding and coverage.
Declare independent writers such as remotes, physical buttons, timers and other
controllers. Their presence makes even fresh observations time-bounded.

## Represent knowledge without inventing state

Keep desired state, last command and acknowledgement, observations, and the
current estimate separate. An estimate can expose a candidate value or set of
plausible values; it need not pick a winner. Keep the scoped device/property and
incarnation, source and method, observed and ingestion times, coverage,
applicability, and supporting or conflicting evidence. Record why a candidate is
tentative or stale and what could improve it. A solver can qualify confidence as
`observed`, `inferred`, `tentative`, `conflicting`, or `unknown`, with freshness
tracked separately. Use numeric confidence only when the source supplies a
defined, calibrated model. A stale observation keeps its original provenance;
its usefulness for a present decision decays, not the historical record.

Example: an IR AC remote commonly sends a complete setting. Ozma can record
“sent cool/24 °C” and expose that as a tentative candidate. Someone else's
remote may have changed it; an IR receiver hearing a transmission still does
not prove that the AC accepted it. A power sensor may support “compressor
running” without establishing mode or setpoint. For an RF fan, “sent toggle”
with no reliable prior state leaves on and off possible. An independent RPM
reading can establish rotation at its sample time; whether that proves the
selected speed setting depends on the device and measurement coverage.

## Reconcile with the right amount of evidence

- Preserve cached and last-known values as historical facts, with explicit
  stale, conflicted, or unavailable status for present decisions. When a
  reboot, event gap, independent command, or failed outcome invalidates an
  estimate, mark the affected properties and seek fresh evidence if possible.
- Poll on demand or on a bounded schedule based on the property's freshness
  requirement and the poll's cost, using the existing
  [refresh model](routing/quality.md). Log poll failures and cache/live status.
  Do not substitute the desired or last commanded value when the poll fails.
- A fresh observation can reconcile the estimate without rewriting the intent
  or commandeering an external controller's policy. If an observed change
  disagrees with intent, assess it under the declared authority and policy:
  observe, propose, or reassert if explicitly allowed. When current state is
  uncertain, prefer an authorized absolute set over a relative action if the
  device supports it; do not blindly retry a toggle after a lost response.
- Apply the requirement's evidence aperture: a UI can show “last commanded:
  on; current state unverified.” A requirement that needs verified rotation
  remains `unknown` without qualifying evidence. Never turn a lack of evidence
  into `off`, `absent`, or success.

## Acceptance cases

Replay a one-way IR command followed by out-of-band control, an RF toggle with
unknown prior state and a lost response, and a pollable device whose gateway
first returns a stale cache and then live readback. Include a partial sensor
observation and an event gap. Verify that the
[observation store](mesh-observation-store.md) can show commands, observations,
and confidence changes in order without fabricating state between samples.
Verify that a historical assessment remains explainable while a current
assessment becomes unknown or changes on new evidence.
