# ABI 1.6 core descriptor preflight

`legacy::core_descriptor()` remains the default at transport ABI 1.5.
Call `legacy::media_abi16_descriptor()` explicitly for an isolated ABI 1.6 host.
Both constructors build the same served surface, including the provided core
contract at 1.6 and the mDNS topic used by the legacy subscription. Neither
loads a migration candidate or registers workers.

**Generated table adoption remains blocked:** both isolated [candidate](candidate.md) tables would reserve 38
additional routes and change the topics advertised by `legacy::core_descriptor()`.
Installing either table could take requests away from legacy. Changing only the
ABI minor in a test host cannot establish that the generated table is safe.
The preflight returns no descriptor and leaves the deployed ABI at 1.5.

## Reproduce

From the repository root, use the absolute `OUT` from [candidate generation](candidate.md#reproducible-command).
The reviewed run used `OUT=/tmp/opencode/media-review.jgxy2Pfs`.

```sh
export CARGO_BUILD_JOBS=2
cargo test --locked --offline -p ozma-controller --test media_descriptor

MEDIA_CORE_JSON="$OUT/candidate/capabilities/core/core.json" \
  cargo test --locked --offline -p ozma-controller --test media_descriptor -- --ignored --exact isolated_core_preflight

MEDIA_CORE_JSON="$OUT/candidate/opt-in/capabilities/core/core.json" \
  cargo test --locked --offline -p ozma-controller --test media_descriptor -- --ignored --exact isolated_core_preflight
```

The first command runs three regression tests. Run the other commands independently:
each currently exits 101 and prints every unmatched row, including route ID,
path and methods. Only the ignored test reads `MEDIA_CORE_JSON`. Missing input,
invalid strict JSON, descriptor parse errors and mismatches fail the check.

## Results for the reviewed run

The two candidate files were byte-identical. Compared with the repository's
`capabilities/core/core.json`, only `contract` and `a3_inventory_sha256` changed.
The separate `ozma-controller/capabilities/core/core.json` has 23 topics and
omits `resource.grants_changed`. Neither checked-in file represents the live
legacy host's full descriptor. The comparison uses the Rust constructor directly.

| Field | Legacy runtime | Isolated candidate |
| --- | --- | --- |
| Capability ABI | 1.5 | 1.6 (required for this check) |
| Provided `org.ozma.controller.core` | 1.6 | 1.6 |
| Hosts | none | none |
| Reserved routes | 22 | 60, including all 22 runtime rows |
| Topics | 16 | 24, with 15 shared rows |

The extra reservations include `/api/v1/audit`, `/auth/login`, `/health` and
`/ui/{ui_path:path}`. Under `org.ozma.controller.core.` the candidate alone lists
`guest.invite.accepted`, `guest.invite.created`, `guest.invite.revoked`,
`push.registered`, `push.test`, `push.unregistered`, `resource.grants_changed`,
`share.created` and `share.revoked`. Only the runtime lists `mdns.service_changed`.
All these topics have major version 1.

The comparison uses `CoreDescriptor::from_value` and checks complete rows in
both directions, preserving duplicate counts and method order while ignoring
top-level row order. The parser excludes documentation such as the 68 `routes`
entries, inventory hash and local policy. A passing comparison would still
require separate provenance and policy review before any registration decision.

## Complete reviewed inventory

`runtime` marks shared rows (all core-owned reservations and 15 topics).
`candidate-only` routes must stay unreserved by the core so legacy can handle
those requests. `runtime-only` marks the missing mDNS publication. The controller
copy lacks the candidate-only grants topic as well. The regression test checks
this snapshot against both checked-in tables, including after simulating the
transport bump. Preflight never consults this inventory to excuse differences.

```text
candidate-only reserved_routes: {"id":"audit","methods":["GET"],"path":"/api/v1/audit"}
candidate-only reserved_routes: {"id":"audit.log","methods":["GET"],"path":"/api/v1/audit/log"}
candidate-only reserved_routes: {"id":"auth.jwks","methods":["GET"],"path":"/auth/jwks"}
candidate-only reserved_routes: {"id":"auth.login","methods":["POST"],"path":"/auth/login"}
candidate-only reserved_routes: {"id":"auth.logout","methods":["POST"],"path":"/auth/logout"}
candidate-only reserved_routes: {"id":"components","methods":["GET"],"path":"/api/v1/components"}
candidate-only reserved_routes: {"id":"components.component_id","methods":["GET"],"path":"/api/v1/components/{component_id}"}
candidate-only reserved_routes: {"id":"components.component_id.unload","methods":["POST"],"path":"/api/v1/components/{component_id}/unload"}
candidate-only reserved_routes: {"id":"components.component_id.update","methods":["POST"],"path":"/api/v1/components/{component_id}/update"}
candidate-only reserved_routes: {"id":"components.ext.component_id","methods":["GET","POST","PUT","DELETE"],"path":"/api/v1/components/ext/{component_id}"}
candidate-only reserved_routes: {"id":"components.ext.component_id.subpath","methods":["GET","POST","PUT","DELETE"],"path":"/api/v1/components/ext/{component_id}/{subpath:path}"}
candidate-only reserved_routes: {"id":"components.load","methods":["POST"],"path":"/api/v1/components/load"}
candidate-only reserved_routes: {"id":"events","methods":["GET"],"path":"/api/v1/events"}
candidate-only reserved_routes: {"id":"graphiql","methods":["GET"],"path":"/graphiql"}
candidate-only reserved_routes: {"id":"guests","methods":["GET"],"path":"/api/v1/guests"}
candidate-only reserved_routes: {"id":"guests.invite","methods":["POST"],"path":"/api/v1/guests/invite"}
candidate-only reserved_routes: {"id":"guests.invite.invite_id","methods":["GET","DELETE"],"path":"/api/v1/guests/invite/{invite_id}"}
candidate-only reserved_routes: {"id":"health","methods":["GET"],"path":"/health"}
candidate-only reserved_routes: {"id":"invite.invite_id","methods":["GET"],"path":"/invite/{invite_id}"}
candidate-only reserved_routes: {"id":"keys.change-method","methods":["POST"],"path":"/api/v1/keys/change-method"}
candidate-only reserved_routes: {"id":"keys.evict","methods":["POST"],"path":"/api/v1/keys/evict"}
candidate-only reserved_routes: {"id":"keys.export","methods":["POST"],"path":"/api/v1/keys/export"}
candidate-only reserved_routes: {"id":"keys.init","methods":["POST"],"path":"/api/v1/keys/init"}
candidate-only reserved_routes: {"id":"keys.inject","methods":["POST"],"path":"/api/v1/keys/inject"}
candidate-only reserved_routes: {"id":"keys.lock","methods":["POST"],"path":"/api/v1/keys/lock"}
candidate-only reserved_routes: {"id":"keys.status","methods":["GET"],"path":"/api/v1/keys/status"}
candidate-only reserved_routes: {"id":"keys.unlock","methods":["POST"],"path":"/api/v1/keys/unlock"}
candidate-only reserved_routes: {"id":"my.seats","methods":["GET"],"path":"/api/v1/my/seats"}
candidate-only reserved_routes: {"id":"seats","methods":["GET"],"path":"/api/v1/seats"}
candidate-only reserved_routes: {"id":"shares","methods":["GET","POST"],"path":"/api/v1/shares"}
candidate-only reserved_routes: {"id":"shares.grant_id","methods":["GET","DELETE"],"path":"/api/v1/shares/{grant_id}"}
candidate-only reserved_routes: {"id":"shares.verify","methods":["POST"],"path":"/api/v1/shares/verify"}
candidate-only reserved_routes: {"id":"status","methods":["GET"],"path":"/api/v1/status"}
candidate-only reserved_routes: {"id":"supervisor.status","methods":["GET"],"path":"/api/v1/supervisor/status"}
candidate-only reserved_routes: {"id":"ui.setup","methods":["GET"],"path":"/ui/setup"}
candidate-only reserved_routes: {"id":"ui.setup-client.asset","methods":["GET"],"path":"/ui/setup-client/{asset}"}
candidate-only reserved_routes: {"id":"ui.setup.slash","methods":["GET"],"path":"/ui/setup/"}
candidate-only reserved_routes: {"id":"ui.ui_path","methods":["GET"],"path":"/ui/{ui_path:path}"}
candidate-only topics: {"major":1,"topic":"org.ozma.controller.core.guest.invite.accepted"}
candidate-only topics: {"major":1,"topic":"org.ozma.controller.core.guest.invite.created"}
candidate-only topics: {"major":1,"topic":"org.ozma.controller.core.guest.invite.revoked"}
candidate-only topics: {"major":1,"topic":"org.ozma.controller.core.push.registered"}
candidate-only topics: {"major":1,"topic":"org.ozma.controller.core.push.test"}
candidate-only topics: {"major":1,"topic":"org.ozma.controller.core.push.unregistered"}
candidate-only topics: {"major":1,"topic":"org.ozma.controller.core.resource.grants_changed"}
candidate-only topics: {"major":1,"topic":"org.ozma.controller.core.share.created"}
candidate-only topics: {"major":1,"topic":"org.ozma.controller.core.share.revoked"}
runtime reserved_routes: {"id":"auth.token","methods":["POST"],"path":"/api/v1/auth/token"}
runtime reserved_routes: {"id":"nodes","methods":["GET"],"path":"/api/v1/nodes"}
runtime reserved_routes: {"id":"nodes.heartbeat","methods":["POST"],"path":"/api/v1/nodes/heartbeat"}
runtime reserved_routes: {"id":"nodes.node_id","methods":["GET"],"path":"/api/v1/nodes/{node_id}"}
runtime reserved_routes: {"id":"nodes.node_id.activate","methods":["POST"],"path":"/api/v1/nodes/{node_id}/activate"}
runtime reserved_routes: {"id":"nodes.node_id.machine_class","methods":["PUT"],"path":"/api/v1/nodes/{node_id}/machine_class"}
runtime reserved_routes: {"id":"nodes.node_id.owner","methods":["GET","PUT"],"path":"/api/v1/nodes/{node_id}/owner"}
runtime reserved_routes: {"id":"nodes.node_id.seats","methods":["GET","PUT"],"path":"/api/v1/nodes/{node_id}/seats"}
runtime reserved_routes: {"id":"nodes.node_id.session-availability","methods":["GET"],"path":"/api/v1/nodes/{node_id}/session-availability"}
runtime reserved_routes: {"id":"nodes.node_id.sessions","methods":["POST"],"path":"/api/v1/nodes/{node_id}/sessions"}
runtime reserved_routes: {"id":"nodes.node_id.sessions.session_id","methods":["GET"],"path":"/api/v1/nodes/{node_id}/sessions/{session_id}"}
runtime reserved_routes: {"id":"nodes.node_id.sessions.session_id.start","methods":["POST"],"path":"/api/v1/nodes/{node_id}/sessions/{session_id}/start"}
runtime reserved_routes: {"id":"nodes.node_id.sessions.session_id.stop","methods":["POST"],"path":"/api/v1/nodes/{node_id}/sessions/{session_id}/stop"}
runtime reserved_routes: {"id":"nodes.node_id.setup-plans","methods":["POST"],"path":"/api/v1/nodes/{node_id}/setup-plans"}
runtime reserved_routes: {"id":"nodes.node_id.setup-plans.plan_id.accept","methods":["POST"],"path":"/api/v1/nodes/{node_id}/setup-plans/{plan_id}/accept"}
runtime reserved_routes: {"id":"nodes.node_id.sharing","methods":["GET","POST"],"path":"/api/v1/nodes/{node_id}/sharing"}
runtime reserved_routes: {"id":"nodes.node_id.sharing.user_id","methods":["PUT","DELETE"],"path":"/api/v1/nodes/{node_id}/sharing/{user_id}"}
runtime reserved_routes: {"id":"nodes.node_id.token","methods":["GET","PUT","DELETE"],"path":"/api/v1/nodes/{node_id}/token"}
runtime reserved_routes: {"id":"nodes.register","methods":["POST"],"path":"/api/v1/nodes/register"}
runtime reserved_routes: {"id":"users","methods":["GET","POST"],"path":"/api/v1/users"}
runtime reserved_routes: {"id":"users.me","methods":["GET"],"path":"/api/v1/users/me"}
runtime reserved_routes: {"id":"users.user_id","methods":["GET","PUT","DELETE"],"path":"/api/v1/users/{user_id}"}
runtime topics: {"major":1,"topic":"org.ozma.controller.core.capability.state_changed"}
runtime topics: {"major":1,"topic":"org.ozma.controller.core.focus.changed"}
runtime topics: {"major":1,"topic":"org.ozma.controller.core.node.heartbeat"}
runtime topics: {"major":1,"topic":"org.ozma.controller.core.node.registered"}
runtime topics: {"major":1,"topic":"org.ozma.controller.core.node.removed"}
runtime topics: {"major":1,"topic":"org.ozma.controller.core.node.token_changed"}
runtime topics: {"major":1,"topic":"org.ozma.controller.core.node.updated"}
runtime topics: {"major":1,"topic":"org.ozma.controller.core.resource.owner_changed"}
runtime topics: {"major":1,"topic":"org.ozma.controller.core.seat.destroying_warning"}
runtime topics: {"major":1,"topic":"org.ozma.controller.core.seat.owner_changed"}
runtime topics: {"major":1,"topic":"org.ozma.controller.core.seat.shared"}
runtime topics: {"major":1,"topic":"org.ozma.controller.core.seat.unshared"}
runtime topics: {"major":1,"topic":"org.ozma.controller.core.settings.changed"}
runtime topics: {"major":1,"topic":"org.ozma.controller.core.user.created"}
runtime topics: {"major":1,"topic":"org.ozma.controller.core.user.deleted"}
runtime-only topics: {"major":1,"topic":"org.ozma.controller.core.mdns.service_changed"}
```
