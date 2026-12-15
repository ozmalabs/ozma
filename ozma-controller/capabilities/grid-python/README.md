# grid-python: `controller/grid.py` as its own capability (S-grid, P1)

`ozma_grid_capability.py` runs the legacy grid code as the `grid` capability
through the Python capability SDK (`ozma_capability`, sdk-b2), with the K-grid
manifest (`../grid/manifest.json`).

* It imports `controller/grid.py` unchanged (`GridService`, `DeskInfo`,
  `FeedSource`) and serves the fifteen grid handlers copied from
  `controller/api.py` (`c4b9b5466`, lines 14825-14945) on a FastAPI app
  through the SDK's ASGI adapter. `_require_scope` is dropped: the core admits
  each request against the route's scope and the SDK checks the context
  again. Everything else, including the nine legacy defects listed in the
  contract, is the legacy code's.
* The controller embeds the file (`include_str!`), writes it to
  `<state>/grid/`, hashes it into the manifest's `artifact_sha256` and starts
  it through the workload backend when core-local `grid.implementation` is
  `python`:

  ```
  python -u ozma_grid_capability.py --manifest <signed manifest> --controller-dir <dir with grid.py>
  ```

  Environment: `OZMA_CAPABILITY_SOCKET`, `OZMA_CAPABILITY_LAUNCH_HANDLE` and
  the lease grant `OZMA_LEASES` (JSON, `ozma-grid/src/leases.rs`), all removed
  before the grid code is imported; `PYTHONPATH` to the SDK when it is not
  installed. The interpreter needs FastAPI, zeroconf and jsonschema
  (`grid.python` in the core config, default `--python`).

## Leases

| Resource | Delivered as | Used for |
|---|---|---|
| `state` (storage, exclusive) | directory in `OZMA_LEASES` | `GridService(data_dir=...)`. Every `_save` first checks the lease marker `.ozma-lease.json` and refuses to write once the core has given the lease to another owner. |
| `settings` (setting `grid`) | `settings.get` on the core | `grid.name`, `grid.port`; unset keys keep the legacy defaults `Ozma Grid`, 7381. |
| `mdns` (port `udp:5353`, shared) | granted or not | `GridService.start()` (announcement and health loop) when granted; the health loop alone otherwise. |
| `desk-health` (network, profile `grid-desks`) | allow list in `OZMA_LEASES` | `_check_desk_health` contacts a Desk only if the profile allows its address; otherwise the Desk counts as not answering. The native backend has no network isolation, so this check is the only enforcement. |

## Behaviour that differs from the legacy controller

Only what the split itself changes (see `../../gate/P1-RESULTS.md`): requests
are authenticated by the core edge, not by `auth_middleware`; CORS headers and
the Host-based service proxy of the legacy app do not apply to the grid
paths; and Desks outside the egress profile are not polled.
