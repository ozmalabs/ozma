# Two-controller sharing exercise

Run from the Ozma root with Python 3.11+ and Node.js 22:

```sh
python3 -B examples/matrix-federation/demo.py
python3 -B -m unittest discover -s examples/matrix-federation
node --test examples/matrix-federation/demo.test.mjs
```

The [driver](demo.py) runs Alice and Bob in separate processes with separate temporary [SharingManager](../../controller/sharing.py) stores. An already paired IPv4 loopback connection carries offers, requests and status replies. The listener closes before either side exchanges data. The harness simulates local operator actions over a separate private pipe. Bob cannot approve his own request through the peer protocol.

Each round starts from a fresh offer for **both** a window and a camera. Bob reviews the offer, sees no tiles while waiting for consent, and retries the identical request after Alice approves. The second response must match the first admission. The trace prints only step names and visible tile IDs.

| Interruption | Expected result |
|---|---|
| Alice withdraws | Next status clears both tiles. |
| Alice replaces the camera | Both tiles disappear because both were required. |
| Alice reloads her sharing state | Previous admission cannot resume. |
| Withdrawal is withheld | Advancing Bob's monotonic clock past 30 minutes blanks his view without another message. |
| Bob disconnects | Bob retires the offer locally. |

Each round delivers a delayed success after closure and again after reloading Bob's store. Neither delivery may restore a tile. The [Node test](demo.test.mjs) checks the trace through the workspace presentation code.

## View-only stream cutoff

The separate [Setup integration harness](../../ozma-node/tests/support/federated_setup.py)
associates both required tiles with **one synthetic video stream**. Run it with the
controller test environment, Rust build dependencies and an initialized SDK:

```sh
PATH="$PWD/.venv/bin:$PATH" cargo test --locked -p ozma-node --features webtransport --test setup_recovery -- --ignored
```

The controller checks admission before accepting a view-only plan and again at
session start. The node has its own local consent step. The Rust receiver must
decode a frame before the driver triggers withdrawal, camera replacement or
simulated publisher deadline expiry. On loss of admission the fixture calls the
controller stop route for the bound session. The receiver checks for remote
closure without initiating a client disconnect. The full DAG runs this check
at Q after the Setup and sharing branches pass.

The controller-loss case instead requests a short Setup TTL and exits without
calling stop. The [session manager](../../ozma-session/src/lib.rs) records a
monotonic deadline at admission. The [node transport](../../ozma-node/src/transport.rs)
bounds the Setup media loop by that deadline and the session's absolute expiry,
checking wall-clock jumps at least once per second while scheduled. A retry or
late attachment cannot reset the timer. No controller or periodic supervisor
sweep is required for this cutoff.

The grant binding and polling are test-only. The node receives an ordinary
Setup session. It cannot learn about a new withdrawal during a partition; the
remaining session TTL bounds that exposure. Production admission must bind the
TTL to authenticated grant terms. These tests cannot show that two separate
capture sources are isolated, or that a browser erased its last visible frame.

## Limits

This is a controlled test of [bilateral sharing](../../docs/matrix-lessons/federation.md) using two controller sharing components. The harness supplies trusted pairing, serialized requests and explicit approval. It does not run two full controller web servers, authenticate remote peers, send Matrix events or transfer real pixels. Reloads recreate the corresponding controller component. The partition is simulated by withholding a reply. Expiry is checked when the projection is read. Production use still needs authenticated transport, target-side consent and isolation, actual media fencing, timely receiver blanking and teardown evidence. Never expose this fixture as a network service.
