# ozma-controller-mdns

Core mDNS of the Rust controller (plan node C8, decision DISC-MDNS-CORE):
the host's one mDNS endpoint, the node feed into the registry, the
controller announcement signed with the controller identity, and the browse
interface the core serves to capabilities as `mdns.browse` and
`mdns.service_changed`. Moved from R-discovery's `mdns` module
(`ozma-discovery/src/mdns/`, branch `controller-migration/r-discovery` at
`a4f028cb7`); peer handling stays in discovery.

The crate knows nothing about the capability host or the registry: the core
(`ozma-controller/src/core_mdns.rs`) gives it a `NodeFeed` (the registry,
source `mdns`) and an `AdSigner` (the C4 key store).

| Module | What | From R-discovery |
|---|---|---|
| `dns` | DNS wire codec (compression, cache-flush and QU bits, TXT, NSEC) | `mdns/dns.rs`, unchanged |
| `cache` | record cache with TTLs, cache flush, goodbyes, browsers (`Added`/`Updated`/`Removed`), resolution from the cache; no sockets | `mdns/engine.rs` state; `Updated` now only for received data, not expiry |
| `engine` | UDP 5353 sockets (IPv4 224.0.0.251, optional IPv6 ff02::fb), queries, resolution, responder | `mdns/engine.rs`; IPv6 and multi-address services new |
| `nodes` | `_ozma._udp` announcement → `nodeRegistration`, as `DiscoveryService._resolve_and_add` | `mdns/nodes.rs`; `camera_streams` strict JSON |
| `announce` | `_ozma-ctrl._tcp` record set, legacy controller ID, identity signature and its verifier | `mdns/peers.rs` `Announcement`; the cluster-key scheme (`mdns/auth.rs`) is not moved |
| `lib` | `MdnsService`: start/stop, node feed, one-shot `browse`, `set_watched` and `changes` | `mdns/mod.rs` minus the peer browser |

Not moved: `mdns/peers.rs` peer table and `controller_ad`, `mdns/auth.rs`
cluster-key signing and verification, `discover_controllers`. They are
discovery's peer handling.

## Sockets

One socket per address family, bound to port 5353 with `SO_REUSEADDR` and
`SO_REUSEPORT` (shared with other responders, as zeroconf binds it),
joined on every IPv4 interface address (zeroconf `InterfaceChoice.All`) or
the configured ones. IPv6 (ff02::fb, per interface index) is off by
default: legacy's `AsyncZeroconf()` with zeroconf 0.154 runs IPv4 only
(`autodetect_ip_version` answers `V4Only` unless given IPv6 addresses).

## Controller announcement

The record set legacy `announce_controller` registers, with legacy's
controller ID (`mesh_ca.controller_keypair.fingerprint()`, the same key the
C4 key store holds as `controller-identity`), plus the TXT entries
`id_key`, `id_kid`, `id_ts`, `id_addrs`, `id_sig`: an Ed25519 signature
under the key store's scoped domain
`ozma-controller-identity-v1/core/mdns-controller-ad`. The exact bytes are
in `src/announce.rs`; `tests/support/zc_helper.py` verifies them
independently in Python (PyNaCl).

## Tests

```sh
cargo test -p ozma-controller-mdns --offline
```

`tests/live.rs` re-executes each test under `unshare -rn` (loopback with
multicast routed to it, a veth pair with `fd00:5353::1/64` and
`fd00:5353::2/64`); nothing binds 5353 or sends multicast on a host
interface. They need `python3` with zeroconf 0.154 and PyNaCl
(`OZMA_MDNS_TEST_PYTHON` selects another interpreter).

Fixtures: `fixtures/mdns.json` is a byte copy of R-discovery's capture
(`ozma-discovery/fixtures/mdns.json`, SHA-256
`f02768421006a2e9a2d8a2713fe096dd6c4bdf19eab7656e9d6f564382de20aa`;
zeroconf 0.154.0, Python 3.12.3, legacy `DiscoveryService` at `d6e7d6537`).
`tests/support/zc_helper.py` starts from R-discovery's helper (SHA-256
`68f5b7c8…`) with interface selection, raw TXT and the signature check added.
