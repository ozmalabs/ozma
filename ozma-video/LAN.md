# Two-host AVC qualification

Use only an approved Linux sender and receiver on a private LAN. Build with
`cargo build --release --locked -p ozma-node --example ov_lan`. On the sender:

```sh
python3 -B ozma-video/lan.py target/release/examples/ov_lan RECEIVER_IP NEW.json --seconds 12
```

Requirements: compatible Linux binaries on both hosts, local Xvfb and xauth,
Python 3, an existing trusted SSH host key, batch SSH access, and a direct route
from the receiver to the sender's ephemeral UDP port. The harness accepts a
private IPv4 literal. It uses the current SSH identity. No package installation
or persistent service is required. `--fps 60` runs only the 60 fps pair.

The harness transfers the test executable over SSH, checks its digest and runs
it in a temporary directory. A disposable 1080p Xvfb screen contains a moving
white stripe. Each run uses a new native node, a 60-second view-only grant and
a freshly started viewer. The native offer and certificate go to the viewer on
stdin; **do not log sender stdout**. Media and refresh requests travel over
the pinned direct QUIC session. No input or audio is requested. Only the
synthetic screen should be used with this fixture.

Each rate runs clean and with deliberate first-fragment discards at the viewer.
The viewer requests a refresh and waits for a newer keyframe. Frame tuples are
`[sequence, elapsed_us, marker_x, decode_us, keyframe]`. Elapsed time starts at
the client connection request after receipt of the offer; startup excludes SSH,
process launch, and authority provisioning. Marker 1920 means absent. The test
measures decode, not scanout. No host clock subtraction is valid here. A clean
exit checks sender graph teardown; inspect failures and skipped sequences before
drawing conclusions about cadence. This is a synthetic LAN trial, not a WAN or
physical display qualification.
