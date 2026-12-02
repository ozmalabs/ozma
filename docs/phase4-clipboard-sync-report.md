# Phase 4 clipboard sync

The desktop profile now has an opt-in text-only latest-value sync path between
nodes that have the same explicit controller `owner_id`.

## Contract

- Enable `ozma-node --profile desktop --clipboard-sync --register-url <controller>`.
- Supply `--api-token <token>` and provision that exact value as the node's
  per-node token in the controller (`PUT /api/v1/nodes/{node_id}/token`, with
  controller write/admin scope). The controller-wide fallback token is not
  accepted for sync because it does not identify a node.
- Nodes poll every 500 ms and read/write text through the existing desktop
  clipboard controls. Images, history, pinning, and user clipboard ring APIs
  are outside this path.
- The controller keeps at most 50 events per owner in memory and only returns
  the latest event. Text is limited to 64 KiB UTF-8 and rejects NUL. Repeated
  content does not generate an echo event. Restarting the controller clears
  the queue; offline peers receive the current latest event while it remains
  in that bounded queue.
- Nodes without an explicit `owner_id` cannot publish or poll. Shared-node
  ACLs do not broaden this scope; only identical owner ids receive updates.

## Verification and limits

- Controller contract tests cover bearer identity, owner isolation, echo
  suppression, bounded queue behavior, revision replay handling, NUL, and text size.
- `python3 -m pytest tests/unit/controller/test_clipboard_sync.py
  tests/unit/controller/test_node_api_token_proxy.py -k clipboard -q` passed
  18 tests.
- `cargo test -p ozma-node --lib clipboard_sync --offline` passed 4 tests,
  including a fake-controller round-trip, local updates, echo suppression, and
  preserving a local change made while a poll is in flight;
  `cargo check -p ozma-node --bin ozma-node --offline` passed.
- Live Linux validation ran three real `ozma-node --profile desktop` processes
  against a disposable controller and separate Xvfb displays. Nodes A and B
  registered with distinct per-node tokens and the same explicit owner; node C
  registered with a different owner. Text copied with `xclip` on A arrived on
  B, text copied on B arrived on A, and neither value arrived on C. The run
  used throwaway local data and was shut down after the check. The controller
  emitted an unrelated optional widget-pack load warning during startup; it did
  not prevent registration or clipboard sync.
- Live behavior is validated for Linux X11 only. Wayland and Windows/macOS
  sync behavior are not validated. The standalone `ozma-clipboard` local
  IPC/history process remains separate from this latest-text sync path.
