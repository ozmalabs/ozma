# Matrix lessons for Ozma

The [project plan](../project-plan.md) owns release decisions. This DAG tracks a smaller question: which ideas from [Matrix](https://spec.matrix.org/v1.20/) can we demonstrate locally, and which need further qualification?

![Ozma work dependencies](roadmap.drawio.png)

[Editable DAG](roadmap.drawio). Each arrow means the source is needed to finish the destination. B separates the widget prototype from the room exercise (C). Q joins the four branches for local verification.

## Run locally

For automatic transfer, see [controller delivery](pair-delivery.md). The DAG's
federation branch requires OpenSSL for temporary local TLS identities.

For the Linux target, receiving Setup panel and native viewer, see
[Receive a shared window and camera](pair-setup.md).

From the Ozma root with the SDK submodule populated, Python 3.11+ with `pytest`, controller dependencies and `jsonschema` 4.18+, Node.js 22 and the Rust workspace dependencies cached for offline builds:

```sh
PATH="$PWD/.venv/bin:$PATH" python3 -B docs/matrix-lessons/check.py
```

The [runner](check.py) reads the edges directly from draw.io. Independent checks run concurrently. A failure blocks its descendants and produces a nonzero exit; other branches continue. Documentation checks confirm presence and local file links. They cannot prove a design works on a target.

## Evidence by branch

| Branch | Local evidence | Further qualification |
|---|---|---|
| R → U | [Python controller](../../ozma-node/tests/support/setup_controller.py), [Rust node loopback](../../ozma-node/tests/setup_recovery.rs), [first session](first-session.md) | Repeat in a browser with a real desktop. Loopback uses synthetic capture and input and a fresh controller test app for reapproval. |
| A → G, W → F | [Authority](authority.md), [scoped sync](sync.md), [workspaces](workspace.md), [bilateral sharing](federation.md), [required pairs](target-grants.md) and [loopback exercise](../../examples/matrix-federation/README.md) | The two-process fixture exercises sharing managers. Native QUIC tests exercise a separate target-issued profile. Cross-target commit remains open. |
| S → P → D, I | [Maturity](providers/maturity.md), [read profile](providers/profile.md), [directory](providers/directory.md), [Node/Python exchange](../../examples/provider-interop/README.md) | Draft SDK fixtures cover one read operation. No external implementation or device qualification is implied. |
| M, B, F → C | Incident delivery tests, widget projection tests and the offline room exercise below | Verify a real Matrix client and homeserver separately. |
| U, C, D, I → Q | Scheduler regressions and [view-only stream cutoff](../../examples/matrix-federation/README.md#view-only-stream-cutoff) | Test-only polling drives early withdrawal. The node enforces its own Setup TTL after controller loss. Independent window/camera isolation remains open. |

## Room exercise

```sh
node examples/matrix-workspace/room.mjs
node examples/matrix-workspace/serve.mjs
```

The first command combines the [view-only widget](../../examples/matrix-workspace/README.md) and the [Matrix notification example](../../examples/matrix-notify/README.md). The second serves the interactive fixture on [loopback](http://127.0.0.1:8765/examples/matrix-workspace/). Stop it with Ctrl+C.

Alice offers Bob a window and camera for 30 minutes. A simulated observation enters a temporary Ozma incident database. Alice's owner inbox produces a redacted Matrix notice; a retry uses the same transaction ID. The notice has no authority to change Bob's view. A separate local replacement removes the optional camera preview. Withdrawal or expiry removes the remaining preview. In the [federation scenario](federation.md) both tiles are required, so losing either stops the group. These are simulated views, with no media streams, room authentication or actual grants.

The runnable checks never send to Matrix. Explicit delivery is a separate opt-in plaintext-room example without end-to-end encryption. For a real lab, keep owner notices in a dedicated restricted room separate from the shared widget. Verify client embedding, disclosure consent and actual delivery independently.
