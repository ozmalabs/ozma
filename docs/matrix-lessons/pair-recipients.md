# Choose a trusted receiving installation

Alice can choose among 1–32 preconfigured installations when preparing a
[Linux pair](pair-picker.md). One installation receives each offer. Alice
must retire the current pair before sharing another. A receiver can configure
[separate inboxes for up to eight senders](pair-inboxes.md).

## Provision identities

Configure the [authenticated mesh and TLS link](pair-delivery.md) first.
Give each controller a unique certificate under the configured CA. On each
receiver, obtain the SHA-256 fingerprint of its own leaf certificate:

```sh
openssl x509 -in /etc/ozma/receiver.pem -outform DER | sha256sum
```

Verify the 64 lowercase hexadecimal digits directly with that installation's
operator through an independent trusted channel. On Alice's node, ensure
the offline mesh `peers` map assigns each receiver's IPv4 address to its
exact identity. Receiver names and client IDs are case-sensitive, 1–128 ASCII
letters, digits, underscores, hyphens or dots, with no leading dot.

On Alice's node and sending controller, set `OZMA_PAIR_RECIPIENTS` to the
same absolute path. Use a regular file owned by their shared user, mode
`0600`, at most 32 KiB. Replace the placeholders with verified fingerprints:

```json
[
  {"recipient":"bob", "client":"bob-desk", "peer_sha256":"BOB_LEAF_SHA256",
   "address":"10.200.96.2", "port":17400},
  {"recipient":"carol", "client":"carol-desk", "peer_sha256":"CAROL_LEAF_SHA256",
   "address":"10.200.96.3", "port":17400}
]
```

Names, addresses and fingerprints must be unique. Use the desk's mesh address
and a listener port from 1024 to 65535. The target cross-checks each address
against its mesh map. Keep the existing picker socket and outbox settings.
Omit `peer` and `client` from Alice's `OZMA_PAIR_PICKER_CONFIG`:

```json
{"display":":0", "minutes":10, "output":"/run/ozma/private/pair.json"}
```

Alice's `OZMA_PAIR_DELIVERY_CONFIG` contains the shared sender settings:

```json
{
  "role":"send", "sender":"alice", "target":"studio-node",
  "origin":"http://10.200.96.1:17385", "ca":"/etc/ozma/ca.pem",
  "cert":"/etc/ozma/alice.pem", "key":"/etc/ozma/alice.key"
}
```

For receive-only Bob and Carol, leave `OZMA_PAIR_RECIPIENTS` unset. Use the [single-peer
receiver configuration](pair-delivery.md), with Alice's sender ID, target and
origin, that receiver's own name, client, address, port, certificate and key,
and **Alice's** fingerprint as `peer_sha256`. Upgrade all parties before
using this mode. The new offer includes `recipient_sha256`, which the receiver
compares to its own certificate. Old receivers reject this field.

## Send, retire and change recipients

1. In the desktop chooser, select the window, camera and intended recipient.
   Check the client and fingerprint. No recipient is preselected. Preparing
   binds both target grants to that peer and client.
2. In Setup, verify the full fingerprint and review both sources before sending.
   The browser submits only the offer revision. The sender uses the locally
   registered endpoint and pin. A delivery failure never selects another peer.
3. Revoke the grants and clear the completed offer, or wait for expiry and
   clear it. Prepare the next pair for any registered recipient. No restart
   is required to switch among provisioned installations.

The registry is loaded at startup. Before editing it, retire active grants,
clear the outbox and keep `.delivery` history. Restart the node and sender
after changes. When upgrading a single-peer sender, its retired history is
preserved on the first registry queue write. Use a separate outbox for any
later return to single-peer mode. Preserve the previous journals.

Removing a peer does **not** revoke its existing grants. If removal or a
changed identity blocks delivery, revoke on the target. Setup allows clearing
an expired blocked offer by exact revision. Restoring the original configuration
can resume unexpired queued work. Review pending operations before doing so.

## Evidence and limits

The controller tests use distinct Alice, Bob and Carol certificates over
loopback TLS, including a deliberately misrouted connection, controller
reconstruction, registry reordering and endpoint changes. The three-identity
test simulates the target revocation response. Separate Rust tests exercise
real grant persistence, peer isolation and clock rollback. The Tk integration
uses synthetic sources. Dynamic onboarding, simultaneous offers, and three
independently deployed installations remain outside this qualification.
