# ozma-capability

Rust implementation of the controller capability contract
(`org.ozma.controller-capability/1`, `org.ozma.capability-wire/1`, draft 1
revision 3, SDK `controller-migration/a4-capability-contract` at `87ddfe8`):
the core's capability host and the capability end for Rust capabilities.

Status: development (plan node B1). Depends on candidate SDK crates
(`ozma-broker-contracts`, `ozma-peer-credentials`, `ozma-crypto-suite` from
`sdk-a5` at `92d81b1`) by path, pending the SDK provenance review.

## Writing a capability

Implement [`Capability`](src/capability.rs); every method has a default.

```rust
use ozma_capability::{Capability, Cx, HandlerError, HttpRequest, HttpResponse, RpcRequest, Phase};
use serde_json::{json, Value};

struct Media;

#[async_trait::async_trait]
impl Capability for Media {
    async fn lifecycle(&self, phase: Phase, _cx: &Cx) -> Result<Option<String>, HandlerError> {
        Ok(None) // health: Ok = healthy (optional detail), Err = unhealthy
    }
    async fn http(&self, req: HttpRequest, cx: Cx) -> Result<HttpResponse, HandlerError> {
        // req.route is the manifest route ID; req.path the raw encoded path;
        // req.context the core's principal and granted scopes.
        cx.no_effect_yet()?;              // optional effect signal (rev. 3)
        let body = req.body.bytes().await.map_err(HandlerError::failed)?;
        cx.effect_starting()?;
        let v = cx.core.call("org.ozma.controller.video-streams", 1, "streams.list", json!({})).await?;
        Ok(HttpResponse::json(200, &json!({"len": body.len(), "streams": v})))
    }
    async fn rpc(&self, req: RpcRequest, _cx: Cx) -> Result<Value, HandlerError> {
        Ok(json!({"method": req.method}))
    }
}
```

* Process capability: `CapabilityRuntime::new(manifest, Arc::new(Media))`
  then `runtime.connect_from_environment().await` (reads and removes
  `OZMA_CAPABILITY_SOCKET` and `OZMA_CAPABILITY_LAUNCH_HANDLE`), then
  `connection.closed().await`.
* In-process: the core calls `host.attach_in_process(&ticket, cap)`.
* `cx.core` (`CoreClient`): `call` / `call_with` (retry with the same
  `request_id`, `on_behalf_of` the request being handled or an open
  WebSocket upgrade) and `publish`. Calls outside `requires` (and its
  `methods`) and publishes outside `events.publish` are refused locally.
* Responses: `HttpResponse::json`, `HttpResponse::new` (bodies over 32 KiB
  are streamed automatically), `ResponseBody::Stream(mpsc::Receiver<Bytes>)`,
  `HttpResponse::websocket(headers, |ws| ...)`.
* Errors: return a `Fault` for a typed failure; any other error maps to
  HTTP 500 / `backend_unavailable` / `unavailable` per the contract.

The runtime applies the capability-side rules: inbound checks (route,
method, path template and own-route precedence, auth class, scope
hierarchy), answer order, lifecycle phase table, receipts per instance,
late-work limit, drain fencing, body limits and aborts, stream windows.

## Hosting

`Host::new(HostConfig::new(core_table), ManifestVerifier, core_service)`;
`admit(&doc)` verifies the signature set and the set rules and returns a
`Ticket` (generation + launch handle); start the worker with
`launch_environment(&ticket)` (or attach in-process) and `activate(&ticket)`
(register → health → serve, atomic swap and drain of the previous
generation, rollback on failure). `http(HttpCall)` dispatches an edge request;
`edge::Edge` does it for axum. `unload`, `dependents`, `publish_core`,
`subscribe_local`, `revoke_session`, `reverify`.

Workload-backend hooks (used by `ozma-capability-workload`):
`fence_generation` (outstanding requests resolve `uncertain`, routes answer
`unavailable`, no connection can bind any more, a pending `activate` fails
at once), `connection_closed` (watch that turns `true` when a generation's
connection closes), `readmit` (admit a generation a previous core process
started, with its recorded number and launch handle, for re-adoption) and
`reserve_generations` (never reuse generation numbers across core restarts).

## Tests

`cargo test -p ozma-capability` runs the SDK vectors from
`$OZMA_CAPABILITY_VECTORS` (default `../../sdk-a44/conformance/golden`) and a
Python worker interop test using `$OZMA_CAPABILITY_PYTHON` /
`$OZMA_CAPABILITY_PYTHON_SRC` (default the sdk-b2 venv); both skip with a
message when absent.

The B5 suites (`tests/b5_set.rs`, `tests/b5_edges.rs`, `tests/b5_bus.rs`)
load the 25 generated controller manifests, the core table and local policy
from the ozma checkout (`$OZMA_B5_REPO`, default `../../../ozma`), check the
A2 callback graph against them and route calls and events through one host;
see `tests/B5-REPORT.md`.
