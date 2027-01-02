# Deliver a pair between two controllers

The sender needs local access to the [target's private offer](pair-setup.md).
The [Linux source chooser](pair-picker.md) can prepare it on demand.
Use one Linux process per controller with JWT admin authentication. This opt-in
profile supports one named recipient or a [sender registry](pair-recipients.md)
with one selected recipient per offer. Neither browser receives grant credentials.
To receive from more than one sender, use [independent inboxes](pair-inboxes.md).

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
While visible and waiting for an offer, receiving Setup checks every five
seconds and announces incoming offers. Follow the [receiving
instructions](pair-setup.md#receiving-operator). Delivery never requests access
or starts a viewer. Target-local approval is still required.

**Withdraw offer** queues removal of the exact revision. The recipient records
retirement before acknowledging, removes its matching handoff and attempts to
stop any known session. **Withdrawn** confirms inbox removal only. Revoke the
grant on the target for authoritative termination, especially during partitions.

**Revoke both grants** is a separate action available on a delivered offer.
The receiver blocks new requests, removes the handoff and asks the target to
revoke the exact pair through `POST /api/v1/required-pair/revoke`. The target
checks both credentials and their mapped peer, saves both revocations, and
checks that associated sessions are terminal before replying. A credentialed
receiving peer can also relinquish its own pair directly. Lost replies can be
retried. The receiver records success before acknowledging the sender.

The sender trusts the pinned receiver's report; there is no independently
signed target receipt. If either link is down, use local target revocation.
Expiry without confirmation is reported separately. Keep the original outbox
until confirmation or expiry. Withdrawal removes the receiver's credentials
and therefore precludes later remote revocation through this flow.

## Launch on the receiving Linux desktop

Build `cargo build --locked -p ozma-client --features window --bin ozma-receive`.
Install the binary as `ozma-receive` in a trusted directory. Set
`OZMA_FEDERATION_VIEWER_BIN` to its absolute path on the receiving controller.
Run that controller as the desktop user with a working `DISPLAY` or
`WAYLAND_DISPLAY`. The executable and its parent directories must be owned by
root or that user and protected from other writers. Avoid symlinks.

After approval and Start, **Open native viewer** launches on the controller's
desktop, even if the admin browser is remote. Enable this only where admins
are trusted to open a window there. Setup checks the active session and exact
handoff again and reserves one launch before starting the process. A failed
spawn consumes that reservation. Launch status does not prove playback.
The manual handoff workflow remains available without this configuration.

To exercise the real viewer against synthetic sources on a private display,
set `OZMA_FEDERATION_VIEWER_BIN` as above and use the controller Python environment:

```sh
OZMA_TEST_SETUP_LAUNCH=1 xvfb-run -a cargo test --locked --offline -p ozma-node \
  --test federated_peer setup_controller_pair_to_native_quic -- --ignored --exact
```

This uses two TLS identities on loopback, FastAPI's test client and a real
QUIC node. The test captures the first decode message and exercises Stop and
Revoke separately. The production launcher discards receiver output.

Keep `.delivery`, `.inbox` and `.journal` alongside their slots. Deleting or
rolling back state loses replay history. Reprovision deliberately on pin changes.
State files fail closed at 1 MiB. The [tests](../../controller/tests/test_pair_transport.py)
use temporary OpenSSL certificates with real loopback TLS. Browser checks use
mocked HTTP. Two deployed mesh installations remain unqualified.
