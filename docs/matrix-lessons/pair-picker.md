# Choose a window and camera on a running Linux target

Use this optional workflow with [controller delivery](pair-delivery.md) and
the [dedicated mesh listener](pair-setup.md). Use a fixed peer as shown below
or [choose from a trusted registry](pair-recipients.md). Both modes have one
outbox and one pair at a time. The chooser runs on the target's desktop.
Window titles and the full camera list stay there. The transmitted offer
contains the `selected-window` alias and the selected camera's device path.

## Configure once

Run the target node, local chooser and sending controller as the same trusted
Linux user. The user needs access to the local X display and camera devices.
Use a composited 24-bit TrueColor X11 display on screen 0, `/usr/bin/python3`,
`python3-xlib`, `python3-tk` and a dedicated V4L2 camera. Avoid switchable
virtual inputs. Configure the node's `OZMA_OFFLINE_ADMISSION_CONFIG` and the
controllers' TLS identities first. Leave `OZMA_REQUIRED_PAIR_CONFIG` unset.

Create a user-owned mode `0700` directory, for example `/run/ozma/private`.
Set `OZMA_PAIR_PICKER_CONFIG` on the node to a user-owned mode `0600` JSON file:

```json
{
  "peer": "paired-peer", "client": "desk-client", "display": ":0",
  "minutes": 10, "output": "/run/ozma/private/pair.json"
}
```

Match `peer` to the configured receiving mesh identity and `client` to the
delivery client. Choose 1–30 minutes. Set `OZMA_PAIR_OUTBOX` on the sender to
the same `output` path. Set `OZMA_PAIR_PICKER_SOCKET` on the node, chooser and
sender to the same unused absolute socket path, e.g. `/run/ozma/private/picker.sock`.
Use a different path from the offer, state and key files. The node refuses
an occupied socket path. After an unclean exit, confirm that the old process
has stopped before removing a stale socket. Normal shutdown removes it.

## Prepare and send

1. Run `/usr/bin/python3 controller/pair_picker.py` on the target. Select
   **Discover sources**. The node checks the local socket peer's user ID and
   returns labels for up to 64 X11 windows and 32 camera devices. Discovery
   opens device descriptors and X connections without requesting frames.
2. Choose both sources within 90 seconds. Check the window title and XID,
   camera path, recipient, client, target and lifetime. Titles can change and
   are supplied by applications. There is no pixel preview. A resize, unmap
   or device replacement can invalidate the selection; rediscover if needed.
3. Select **Prepare offer**. The node checks the retained providers, issues
   two view-only grants and publishes a private file without overwriting an
   existing outbox. Lifetime starts at preparation. No offer is sent yet.
4. Review and send in Setup. The visible sender panel checks an empty slot
   every five seconds. The receiver still requests access and the target
   operator approves locally. Follow the [viewer instructions](pair-delivery.md).
5. After confirmed revocation or expiry, refresh Setup and choose **Clear
   completed offer**. This removes the outbox while keeping delivery history.
   Withdrawal alone requires waiting for expiry. Repeat without restarting
   the node. If a source disappears or the node restarts, the original pins
   cannot be recovered. Revoke the grants or wait for expiry before sharing again.

The socket is local to the node user. Any process running as that user can
request an inventory or prepare a pair. Do not share this account with
untrusted programs. Protect both the socket directory and the outbox.

## Verify without a physical camera

```sh
xvfb-run -a /usr/bin/python3 -B -m unittest controller.tests.test_pair_picker
OZMA_TEST_PICKER_TK=1 xvfb-run -a cargo test --locked --offline -p ozma-node --lib pair_selection
```

The second check drives Tk through the Rust socket with synthetic providers,
reopens the grant store, and prepares a second pair after revocation. X11
enumeration is tested separately on Xvfb. V4L2 enumeration uses fixtures.
Physical camera and cross-installation qualification remain open.
