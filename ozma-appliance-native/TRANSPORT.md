# Native room timer transport

The default desktop and packaged VIDAA builds include the `network` feature.
Run `transport::run(origin, actions, events)` on a worker thread. It takes a `String`,
`std::sync::mpsc::Receiver<Action>` and `Sender<Event>` and returns `Result<(), String>`.
Use the server's exact `https://host[:port]` origin, without a trailing slash.
Both HTTPS and WSS validate the server name and chain against bundled WebPKI roots.
The device needs a correct clock. There is no insecure mode, private CA override,
redirect following, persistent cookie jar or proxy configuration. The ARMv7 build
uses ring (requires a target C compiler; no post-quantum key exchange).

* Show `Pair(code)` only on the intended device. The operator grants **remote**
  with the existing `controller.appliance_timer_access` CLI. The worker checks
  `/role` once a second while pending. A different assigned role is a fatal error.
* Clear old controls and timer state on `Status`, `Pair` or worker exit. Show
  `Timer {status, seconds, admitted}` directly. Only a validated Display update
  changes the timer. Text receipts never change it. When `admitted` is false,
  show view-only mode. The four-action API has no explicit lease renewal;
  the worker never renews on its own. A fresh grant can follow revocation or expiry.
* Send one `Start`, `Extend` or `Cancel` per activation. The worker checks the
  latest admission and running state and sends one InteractionEvent with the
  observed version/revision and random nonzero 64-bit idempotency key. No replay
  after ambiguous delivery. An input carries no revision of its own, so avoid
  queuing key repeats. `Quit` or dropping the action sender stops the worker;
  synchronous DNS, connection attempts and handshakes can delay shutdown.

On gaps, patches, malformed updates, disconnects or missing updates (4 seconds
initially, then 3 seconds), the worker discards its Display state, rechecks the
role and reconnects for a full definition. Retry delay grows from 1 to 8 seconds.
HTTP 401 on `/role` or WSS close 1008 clears the in-memory session and starts
pairing again. Restarting loses the cookie; an operator may have to revoke an
existing remote assignment before granting the replacement.

The prost structs project the timer subset of `sdk/spec/proto/ozma/v1/data.proto`
and `action.proto`. This client expects full snapshots from `TimerOwner.update`,
not generic incremental Display updates. Run `cargo test transport` for offline
origin, Python wire fixture, admission, interaction and stream validation tests.
