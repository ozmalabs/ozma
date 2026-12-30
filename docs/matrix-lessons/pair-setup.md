# Receive a shared window and camera in Setup

This opt-in Linux lab workflow uses a dedicated [offline mesh listener](../core-c6-offline.md)
on the target. The receiver must be on the configured peer with access to that
listener. The controller manages requests and consent status. A separate native
client receives the QUIC media. This path does not use Matrix messages.

## Target operator

For selection while the node runs, use the [Linux source chooser](pair-picker.md).
The following static configuration remains available for startup provisioning.

Use a video-capable target with a composited local 24-bit TrueColor X11 window,
`/usr/bin/python3`, `python3-xlib`, and a dedicated V4L2 camera. Confirm that
the selected window and camera may be disclosed together. Do not select a
switchable virtual input. The window ID is decimal. Selection pins and opens
the camera at startup; transmission requires separate local consent.

Configure `OZMA_OFFLINE_ADMISSION_CONFIG` first. Use the dedicated authenticated
mesh interface, a 10/8 IPv4 listener on TCP 17385 and a separate QUIC port.
HTTP admission relies on the mesh for confidentiality. Verify the receiving
host routes that address through the mesh. Set `OZMA_REQUIRED_PAIR_CONFIG`
to a node-owned mode `0600` JSON file. Replace the example values including
the expiry (Unix seconds, in the future by no more than 30 minutes):

```json
{
  "peer": "paired-peer", "client": "desk-client",
  "display": ":0", "xid": 4194305, "camera": "/dev/video2",
  "generation": 1, "expires_at": 1800000000,
  "output": "/run/ozma/private/pair.json"
}
```

Create the output directory as the node user with mode `0700`. Use a fresh
absolute output path. The [node](../../ozma-node/src/pair_selection.rs) validates
the configured peer, pins both sources and provisions both grants using their
live incarnations. This configuration explicitly enables two source inputs to
one composite output. It doesn't increase the ordinary encoder track budget.

The output contains **both bearer credentials**. Use [controller delivery](pair-delivery.md) or transfer it through a trusted
private operator channel to the named peer. Keep it out of logs, browsers,
Matrix rooms and source control. The file alone does not prove listener readiness.
After restart or source loss retire the prior grants and select again with a
higher generation. Remove expired files. Unset the variable to disable selection.

## Receiving operator

Use a private directory on the receiving host. Set `OZMA_FEDERATION_PAIR_FILE`
to the transferred mode `0600` file and `OZMA_FEDERATION_HANDOFF_FILE` to a fresh
private path for the native client. Start the controller and sign in as an admin.

1. Open **Setup**. Check the target, window source, camera source and expiry.
2. Choose **Request view only for both**. The target operator checks and approves
   the pending local consent request on the target.
3. Choose **Refresh target consent**, then **Start receiver access**. Starting
   authorizes a native receiver. It does not show video in this browser.
4. On the controller host, as the same user, run the native client below. The
   handoff is single-use. Do not launch the headless check before the viewer.
5. Use **Stop receiver access** to terminate the session. The target operator
   can revoke either grant to retire both. Stop and revocation are distinct.

```sh
cargo run --locked -p ozma-client --features window --bin ozma-receive -- \
  --handoff "$OZMA_FEDERATION_HANDOFF_FILE" --window
```

The controller requires JWT admin authentication. Use a single controller
process and keep the offer at a stable path in an owner-only writable directory.
The controller stores a mode `0600` journal alongside the offer (`.journal`
suffix). It records session IDs, retired offer revisions and a handoff fingerprint.
It contains no grant credentials or session tokens. Preserve it across restarts:
deleting or restoring an older journal discards retirement history. At 1 MiB the
controller refuses further updates instead of dropping history.

After restarting the controller, open Setup to query the target for the known
session. Recovery never requests access or restarts the receiver automatically.
If a request reply was lost before the session ID was recorded, that offer is
retired. Revoke on the target before provisioning a replacement. Keep the offer
in place until Stop completes. If the target cannot confirm termination, revoke
locally and remove stale handoff files.

## Local verification

The DAG tests the Python receiving routes with a loopback peer and generated
video. It replaces the controller process after requesting access and again
after decoding, then checks that the same session can be stopped. To exercise
the actual receiver binary instead of the Rust test receiver:

```sh
cargo build --locked -p ozma-client --features window --bin ozma-receive
PATH="$PWD/.venv/bin:$PATH" OZMA_TEST_PAIR_WINDOW_BIN="$PWD/target/debug/ozma-receive" \
  xvfb-run -a cargo test --locked -p ozma-node --test federated_peer \
  setup_controller_pair_to_native_quic -- --ignored --exact
```

The Chromium panel test (`python3 scripts/test-receiving-panel.py` in
`controller/ui`) uses mocked HTTP. Neither check qualifies physical capture,
production mesh routing or the complete browser-to-hardware workflow.

See [required pair limits](target-grants.md#two-required-sources-on-one-node).
