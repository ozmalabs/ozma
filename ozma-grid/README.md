# ozma-grid

The grid capability in Rust (plan node R-grid.impl): contract
`org.ozma.controller.grid` 1.0 (K-grid, `ozma-controller/capabilities/grid/`)
on `ozma-capability`, with the behaviour of `controller/grid.py` and its
handlers in `controller/api.py`.

Status: development (P1 pilot). Runs as a process capability
(`ozma-grid-capability`) or in process (`GridCapability`), selected by the
controller's core-local `grid.implementation = rust` and `grid.rust_mode`.

## Parity

Every legacy behaviour is kept, including the nine defects listed in
`contract.md`; the fixtures mark none of them as an intended fix:

1. missing `id`/`host`/`feed_id`/`desk_id` or a body that is not JSON: 500
   `Internal Server Error` (text/plain);
2. `PUT /desks/{id}` sets any field without type checks, including `id`,
   `online`, `last_seen`; a changed `id` leaves the registry key as it was;
3. unregistering an unknown Desk answers `ok: true`; releasing a claim the
   caller does not hold answers `ok: false`;
4. `DELETE /claims/{mark}` reads `desk_id` from the query, else from the body
   only when `content-type` is exactly `application/json`;
5. `unsubscribe` accepts an empty `desk_id`, `subscribe` answers 400;
6. `last_seen`/`claimed_at` are `CLOCK_MONOTONIC` seconds (the clock
   `time.monotonic()` reads on Linux), persisted;
7. the health loop polls `http://<host>:<port>/api/v1/status` without
   credentials or TLS every 5 s (4 s budget per Desk);
8. the mDNS record announces `grid.port` (default 7381), which nothing binds;
9. no `feed_offline` event and no release notice on claim transfer.

Request values are stored as JSON values and compared, hashed, sorted and
truth-tested with Python's rules (`pyvalue`); responses and the state file
keep Python's key order (`ordered`); routing is FastAPI's, on the decoded
path. Not reproduced (see `ozma-controller/gate/P1-RESULTS.md`): integers
beyond 64 bits (stored as f64), `NaN`/`Infinity` in bodies (rejected with 500
instead of stored), key order inside objects a client sends in a field
(sorted), and setting a `DeskInfo` method or dunder through `PUT` (500
without the in-memory corruption Python suffers). One more legacy defect
found while porting, also kept: `_do_failover` saves the state only when it
transferred a claim, so claims it dropped are back after a restart.

## Leases

`LeaseGrant` (`leases.rs`) carries what the core granted per manifest
resource: the `state` storage directory, the `settings` name (read with
`settings.get`), the `mdns` port lease, and the `desk-health` egress profile
`grid-desks` as an allow list. The storage lease is fenced: the core writes
`.ozma-lease.json` (holder, epoch) before starting an owner; `Store` reads
the epoch once and refuses every later write when the marker changed.
`grid_state.json` is the legacy format, so the legacy, Python and Rust
implementations hand state to each other.

## Tests

`cargo test -p ozma-grid`: Python value semantics, egress rules, storage
fencing, and the 42 steps of `fixtures/http.json` replayed against the
handlers in isolation. The edge, auth and switching are tested in
`ozma-controller` (`tests/grid.rs`, `gate/run_p1_gate.sh`).
