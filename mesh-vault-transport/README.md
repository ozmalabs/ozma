# Mutually authenticated loopback policy trial

Run `cargo test --locked`. Two threads use separate TCP endpoints on IPv4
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

Both endpoints are in one process. No production custodian, independent key
distribution, incremental synchronization, mid-stream revocation, automatic
activation or remote erasure guarantee is provided. The separate durable
metadata receipt does not certify the contents of a transferred file.
