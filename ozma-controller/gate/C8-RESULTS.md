# C8 core mDNS gate

Status: **PASS** (2026-12-15).

The full controller was run twice in a private network namespace with the
same Python-zeroconf fake node and peer: once with `--core-mdns`, and once
with the legacy discovery implementation. Both runs registered the fake node,
linked `peer-gate`, and exposed exactly one controller responder. The core
run's responder signature verified against its advertised identity; the
legacy run remained unsigned. Both runs advertised the same controller
instance ID, confirming that the core announcement uses the existing
controller identity. `GET /api/v1/peers/discover` returned `peer-gate` through
the core browse in the core run.

Captured check results are in `/tmp/c8-gates/c8/{core,legacy}.json`; worker
and core logs are in the same directory. Each check reports zero failures.
The gate exercises loopback multicast inside its isolated namespace and does
not establish behavior on physical network interfaces or across VLANs.
