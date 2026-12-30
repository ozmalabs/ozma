# Ozma owner inbox → Matrix

Standalone, opt-in Python 3.10+ example (standard library). No subscription,
controller changes or background worker. From the Ozma repository root:

```sh
python3 examples/matrix-notify/matrix_notify.py --demo
printf '%s\n' '{"incident_id":1,"notice":"observer-reports-unreachable"}' |
  python3 examples/matrix-notify/matrix_notify.py --source lab-01
python3 -B -m unittest discover -s examples/matrix-notify -v
```

Both previews print JSON `{txn_id, content}` offline. Tests use a temporary
`DirectOwnerIncidents` database and mock HTTPS. The demo flag excludes live sends.

## Collaboration demo interface

Pass **one** JSON object from `DirectOwnerIncidents.inbox(owner)` on stdin after
local dispatch. The caller must authenticate the owner, select a fresh notice
and authorize its disclosure to the configured audience. Inbox history can
include closed incidents; check `inspect(owner, incident_id)["status"]` before
forwarding. Never accept untrusted room events as input. The CLI cannot verify
provenance. With this directory on the Python import path, the equivalent is
`matrix_notify.preview(entry, source)` or, for explicit delivery,
`matrix_notify.send(entry, source, homeserver=origin, room_id=room, token=token)`.
The latter returns the transaction ID or raises `NotifyError` on delivery failure.

Use a stable, unique, non-secret `--source` per database incarnation (1–128
letters, digits, dots, underscores or hyphens). Rotate it if IDs are reset.
The transaction ID hashes the versioned source, incident ID and notice type.
Extra fields are ignored. Only a fixed English `m.notice` is sent; no owner,
host, incident ID, evidence, links or commands appear in its body. The hash is
correlatable and guessable; timing and routing metadata remain visible.

## Explicit live delivery

**Plaintext rooms only.** HTTPS protects transport. This example has no Matrix
end-to-end encryption, key management or device verification. Homeservers,
federated peers, bridges, room members and future history readers may see the
notice. Use a dedicated restricted room only if that exposure is acceptable.
Before each PUT the provider checks `m.room.encryption` and proceeds only on
Matrix `404 M_NOT_FOUND`. This relies on a truthful server and can race a room
state change. Do not use where encryption is required.

Configure a dedicated joined bot allowed to send `m.room.message`. Supply via
the process environment:

- `OZMA_MATRIX_HOMESERVER`: trusted HTTPS origin only, optional port; no discovery or redirects.
- `OZMA_MATRIX_ROOM_ID`: fixed internal room ID starting with `!`, never an alias.
- `OZMA_MATRIX_ACCESS_TOKEN`: inject privately from a secret manager. Keep HTTP debugging off.

Add `--send` to the stdin invocation only after configuration. The CLI prints
`{"accepted":true,"txn_id":"…"}` on homeserver acceptance. This provides no
read receipt. Failures exit nonzero without dumping tokens or response bodies.
An interrupted PUT may already have succeeded. No automatic retries or durable
deduplication: retry with the same source, entry, room and bot session to reuse
the same Matrix transaction path within the server's deduplication window.

Room membership, reactions and replies confer no Ozma authority. No inbound
listener exists. Delivery cannot acknowledge or resolve incidents, grant access,
or alter the controller's local delivery ledger.
