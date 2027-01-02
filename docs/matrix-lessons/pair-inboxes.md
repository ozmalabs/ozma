# Receive from several trusted senders

Bob can receive a window and camera from Alice and a separate pair from Carol.
Each sender gets one inbox, a dedicated TLS port and a separate Setup card.
The receiving controller can also send using the [sender registry](pair-recipients.md)
or a fixed outbound link. A sending target still has one active picker pair.

## Configure Bob

Use one controller process with JWT administrator authentication. Follow the
[TLS provisioning instructions](pair-delivery.md) and verify each sender's leaf
certificate fingerprint independently. Create a dedicated user-owned directory
with mode `0700`, separate from any outbox. Keep it across restarts.

Set `OZMA_PAIR_INBOX_CONFIG` to the absolute path of a controller-owned, mode
`0600` JSON file. Leave `OZMA_FEDERATION_PAIR_FILE` and
`OZMA_FEDERATION_HANDOFF_FILE` unset. Remove the old receiving configuration;
`OZMA_PAIR_DELIVERY_CONFIG` is optional here and may only specify `role: send`.
Retire prior offers first. Existing single-inbox journals are not imported.

```json
{
  "recipient": "bob", "address": "10.200.96.2",
  "directory": "/var/lib/ozma/private/incoming",
  "ca": "/etc/ozma/ca.pem", "cert": "/etc/ozma/bob.pem", "key": "/etc/ozma/bob.key",
  "senders": [
    {"sender":"alice", "target":"studio", "origin":"http://10.200.96.1:17385",
     "client":"bob-desk", "port":17401, "peer_sha256":"ALICE_LEAF_SHA256"},
    {"sender":"carol", "target":"lab", "origin":"http://10.200.96.3:17385",
     "client":"bob-desk", "port":17402, "peer_sha256":"CAROL_LEAF_SHA256"}
  ]
}
```

Replace each placeholder with 64 lowercase hexadecimal digits. Configure
1–8 distinct sender names, pins, target origins and ports. Names use ASCII
letters, numbers, underscores, hyphens and dots, with no leading dot (128
characters maximum). Assign one port per sender and restrict access to that
sender on the authenticated mesh. Alice sends to Bob on 17401; Carol uses
17402. Both pin Bob's certificate. Each target must independently authorize
Bob's mesh identity and route its admission endpoint through the mesh.

The controller binds all configured ports before starting any listener. If a
bind fails it releases the others. Registry changes require a restart. An
existing inbox binds the sender name and pin, receiver name and pin, target,
origin and client. Retire outstanding grants before identity changes, preserve
the old directory and reprovision with a fresh directory. Removing an entry
alone leaves its grants and private files in place.

## Review in Setup

Each visible offer identifies its sender and target. Request, check approval,
start, launch and stop independently. For manual launch the private handoff
is `<directory>/<sender>.handoff`. For the desktop launch button configure
`OZMA_FEDERATION_VIEWER_BIN` as described in [viewer setup](pair-delivery.md).
An offer alone never opens a viewer. Browser responses omit credentials.

The admin endpoint `GET /api/v1/federation/pair` lists configured sender names.
Each `/api/v1/federation/pair/inbox/<sender>` uses the existing receiver API
with its own revision, lock, offer, retirement history and session journal.
The legacy unscoped action endpoints are disabled in this mode.

## Qualification

`controller/tests/test_pair_transport.py` sends two concurrent offers through
real loopback TLS, rejects a sender on the wrong port, reconstructs the receiver,
then withdraws one offer while the other stays active. Target admission is
simulated. Separate tests cover viewer process isolation and Chromium card
interactions.

For the graphical integration test, install the window-enabled receiver as
described in [viewer setup](pair-delivery.md), set `OZMA_FEDERATION_VIEWER_BIN`
and use the controller Python environment:

```sh
xvfb-run -a cargo test --locked --offline -p ozma-node --test federated_peer \
  two_inboxes_to_native_viewers -- --ignored --exact
```

This test uses two Rust target backends, three TLS identities, two receiving
ports, one FastAPI test client and two real native viewers. It verifies both
first decodes and checks that stopping Alice's session leaves Carol's viewer
and target session active. It uses synthetic sources, loopback addresses and
a test admin callback. Separate deployments, sustained playback and physical
camera capture remain unverified.
