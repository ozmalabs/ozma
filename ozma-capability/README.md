# ozma-capability

Rust implementation of the controller capability contract
(`org.ozma.controller-capability/1`, `org.ozma.capability-wire/1`, draft 1
revision 4, ABI 1.0 and 1.1, SDK `sdk-a44` at `3a38e61`; from revision 5 only
exact receipt digests (v2) and the 1024-character number limit):
the core's capability host and the capability end for Rust capabilities.

Status: development. The draft references above describe the original B1
scope. For the build, [Cargo.toml](Cargo.toml) selects `ozma-broker-contracts`,
`ozma-peer-credentials` and `ozma-crypto-suite` by path from the
[vendored SDK candidate](../vendor/ozma-sdk-candidate/README.md) at `7d96569`.
Keep provenance review open. The runtime `sdk/` gitlink and the verifier's
SDK checkout have separate roles in the
[migration plan](../docs/controller-capability-migration-plan.md).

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

ABI 1.1 (negotiated per connection; 1.0 workers keep the 1.0 frames):
`HostConfig::hello_refusal` (`HelloRefusal::Close` by default) for a second hello
after a refused one; readmit hellos inside the readmission window; liveness
pings (`ping_interval_ms`/`ping_timeout_ms`, default 10000/5000, two misses
is hung); leases in `register` with epochs from a `LeaseProvider`
(`TableLeases` in-crate; `OZMA_LEASES` stays for 1.0); the `overlap: forbid`
hand-off in `activate`, with `hold_registration` so generation N+1 can say
hello before N retires; streamed rpc relayed per hop (`response_stream`
stripped toward 1.0 providers); WebSocket fragments (`continues`);
`principals`, `client_cert` and `auth_method` in contexts; `admit_set` for
atomic set admission. JSON keeps member order and exact numbers (serde_json
`preserve_order` and `arbitrary_precision`, enabled workspace-wide).

## Tests

`cargo test -p ozma-capability` runs the SDK vectors from
`$OZMA_CAPABILITY_VECTORS` (default `../../sdk-a44/conformance/golden`;
`tests/vectors.rs` and the `revision_4` tables in `tests/vectors_r4.rs`), host
tests for ABI 1.1 (`tests/host_r4.rs`) and Python worker interop tests
(`tests/python_interop.rs`, `tests/python_interop_r4.rs`) using `$OZMA_CAPABILITY_PYTHON` /
`$OZMA_CAPABILITY_PYTHON_SRC` (default the sdk-b2 venv); both skip with a
message when absent.

The B5 suites (`tests/b5_set.rs`, `tests/b5_edges.rs`, `tests/b5_bus.rs`)
load the 25 generated controller manifests, the core table and local policy
from the ozma checkout (`$OZMA_B5_REPO`, default `../../../ozma`), check the
A2 callback graph against them and route calls and events through one host;
see `tests/B5-REPORT.md`. They skip when `core/core.json` declares a contract
minor above 1 (an ABI 1.1 core must not admit such a set); point
`OZMA_B5_REPO` at a set written for revision 4 to run them.
