# Mutually authenticated loopback policy trial

Run `cargo test --locked`. Two threads use separate TCP endpoints on IPv4
loopback, ephemeral in-memory certificates and TLS 1.3 via rustls. The server
checks the enrolled client certificate before the controller policy decision.
Only a fixed request and a decision byte cross the stream.

The enrolled device requires a separate grant. Missing delegation and device
removal deny access even after mutual authentication. A different client,
untrusted authority or wrong server name must fail before the operation.
This trial has no production enrollment, physical second node, credential
payload, persistent trust, production mesh route or automatic replication.

The `trial` helper accepts a server-side test callback. It rechecks policy
after admission, including a case that removes the device before dispatch.
The companion OzmaOS `mesh-vault/join` test connects that callback to an
independently authorized encrypted store. The client receives one decision
byte. The harness owns both endpoints, all identities and the request scope.
