# Deliver a pair between two controllers

The sender needs local access to the [target's private offer](pair-setup.md).
Use one Linux process per controller with JWT admin authentication. This opt-in
profile supports one named recipient. Neither browser receives grant credentials.

## Configure the link

Provision distinct TLS certificates and keys under a private CA. Each peer checks
the CA chain and pins the exact SHA-256 fingerprint of the other leaf certificate.
Verify fingerprints independently. Use 64 hex digits without separators. Keep
the key and config as regular files owned by the controller user, mode `0600`.
Use owner-only writable directories and absolute paths for offers and state.

Set `OZMA_PAIR_DELIVERY_CONFIG` on each controller. Example sender file:

```json
{
  "role": "send", "sender": "lab-controller", "recipient": "paired-peer",
  "target": "lab-node", "origin": "http://10.200.96.2:17385",
  "client": "desk-client", "address": "10.200.96.1", "port": 17400,
  "ca": "/etc/ozma/ca.pem", "cert": "/etc/ozma/lab.pem",
  "key": "/etc/ozma/lab.key", "peer_sha256": "REPLACE_WITH_RECEIVER_CERTIFICATE_FINGERPRINT"
}
```

On the receiver change `role` to `receive`, use its own certificate and key and
pin the sender certificate. Keep both names, target, client, origin and receiver
address identical. `recipient` must match the target's configured peer. Use a
fresh target offer containing that field. Restrict the listener to the sending
peer on the mesh. Delivery uses TLS 1.3. The separate node HTTP listener relies
on authenticated mesh routing.

* Sender: set `OZMA_PAIR_OUTBOX` to the node output file. Keep the file unchanged
  until withdrawal is acknowledged or the offer expires.
* Receiver: set `OZMA_FEDERATION_PAIR_FILE` to a dedicated empty destination and
  `OZMA_FEDERATION_HANDOFF_FILE` to a different private destination.

## Review, send and withdraw

In Setup, review both sources and recipient, check the view-only confirmation
and choose **Send view-only offer**. Pending work retries every five seconds
until acknowledgement or expiry. Choose **Refresh offer** to check progress.
Open or reload Setup on the receiving controller and follow the [receiving
instructions](pair-setup.md#receiving-operator). Delivery never requests access
or starts a viewer. Target-local approval is still required.

**Withdraw offer** queues removal of the exact revision. The recipient records
retirement before acknowledging, removes its matching handoff and attempts to
stop any known session. **Withdrawn** confirms inbox removal only. Revoke the
grant on the target for authoritative termination, especially during partitions.

Keep `.delivery`, `.inbox` and `.journal` alongside their slots. Deleting or
rolling back state loses replay history. Reprovision deliberately on pin changes.
State files fail closed at 1 MiB. The [tests](../../controller/tests/test_pair_transport.py)
use temporary OpenSSL certificates with real loopback TLS. Browser checks use
mocked HTTP. Two deployed mesh installations remain unqualified.
