# Media cutover: dependency graph and execution plan

**Hold production traffic on Python.** The current [candidate](candidate.md)
has five sign-off findings and four manual gates: B1 handoff, G-core, Rust
parity and single-owner rollback. Twelve media issues feed the sign-off
decision. These counts describe different checks and must not be added.

An arrow means the source must finish before the destination can close.
Every incoming arrow is required. The graph shows remaining work for media,
using the [migration plan](../controller-capability-migration-plan.md) and
its completed P1 pilot as inputs. [Editable draw.io graph](remaining.drawio) · [PNG](remaining.drawio.png).

```mermaid
flowchart LR
  K["K · Contract decisions"] --> B["B · B1 handoff"]
  K --> L["L · Probe acceptance"]
  B --> I["I · Isolated Rust parity"]
  R["R · Rust shadow reads"] --> I
  T["T · Ticket rotation"] --> I
  S["S · Storage fencing"] --> W["W · Single-writer rollback"]
  I --> W
  I --> D["D · Deployment trials"]
  P["P · Replay provenance"] --> G["G · G-core verdict"]
  B --> G
  G --> C["C · Production cutover"]
  L --> C
  W --> C
  D --> C
```

## Wave 1 — parallel evidence

| ID | Assignment and result | Exit condition |
|---|---|---|
| K | Contract owners: [decision matrix](owner-decisions.md) prepared for both variants. | Select the variant, resolve the 12 issues and five sign-off findings, and record approvals against matching A3, A4, K-core, K-video-streams and M0 inputs. Rebuild both variants on input changes. |
| R | Media: [shadow worker](../../ozma-media-parity/README.md) exercises SQLite-backed reads through the HTTP edge. | Compare supported browse, playback, progress and Continue Watching results, permission failures and state changes with Python. Carry unsupported cases into I. |
| T | Service: [rotation](../../deploy/media/README.md) exercised with a dedicated signer and the previous public key. | Accept both cookies during overlap; remove the old verifier, restart, and require old/new status 401/200 with uninterrupted login validity. Passed on loopback. |
| S | Host: [four-store tests](multi-store.md) passed with disposable bindings. | Reject service on one missing, corrupt or stale binding; require complete retirement and explicit repair before readmission. Verify real filesystem enforcement separately in W. |
| P | Replay: [inventory check](replay-provenance.md) reports stale baseline keys despite matching harness and scenario hashes. | Core owners align A3 and controller inputs, recapture Python and provenance together and review the replacement baseline. Preserve the prior evidence. |

## Wave 2 — owner decisions and integration

1. **B after K — host and media owners.** Pin the [handoff](b1-review.md),
   resolve the [38 extra reservations and topic differences](descriptor.md),
   prove ABI negotiation against the agreed runtime and record recipient
   acceptance. Keep the deployed 1.5 default until accepted.
2. **L after K — media and video-streams.** Review the [18 probe exports](probe-qualification.md),
   link both consumers and compare the approved FFmpeg and format fixtures.
3. **G after P and B — core owners.** Replay the accepted host revision
   against the new baseline. Resolve the [17 disputed proxy steps](core-replay.md),
   WebSocket rejection semantics, integrated focus recorder and outstanding
   state ownership checks. Require an accepted judge result. B here pins the
   host under test; baseline preparation can proceed independently of K.
4. **I after B, R and T — media implementers.** Build the isolated capability
   against the accepted manifest. Cover remaining read filters, identities and
   provider cases, then progress writes, playback leases, HLS jobs, delivery,
   Jellyfin compatibility, receiver commands and events. Compare scopes, faults
   and observable state per operation. Shadow only reads. Use separate disposable
   fixtures for effects and never retry an ambiguous mutation automatically.

## Wave 3 — release rehearsal and decision

* **W after I and S — storage and operations.** Repeat the [crash matrix](cross-owner.md)
  with the actual worker, all four stores and surviving clients. Drain encoders,
  revoke grants, stop and reap the previous process, enforce filesystem isolation,
  then reopen. Require one writer and recover committed state on either side of
  the commit boundary. Keep writes disabled if retirement cannot be proved.
* **D after I — deployment owners.** On authorized staging hardware exercise
  physical Kodi across expiry, HTTPS redirects, audio/display removal, sustained
  hardware HLS and controlled Jellyfin failure and recovery. Capture latency,
  cleanup and credential containment. Recheck [browser cookie boundaries](browser-cookie.md).
* **C after G, L, W and D — release owners.** Check the pilot still applies,
  confirm all nine findings closed for the exact release inputs and obtain
  deployment authorization. Stop Python writes before granting Rust ownership.
  On scope drift, duplicate effects or recovery failure, halt admission and
  return ownership to Python only after proving Rust has stopped.

## Reproduce the local checks

From the repository root use the [media test prerequisites](../media-intent.md).
Keep HEAD stable during capture. The provenance command in the linked report
should currently return 1; it must never rewrite the baseline.

```sh
make media-contract-review
python -m unittest discover -s ozma-controller/gate/int1 -p 'test_*.py'
python -m pytest -q tests/unit/test_media_ticket_authority.py
make media-parity-test
make media-confined-owner-test
```
