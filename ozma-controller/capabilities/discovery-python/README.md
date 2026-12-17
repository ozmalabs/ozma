# discovery-python: the legacy discovery code as its own capability (S-discovery, B6)

`ozma_discovery_capability.py` runs `controller/auto_configure.py`,
`node_reconciler.py` and `discovery.py` (unchanged) as the `discovery`
capability through the Python capability SDK (`ozma_capability`, sdk-b2),
with the K-discovery manifest (`../discovery/manifest.json`). It is the
proof that the generic selection (`src/selection.rs`) is not grid-specific;
it is not a finished S-discovery.

* The nine discovery handlers are copied from `controller/api.py`
  (`733d4ab04`) without `_require_scope`; the core admits each request
  against the manifest route's scope.
* The legacy code's `AppState` is replaced by `CoreState`: `state.nodes` is a
  cache of the core's `nodes.list` (refreshed every second), `add_node` is
  `nodes.upsert` with source `auto-configure`, `events.put` publishes
  `org.ozma.controller.discovery.device_discovered`. The core bridges
  `nodes.*` to main.py's registry (`src/core_service.rs`) and forwards the
  topic to the legacy event bus, until it owns the registry (C lane).
* Started by the controller when `capabilities.discovery.implementation` is
  `python`, with `OZMA_LEASES` (P1 format, `src/delivery.rs`) and
  `OZMA_API_PORT`.

## Leases

| Resource | Delivered as | Used for |
|---|---|---|
| `state` (storage, exclusive) | directory in `OZMA_LEASES` (default `controller/auto_configure_data`) | `AutoConfigureManager(data_dir=...)`; `_save` checks the lease marker and refuses once fenced |
| `settings` (setting `discovery`) | `settings.get` | not read; the `Config` defaults apply, as in main.py |
| `mdns` (port `udp:5353`, shared) | granted or not | `GET /api/v1/peers/discover` (its own `AsyncZeroconf`) |
| `lan-probes` (network, profile `lan-discovery`) | allow list | a device is fingerprinted only if the profile allows its address |

## What stays in the legacy controller

`DiscoveryService` (`legacy/split_services.json`, `retained`): its mDNS node
browser feeds the registry, and main.py wires its controller announcement
and peer browser into WireGuard peering. Moving it needs the core's own
registry, `identity.public_keys`, and mesh-connect subscribing to
`discovery.peer.*`. `peers/discover` skips this controller's own
announcement by address and API port, where the legacy code compares with
the record it registered.

`NodeReconciler`'s explicit bindings are memory only, in the legacy code
too: they do not survive a switch, as they do not survive a restart.
