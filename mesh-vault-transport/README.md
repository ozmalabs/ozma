# Mutually authenticated loopback policy trial

Run `cargo test --locked`. The operation trial uses two threads on IPv4
loopback, ephemeral in-memory certificates and TLS 1.3 via rustls. The server
checks the enrolled client certificate before the controller policy decision.
Only a fixed request and a decision byte cross the stream.

The enrolled device requires a separate grant. Missing delegation and device
removal deny access even after mutual authentication. A different client,
untrusted authority or wrong server name must fail before the operation.
This trial has no production enrollment, physical second node, credential
payload in the operation check, persistent trust, production mesh route or automatic replication.

The `trial` helper accepts a server-side test callback. It rechecks policy
after admission, including a case that removes the device before dispatch.
The companion OzmaOS `mesh-vault/join` test connects that callback to an
independently authorized encrypted store. The client receives one decision
byte. The harness owns both endpoints, all identities and the request scope.

## Encrypted image trial

`snapshot_trial` is separate from the operation check. The joined OzmaOS test
supplies a synthetic encrypted image of a fixed personal vault, plus a new
empty private staging file. An enrolled client requires explicit replica
approval, rechecked before the first byte. The length prefix limits transfers
to 4 MiB; copying streams between files without retaining the full image.
Discard staging on any failure. A successful transfer indicates only a synced
file. The receiving harness verifies an independently held digest, scope and
revision before restore. Unlock factors and expected digests never traverse
the stream. The test harness supplies trusted inputs, including a correct
source file; the transport does not inspect or classify its contents.

`snapshot_trial` runs both endpoints in one process. On Unix, build the
separate receiving executable with `cargo build --locked --bin snapshot-peer`.
From the joined harness call:

```rust,ignore
use mesh_vault_transport_trial::{process_snapshot_trial, Case};
let count = process_snapshot_trial(Case::Allowed, source, target, helper)?;
```

`source` and `target` are owned `std::fs::File` handles. Both must be regular
files; the process trial rewinds both and rejects nonempty staging. `helper`
is an absolute `&std::path::Path` to the trusted binary (normally
`target/debug/snapshot-peer` under this crate). A downstream Cargo dependency
alone does not build the binary. The result is `std::io::Result<u64>`.

The caller is the TLS server and runs the same replica policy checks. It
starts a fresh client process with a cleared environment. An unnamed Unix
socket on child stdin carries the ephemeral port, name test flag, pinned root,
client certificate and one-use client key. The helper connects only to
127.0.0.1. It writes the received image directly to the inherited staging file
on stdout. The parent checks child success and file length, then syncs staging.
Both processes enforce a ten-second budget for peer communication. The caller
kills and reaps the helper on failure. Local filesystem operations, including
sync, rely on responsive storage. The helper is a trusted fixture; never pass
an untrusted executable or real secrets. The tests use synthetic bytes to
exercise framing and policy; the joined harness supplies the encrypted image.

Both variants share one trusted host and harness. No production custodian, independent key
distribution, incremental synchronization, mid-stream revocation, automatic
activation or remote erasure guarantee is provided. The separate durable
metadata receipt does not certify the contents of a transferred file.
