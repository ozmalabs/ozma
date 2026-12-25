# Controller capabilities

Each directory here declares one controller capability's contract (node K-x of
`docs/controller-capability-migration-plan.md`). `core/` declares the core's
own contract, which every capability calls. The capability manifest and wire
are defined by the SDK candidate `org.ozma.controller-capability/1` and
`org.ozma.capability-wire/1` (A4).

Start with the [generated core descriptor](core/core.json) and the
[generator](../tools/controller_migration/manifest_gen.py). The normal generator
constants select A4.8 (`7b01b98`, revision 8, ABI 1.5). The A4.9 constants
(`1a6d8b1`, ABI 1.6) describe a separate candidate. Check each manifest's
declared minor, the [index](index.json) and [open issues](BLOCKERS.md) before
interpreting compatibility. The [development crates](../vendor/ozma-sdk-candidate/README.md)
and runtime gitlink serve different roles from the contract verifier.

### Earlier contract features

A4.6 (`a7e1155`, revision 6, ABI 1.3) included path-template routes, `auth: none` routes, the scope
hierarchy, one dotted naming grammar, wildcard subscriptions, per-method
`requires`, `network` leases, signatures under the A6 crypto suite
(`org.ozma.crypto-suite/1`), and the additive ABI 1.1 features: route
`principals`, `client_cert` and `max_message_bytes`, the root and
trailing-slash templates, an `http` and a `websocket` route on one template,
`host-network` and `host-service` leases, lease `overlap`, manifest
`host_routes`, the ping liveness probe, streamed rpc and `auth_method` in
the context; and the additive ABI 1.2 manifest fields: route `credential`
(a token the handler verifies itself, forwarded only as
`context.credential`), route `forward` (how the edge renders an
edge-forwarded node response) and egress ranges `{protocol, cidr, ports}` in
`network` leases. Revision 5 also makes receipt digests exact, lets
`set-cookie` through on plain http for listed routes and for deletions, and
gives every rpc a deadline. Manifests that verified under revision 4 still
verify. Revision 6 adds ABI 1.3: route `forward.pass_typed` (typed node
error documents keep their status and bytes) and a fault `code` beside `Err`;
a manifest that uses either declares contract minor 3 (rpc fault lists are
`faults` entries in `overrides.json`). Every capability is checked for
literal/parameter precedence; a literal route that legacy registers after a
matching parameter route is declared in `dead_routes` with `shadowed_by`.

## Layout

```
capabilities/
  index.json                provenance: A3 inventory hash, input, generator and output digests and contract minor per directory
  BLOCKERS.md               generated: unresolved items per capability and contract changes through A4.8, from a trial `--all` run
  local-policy.json         generated: core-local policy entries the manifests need (see Local policy)
  <cap>/
    overrides.json          handwritten refinements (optional; the only file you edit)
    manifest.json           generated: {"schema", "manifest"}, unsigned
    contract.md             generated: provides, requires, routes, HTTP/RPC operations, events, resources, open issues
    contract.schema.json    generated: JSON Schemas for HTTP bodies, RPC payloads and event data
    fixtures/               P1 fixtures (grid: capture script plus captured JSON) or copied fixtures with
                            fixtures/PROVENANCE.json (media: media Codex's M0 capture, checked by digest)
  media/
    inventory.json          generated: the A3 route snapshot in media Codex's format (media-inventory/1)
    SIGNOFF.md              handwritten: what media Codex confirms for K-media (joint with media Codex)
    manifest.draft.json     superseded by manifest.json (K-media); no longer written or read
  core/
    overrides.json          the designed core contract (operations, topics, extension points, decisions)
    core.json               generated: the A4 `core` object (ABI, contracts, topics, reserved_routes) plus the core route table
    contract.md, contract.schema.json
```

Generated files carry no timestamps and are byte-identical across runs. Do not
edit them; change `overrides.json` (or the A3 inputs) and regenerate.

## Naming

Contract, topic and method names share the A4 revision 2 grammar: dotted
segments of `[a-z0-9][a-z0-9_-]*` (both `_` and `-` allowed), at most 128
characters. Legacy names that already fit are used unchanged.

| Thing | Rule | Example |
|---|---|---|
| Capability ID | the A3 capability name | `grid` |
| Provided contract | `org.ozma.controller.<cap>`, major 1, minor 0 | `org.ozma.controller.grid` 1.0 |
| Core contract | `org.ozma.controller.core`, major 1, minor 1 (K-core.2). Each core operation and extension point records the minor that gave it its current form (`minor`, default 0); the contract minor is the largest | |
| Required contract | `org.ozma.controller.<dep>` major 1, for the core and every entry of the A3 dependency table, minus reviewed `requires_remove` entries. `methods` lists the provider methods the A2 call edges reach, when every edge maps to one (core edges through `core/overrides.json` `legacy`, others through the provider's `rpc` legacy map); otherwise it is omitted and the issue lists the unmapped edges. `requires_methods` overrides it and must be non-empty. `min_minor` is 0, except for the core: the largest `minor` of the core methods listed (1 for `nodes.credential.*`, `controller.info`, `extensions.register`, `focus.activate`, `focus.set_scenario`) | `{"contract": "org.ozma.controller.core", "major": 1, "min_minor": 0, "methods": ["nodes.list"]}` |
| Route ID | path after `/api/v1/`, segments joined by `.`, braces and `:path` dropped, lowercased, then `.<scope>`, `.public` for `auth: none`, or `.ws` for WebSocket. Over 64 characters: 55 characters plus `.` and 8 hex of SHA-256. Colliding IDs get `.` plus 6 hex of the path digest | `grid.desks.desk_id.write` |
| Route path | the OpenAPI path as an A4 template. FastAPI converters come from the route decorator (OpenAPI drops them): a final `{name:path}` stays a tail (also before a trailing slash); a `:path` anywhere else becomes `{name}` and is an issue. camelCase parameters become snake_case. A trailing slash is kept (ABI 1.1): FastAPI serves `/ui/setup/` and `/ui/setup` as two routes, and so does the manifest; a trailing-slash route ID ends in `.slash` before its suffix, the root `/` is `root` | `/api/v1/streams/{node_id}/hls/{filename:path}`, `/ui/setup/` (`ui.setup.slash.public`) |
| Event topic | `org.ozma.controller.<producer>.<legacy topic>`; a leading segment equal to the producer is dropped; `_` is kept. Core topics are `org.ozma.controller.core.<topic>` | `org.ozma.controller.core.node.token_changed` |
| Subscription | the topic, or for a legacy pattern (`node.*`, `*`) the same wildcard under the producer's prefix, plus any concrete topic the pattern caught that maps elsewhere | `org.ozma.controller.core.node.*` |
| RPC method | the plan or legacy name, lowercased, dots kept; designed core methods are the plan names | `focus.activate`, `codec_manager.get_config` |
| Schema definitions | `http.<route id>.<METHOD>.request|response`, `rpc.<method>.request|response`, `event.<topic>`; shared types under a `<cap>.` prefix | `http.grid.state.read.GET.response` |

Routes group the operations of one path that share a scope (or `auth: none`)
and kind; a path whose methods need different scopes becomes several routes.
Two routes conflict only when their templates have the same shape, share a
method and have the same kind (an `http` and a `websocket` route may share a
template, ABI 1.1); a core route ending in a tail reserves its subtree,
trailing-slash paths included. The generator
reports such conflicts within a capability, and `--all` reports them across
capabilities and against `core.json` `reserved_routes`.

## Scopes and authentication

The manifest scope of a route is what the code enforces today, the larger of:

1. the auth middleware: `controller/api.py::build_app::_required_scope`
   (method, admin prefixes, read-only POSTs). The generator executes that pure
   function and its constant tables in an empty namespace instead of
   re-implementing them. Their source digests are pinned in
   `manifest_gen.py` (`MIDDLEWARE_SHA256`); a change stops generation until
   the derivation is reviewed.
2. the handler's guards: `_require_scope(request, SCOPE_*)`, `require_scope`,
   `has_scope`, and local helpers that call them, found in the handler's AST
   (`ownership-map.json` gives file and line). A scope argument that is a name
   is resolved through the enclosing router builder: a local assignment
   (`admin_scope = SCOPE_ADMIN`), or a parameter bound at the builder's call
   sites anywhere in the controller, through `import ... as` aliases
   (`node_component_distribution.build_router(..., SCOPE_ADMIN, ...)`, called
   as `_build_node_component_router` in `api.py`). A name that resolves to no
   scope constant is an issue. The basis lists the call site used.

Scopes are ordered `admin` ⊇ `write` ⊇ `read` (A4 revision 2), as in the
legacy code. A route the middleware lets through without a user credential
(`_AUTH_EXEMPT`, `_AUTH_EXEMPT_PREFIXES` such as `/.well-known/`, mesh-CA
enrollment, node clipboard sync, node-token paths, UI shell) and whose handler
checks no scope is `auth: none` with no scope, in capabilities and in the
core. Under `auth: none` the core strips credential headers, so a route whose
handler authenticates the caller itself (a custom guard or a node token) is
an issue until the core offers that check. A route stays unresolved (an issue,
and an invalid manifest) when the handler uses a custom guard
(`_require_auth_ctx`, `Depends(...)`) or the middleware returns a
non-standard scope (ESPHome actions). Resolve these in `overrides.json` with
`scope` or `"auth": "none"` and a reason. The basis of every scope is listed
per operation in `contract.md`; an override equal to the derived scope is
marked redundant there, and generation lists such overrides.

Choosing `"auth": "none"` in overrides does not settle a route whose legacy
code authenticates a node credential or the caller itself: that finding stays
until `reviewed.node_credential` records an explicit decision. A node-facing
route normally takes its ordinary `scope` and route `principals` instead
(`["node"]`, or `["user", "node"]` where legacy also accepts users; core
NODE-PRINCIPAL), and a route that needs the TLS client certificate declares
`client_cert` (`optional` or `required`, also on `auth: none` routes; core
EDGE-CLIENT-CERT). Both are ABI 1.1 route fields that replace the core-local
`node_credentials` and `client_certificates` listings; the generator refuses
those listings on a 1.1 manifest, which any manifest with such a route is.

A handler that verifies a token of its own, neither a user nor a node
credential, declares route `credential` (ABI 1.2, A4.5 *Credential routes*):
`{kind, sources}`, the sources in the order the handler reads them (`header`
or `query`, `scheme: bearer` for `Authorization: Bearer`). `authorization`
is a source only on an `auth: none` route. The edge removes every listed
source, forwards the first present one as `context.credential` and never logs
it; the generator lists the route in local policy `credential_routes`. A
route with `credential` settles the self-authentication finding above without
a `reviewed` entry. The routes are core `shares.verify.public`
(`share_grant`), mesh-connect `mesh.ca.enroll.public` (`mesh_enrollment`),
msp-it's component catalog, artifacts and status (`component_update`) and
screens' app-host publication (`app_host_publisher`).

## Contract ABI

A manifest declares `contract` `{major: 1, minor: 2}` exactly when it uses an
ABI 1.2 manifest field (route `credential` or `forward`, an egress range; the
SDK's `abi12_manifest_features`), `{1, 1}` when it relies on an ABI 1.1
feature and no 1.2 field, and `{1, 0}` otherwise, so a 1.0 manifest still
loads on a core that serves only 1.0. The generator sets the minor (`contract` is
refused in `manifest` overrides) when the manifest uses an ABI 1.1 manifest
field (the list of `abi_manifest_features` in the SDK checker: route
`principals`, `client_cert`, `max_message_bytes`, a trailing-slash template,
an `http` and a `websocket` route on one template, a `host-network` or
`host-service` lease, a lease `overlap`, `host_routes`, `lifecycle`
`ping_interval_ms` or `ping_timeout_ms`), when it provides an rpc method
marked `streamed` or `response_stream`, when it calls a provider method whose
streaming is `required`, or when `overrides.json` records `abi_1_1` with a
reason (a wire feature the manifest cannot show, such as a rule on
`context.auth_method`). The manifest minor is the floor the worker must
negotiate in `hello`, so a 1.1 feature is never stranded on a 1.0
connection. `contract.md` lists the reasons; `index.json` records
`contract_minor`. `core.json` `contract` is the ABI the core serves, 1.2.

No manifest sets `lifecycle.ping_interval_ms` or `ping_timeout_ms`: the SDK
answers `ping` from its dispatcher, legacy blocking handlers run in the
thread pool, and no capability is known to stall its dispatcher for 15 s
(two missed 5 s pings at the 10 s interval). Set them per capability only
when an S-x measurement shows the defaults do not fit.

## Generating

```
python3 tools/controller_migration/manifest_gen.py --cap grid          # one capability
python3 tools/controller_migration/manifest_gen.py --cap core --cap grid
python3 tools/controller_migration/manifest_gen.py --all               # all A3 capabilities and core
python3 tools/controller_migration/manifest_gen.py --report --all      # issues only, writes nothing
python3 tools/controller_migration/manifest_gen.py --out /tmp/x --all  # write elsewhere
python3 tools/controller_migration/manifest_gen.py --check             # every directory in index.json
python3 tools/controller_migration/manifest_gen.py --check --cap grid
```

`--all` writes every A3 capability in full (media also gets `inventory.json`),
`index.json` and `local-policy.json`; with `--blockers FILE` also BLOCKERS.md. Each
run prints the route scopes that changed against the previous output and the
route overrides that equal the derived scope.

The generator uses the standard library only. Its inputs are the A3 outputs in
`docs/controller-migration/` (`ownership-map.json`, `capability-map.json`,
`callback-graph.json`, `openapi-working-tree.json`), the controller source
(AST), and `overrides.json`.

`--check` exits 1 when:

- the live controller tree no longer matches the A3 inventory hash (rerun the
  A3 generators first, then this one);
- the A3 files, the generator or the middleware scope functions changed since
  generation;
- any generated file or `index.json` entry differs from a fresh generation;
- a capability's route set differs from its A3 ownership;
- `local-policy.json` differs from the manifests and index.

The route gate compares the set of (path template, method) pairs in the
manifest with A3's `paths` owned by the capability plus its
`handlers_not_in_openapi` (WebSocket and hidden routes), minus the handlers
declared dead in `dead_routes` and the operations moved to the core in
`core_routes`. Routes are added or moved only by name: a declared dead handler
(`excluded_dead`), an operation the core serves by a core decision
(`moved_to_core`; the core's route table and `reserved_routes` take it) and a
new route without a legacy handler (`new_routes`, compared apart from A3).
`contract.md`, `index.json` and `--check` list each by name.

What is inferred: request bodies from `await request.json()` plus
`body["k"]` (required) and `body.get("k", default)` (optional, typed by the
default); responses from returned dict literals; query and path parameters
and typed bodies from the working-tree OpenAPI; error statuses from
`HTTPException` raised in the handler or helpers it calls; RPC shapes from the
Python signature of the A2 RPC target; event data from the dict literal
published at the A2 source line. Anything generic stays `{"type": "object"}`
until an override refines it.

## overrides.json

All keys are optional; unknown keys and entries that match no A3 route are
errors, so stale overrides cannot linger.

| Key | Effect |
|---|---|
| `manifest` | RFC 7386 merge patch over the generated manifest (arrays replace). Use it for `resources`, `dispatch`, `lifecycle`, `implementation`, `entrypoint`, `version`. `routes`, `id`, `provides` and `events` are generated and refused here. |
| `routes` | `"METHOD /path": {"scope" or "auth": "none", "timeout_ms", "max_body_bytes", "principals", "client_cert", "max_message_bytes", "credential", "forward", "local_policy", "reason"}` (A3 path form). `principals`, `client_cert` and `max_message_bytes` (WebSocket routes, 1 to 16 MiB) are ABI 1.1 route fields, `credential` and `forward` (`{errors: map or relay, headers: {keep, add}}`, http routes only) ABI 1.2 route fields; all of them must be set on every operation of the route, and the generator applies the SDK's source and header rules. `local_policy` lists the core-local policy keys the route needs (`browser_session`, `browser_session_optional`, `set_cookie`, `set_cookie_insecure`; `node_credentials` and `client_certificates` only on 1.0 manifests); the key's auth class is checked |
| `http` | `"METHOD /path": {"request", "response", "errors", "notes"}`: replaces inferred shapes |
| `rpc` | `"<method>": {"legacy": [A2 symbols], "request", "response", "description", "consumers", "location", "streamed", "response_stream"}`: maps A2 RPC and shared-state edges to a method and gives its shapes. `streamed` (request body as `stream` data frames) and `response_stream` (streamed result) are `optional` (small payloads may stay inline) or `required`; either makes the provider ABI 1.1, and a `required` one makes its callers 1.1 |
| `rpc_decisions` | `{"<A2 symbol>": "<decision>"}`: an A2 edge from this capability that is not an RPC operation (rendered with the decision) |
| `dropped_edges` | `{"<kind> <A2 symbol> <source>": "<reason>"}`: an A2 edge from this capability, of any kind, that the contract does not express (cameras: its `event_queue=state.events` wiring, which it never uses). An entry that matches no edge is an error. A capability that publishes no topic but is wired to the shared event queue gets an issue until it records such an entry |
| `abi_1_1` | `{"reason"}`: the capability relies on an ABI 1.1 wire feature its manifest cannot show (voice, identity-services: `auth_method`; cameras, storage-backup: streamed rpc calls); see Contract ABI |
| `overlap_reasons` | `{"<lease id>": "<reason>"}`: required for each lease with `overlap: allow`, and only for those |
| `events` | `{"publish": {"<topic>": {"schema", "consumers", "legacy"}}, "subscribe": {"<topic or pattern>": {"reason", "producer", "legacy"}}, "unsubscribe": {"<topic>": "<reason>"}, "move": {"<legacy topic>": {"to", "reason"}}}`. `move` takes a topic A2 attributes to this capability out of its publish list because another capability raises it (discovery's `peer.linked` and `peer.unlinked`, raised by mesh-connect's routes); the target must declare it under `publish` |
| `requires_remove` | `{"<dep>": "<reason>"}`: drop an A3 dependency the code does not warrant |
| `requires_methods` | `{"<dep or core>": {"methods": [...], "reason"}}`: the methods called, when A2 edges miss some. For the core also `min_minor` with `min_minor_reason`, which raises (never lowers) the computed `min_minor` when the capability reads a field newer than the method (`x-ozma-minor` in the core schemas, discovery) |
| `defs` | shared JSON Schema definitions |
| `notes`, `resource_notes` | Markdown paragraphs rendered into `contract.md` |
| `sections` | `[{"title", "body": [paragraphs]}]`: reviewed sections rendered into `contract.md` (for example *Consumed by media*) |
| `open_issues` | `[{"id", "text"}]`: reviewed blockers, listed under *Open issues* and counted like generated ones. IDs are unique across all capabilities; core `a4_4` entries reference them |
| `resolved_issues` | `[{"id", "text", "resolution"}]`: former open issues with their resolution, rendered under *Resolved issues* and not counted. Their IDs stay unique and referable (core `a4_4`, `reviewed[].issue`) |
| `reviewed` | `{"<kind>": {"<key>": {"decision", "issue"?, ...}}}`: marks a generated finding as reviewed; it is rendered under *Reviewed findings* with the decision and not counted. Kinds: `mid_path` (key `METHOD /path`, `template` must equal the generated template), `published_pattern` (key the legacy pattern, `topics` the concrete published topics that replace it), `node_credential` (key `METHOD /path`, an `auth: none` route whose legacy code authenticates a node or the caller). `issue` links an open issue here or a core decision or todo ID; a linked open issue still counts. An entry that matches no finding is an error |
| `libraries` | `[{"name", "kind", "consumers", "python_source": {"owner", "modules"}, "api": {"<module>": [symbols]}, "replaces": [{"consumer", "provider", "reason"}], "must_not_depend_on", "notes"}]`: a shared library the declaring capability owns (media's `ozma-media-probe`). The API table in `contract.md` is read from the Python source, so a missing symbol is an error. A `replaces` entry turns the A3 contract dependency consumer -> provider into a library edge: the requirement is dropped only when every A3 reason for it (A2 edges, A1 route edges through the handler's own imports) is a use of the listed API, otherwise each gap is an issue and the requirement stays. Rendered under *Libraries* for the owner and every consumer, and under *Library edges* in BLOCKERS.md |
| `precedence` | `{"reason"}`: list the capability's literal/parameter template pairs under *Literal and parameter templates*, with whether FastAPI's registration order agrees with A4 precedence; a disagreeing or undetermined pair is an issue (media: the `Filters`, `Filters2`, `Latest`, `Me`, `Public` pairs) |
| `inventory` | `{"captured_utc_date", "dependency_capabilities": [{"capability", "prefix", "modules_key"}]}`: for capabilities in `INVENTORY_CAPS` (media), the fields of the generated `inventory.json` |
| `dead_routes` | `{"METHOD /path": {"reason", "shadowed_by"?, "issue"?}}`: a legacy handler that is unreachable today, excluded from the routes and the route gate. With `shadowed_by` the generator checks that the live operation has the same method and path shape and is registered earlier in the same function and file (FastAPI serves the first registered route). Used for msp-it MSP-OFFBOARDING |
| `core_routes` | `{"METHOD /path": {"decision", "reason"}}` (GEN-7): an A3 operation of the capability that the core serves, by a core decision. It leaves the capability's routes and route gate and joins the core's route table and `reserved_routes`; its route fields (scope, `local_policy`) are set in `core/overrides.json` `routes`, and core-local policy of core routes is `local_policy` in `core.json`. Used for identity-services' login, logout and JWKS (IDS-SESSION-OWNER) |
| `new_routes` | `{"METHOD /template": {"scope" or "auth": "none", "reason", "local_policy"?, "credential"?, "timeout_ms"?, "max_body_bytes"?, "issue"?}}` (GEN-7): an http route no legacy handler serves (A3 and the OpenAPI have no such operation). It is a manifest route, listed under *Routes without a legacy handler* and in `index.json` `new_routes`, and left out of the A3 comparison. Used for identity-services `GET /auth/authorize` |

`core/overrides.json` additionally has `operations` (with `minor`), `topics`
(each with the legacy topics it replaces), `extension_points` (with `minor`;
their IDs must equal the `extensions.register` point enum), `imports` (how
each imported core module is replaced), `unmapped` (recorded decisions),
`todo`, `decisions` (edge and registry rules by ID, K-core.2), `local_policy`
(the policy keys, their shape and the route auth class each needs),
`fallback_routes` (routes the core answers only when no capability owns them),
`group_notes` (paragraphs under an operation group), `a4_4` (contract
changes queued for A4.4, each referencing the open or resolved issues that
needed it, with `status` `resolved` or `pending` and `revision_4`, what A4.4
at `3a38e61` decided) `a4_5` (the same for A4.5 at `6e56c97`, with
`revision_5`), `a4_6` (A4.6 at `a7e1155`, `revision_6`) plus `a4_7` (A4.7 at `2586ada`, `revision_7`) and `a4_8` (A4.8 at `7b01b98`, `revision_8`). A response field added after its method carries
`x-ozma-minor` (for example `nodeView.last_seen_age_ms`, minor 3), so the
method's own `minor` and every caller's `min_minor` stay unchanged. Core operations may carry `streamed` and
`response_stream` like capability rpc (`nodes.http`, NODES-HTTP-STREAMED). Every
A2 edge whose producer is the core must map to an operation, topic, import or
decision, or generation reports it.

## Resources and dispatch

The generator emits `resources: []` and lists hints from the capability's
modules (data directories, JSON files, mDNS services, `port` parameters,
key-store use) in `contract.md`; reviewed leases go into `overrides.json`.
Outbound connections are `network` leases with `egress`: a fixed
`{protocol, host, port}` or, for destinations known only at run time (peer
controllers, registered nodes), `{"profile": "<id>"}`, an egress profile
that local policy `egress_profiles` defines (observability, video-streams,
remote-access), or with ABI 1.2 a range `{protocol, cidr, ports}` (grid
`desk-health`: `tcp 0.0.0.0/0` ports 1-65535, the revision 5 example).
Grid uses a range rather than a profile: a profile could only resolve to
the same range, which also needs minor 2, and once a policy defines
`egress_profiles` every profile any manifest names must be defined, which a
generated policy cannot do for operator-configured URLs.
Secrets are always `secret` leases that yield scoped handles from the core's
key store (`secrets_open`), never key material. Settings are `setting` leases
named by key prefix.

Host administration (nftables, DHCP and DNS, Wi-Fi SSIDs, VLAN interfaces,
raw-socket scans; Samba, NFS and ZFS tools; host power) uses the ABI 1.1
placeholder kinds `host-network` and `host-service`, named by the provider's
operation family and carrying no `egress`. They grant typed operations of a
privileged host provider (`ozmad` on OzmaOS, a privileged helper elsewhere),
never raw privileges, and are admitted by local policy `host_leases`; a host
without a provider refuses to register the capability, so home-iot,
network-services, security-filtering, storage-backup and power-devices stay
in the legacy worker group until one exists.

Exclusive `storage`, `device`, `port` and host-provider leases forbid overlap
by default, which makes a hot update a hand-off (drain, release, new epoch,
grant) with a short unavailability window. A lease sets `overlap: allow` only
where the capability tolerates two holders, with a reason in
`overlap_reasons`; the generator refuses `overlap` anywhere else, including a
redundant `forbid`. Only plugins does (its read-only package directory). Dispatch defaults to template `controller.<cap>`
revision `1`, instance key `singleton`; capabilities with one instance per
user session (terminal, remote desktop) override it to `per-session`.

Implementation defaults to `python-process` in `worker_group` `legacy`, with
the entrypoint pointing at the legacy module (`controller.<module>:<Class>`,
the module most of the capability's routes reach).

## Signing

The source `manifest.json` is unsigned: it holds `schema` and the `manifest`
object and has no `signatures` field. It therefore does not validate on its
own; the A4 schema requires one to eight signatures. Signing happens at build
or release, which adds a crypto-agile signature set
`[{algorithm, key_id, signature}]` over the canonical manifest, under the
release crypto policy (default ML-DSA-65, decision D2). Release keys are never
stored in this repository.

For an ordinary drift check use `--check` as above. The separate development
verification gate signs temporary copies with test vectors. Its default external
SDK directory is `../ozma-wt/sdk-a48`. Use `--sdk` to select the reviewed
matching checkout explicitly. The example below assumes that directory exists
and is pinned to the matching revision.

```
python3 tools/controller_migration/manifest_gen.py --verify --cap grid --sdk ../ozma-wt/sdk-a48
```

Without `--cap` (or with `--all`) the set is every manifest in `index.json`,
media included. With `--cap X` the set is X plus its closure: the
providers of its requirements and the publishers of its exact subscriptions,
transitively, from the generated manifests. If the closure cannot be
completed (no generated manifest provides a contract or topic), the members
are still checked, the set is reported INCOMPLETE with the unmet items, and
the exit status is 3 instead of 1.

For each capability this signs a copy in a fresh `/tmp/ozma-k-gate-*`
directory with the public test seed `pq-2025` (ML-DSA-65) read at run time from
the SDK's `conformance/golden/controller-capability-v1.json`, runs
`tools/controller_capability.py verify` on it, admits it with real ML-DSA
verification against the vector trust store, checks that a tampered copy is
rejected and that the unsigned source is rejected, checks every
`contract.schema.json` is a valid 2020-12 schema, and checks the set against
`core/core.json` (`verify_set`) with the local policy of the set. It prints
the local policy entries (unauthenticated write routes, host-provider leases,
node credentials and client certificates of 1.0 manifests, credential routes,
browser-session, set-cookie and plain-http cookie routes), checks that each listed route exists with the auth
class its key needs, and for the full set
that `local-policy.json` is current. The directory is deleted afterwards unless
`--keep`. It needs the SDK worktree and the `jsonschema` and `cryptography`
packages. Never commit a signed manifest or any private key; the only keys
used are the test seeds already public in the A4 vectors.

## Local policy

`local-policy.json` holds the core-local policy entries the generated
manifests need: `unauthenticated` (each capability with `auth: none` routes
and the IDs of its unauthenticated write routes, A4 revision 2),
`host_leases` (each capability's `host-network` and `host-service` lease
IDs, revision 4), `credential_routes` (each capability's routes that declare
`credential`, revision 5), and the route lists of `browser_session`,
`browser_session_optional`, `set_cookie` and `set_cookie_insecure` (identity-services'
social callback, which sets `ozma_session` without `Secure` on plain http as the
core's login does) from the route `local_policy` keys. Since GEN-7 login and
logout are core routes; their `set_cookie` and `set_cookie_insecure` listing is
`local_policy` in `core.json`. `node_credentials` and
`client_certificates` are empty: every manifest that needs them is ABI 1.1
and declares route `principals` or `client_cert`, and the set check rejects
the listings for 1.1 manifests (they remain transitional policy for 1.0
manifests). `set_cookie_names`, `host_routes` and `egress_profiles` are
deployment-defined and not generated (a policy that defines
`egress_profiles` must define every profile the set names); network-services claims its hosts at run time through
`edge.host_route`, not through manifest `host_routes`, because its host
names are configured per proxied service. The keys and their
rules are in `core/contract.md` (*Core-local policy*). A deployment's real
policy is its own configuration; this file is what the manifests assume.

## Fixtures (P1)

`grid/fixtures/capture.py` builds the legacy FastAPI app in-process (as
`scripts/gen-controller-openapi.py` does: fake `AppState`, scratch working
directory, no managers started, auth enabled with a per-run JWT key) and
records `http.json` (ordered request and response per step, covering every
route and method), `denied.json` (a read-only caller on every write operation,
an unauthenticated call and the service-unavailable case, each with the legacy
response and the A4 edge's expected fault) and `events.json`. Every 2xx body is
validated against `contract.schema.json`. `--check` recaptures and compares.
It never contacts a running controller. Route resolution follows A4
revision 2 (exact template match, static beats parameter beats tail).

## Blockers

```
python3 tools/controller_migration/manifest_gen.py --all --out /tmp/k-trial --blockers capabilities/BLOCKERS.md
```

generates every capability into a scratch directory and writes
`BLOCKERS.md`, which lists only unresolved items: per capability, unresolved
scopes, unauthenticated routes that need a decision, unresolved RPC
signatures, requirements without a method list, route conflicts (within a
capability, across capabilities and with the core), mid-path `:path`
parameters and event findings that no `reviewed` entry covers, and the open
issues from `overrides.json`. Reviewed findings and resolved issues are
counted separately and not as blockers. The header lists the ABI 1.2 and 1.1
manifests. Two final sections, *Contract changes (A4.5)* and *Contract
changes (A4.4)*, consolidate the core `a4_5` and `a4_4` entries, say which
each revision resolved and which are pending (A44-PROVIDER-GRANT and
A44-QREF stay pending the joint OzmaOS review), and give each referenced
issue's state (`resolved`, `open` or `core`).

## Legacy capability under A4.4 (B3)

B3's `legacy` manifest (`ozma-controller/src/legacy.rs` in the B3 worktree)
forwards the root path, trailing-slash paths and every WebSocket upgrade on
fixed tunnel paths (`/_ozma/legacy/http`, `/_ozma/legacy/ws`) with the raw
path in `x-ozma-legacy-raw-path`, because the A4.3 grammar had no root or
trailing-slash template and one template could not be both HTTP and
WebSocket. Under A4.4 the tunnel can go. The replacement manifest declares
`contract` `{major: 1, minor: 1}` and these routes, all `auth: none`,
`timeout_ms` 300000:

| Route ID | Path | Methods | Kind |
|---|---|---|---|
| `legacy.root.read` | `/` | GET, HEAD, OPTIONS | http |
| `legacy.root.write` | `/` | POST, PUT, PATCH, DELETE | http |
| `legacy.read` | `/{rest:path}` | GET, HEAD, OPTIONS | http |
| `legacy.write` | `/{rest:path}` | POST, PUT, PATCH, DELETE | http |
| `legacy.slash.read` | `/{rest:path}/` | GET, HEAD, OPTIONS | http |
| `legacy.slash.write` | `/{rest:path}/` | POST, PUT, PATCH, DELETE | http |
| `legacy.ws` | `/{rest:path}` | GET | websocket, `max_message_bytes` 16777216 |

Local policy lists `legacy` under `unauthenticated` with write routes
`legacy.root.write`, `legacy.write`, `legacy.slash.write` and `legacy.ws`.
The edge picks `legacy.ws` for an upgrade and `legacy.read` for any other
`GET` on the same path (*HTTP and WebSocket on one path*), so the
`x-ozma-legacy-raw-path` carrier, the tunnel paths and the edge's refusal of
`/_ozma/legacy/*` are no longer needed, and the launcher forwards `path` as
received. `max_message_bytes` 16 MiB (the A4.4 maximum) covers the event
snapshot (`/api/v1/events`, the core's own route takes 4 MiB) and the
terminal scrollback; the legacy app has no WebSocket on `/` or on a
trailing-slash path, so no WebSocket route is declared there. One
difference remains: a raw path with an empty segment (`//`, `/api//x`)
matches no A4.4 template and the edge answers 404 itself, where the tunnel
reached FastAPI; if parity matters there, keep only the HTTP tunnel for such
paths. This shape was checked with the A4.4 reference checker
(`verify_manifest`, `verify_set` and `resolve_route` for `/`, `/ui/setup/`,
`/ui/setup`, `/api/v1/events` with and without an upgrade, `//`), and a copy
declaring contract 1.0 is rejected. The Rust host must implement the A4.4
template grammar, route kinds and fragments (B1 is at A4.3) before B3 can
switch; nothing in the B3 worktree is changed here.

Under A4.5 C1's core-local `capability_credential_routes` class and its
`authorization` carrier (`/_ozma/legacy/http/credential`) give way to route
`credential`: the legacy manifest declares the self-verified routes as their
own `auth: none` routes with the same `credential` as the capability
manifests (`/api/v1/mesh/ca/enroll`, `/api/v1/shares/verify`,
`/api/v1/node-components/nodes/{node_id}/catalog`,
`.../artifacts/{release_id}`, `.../status`, `/api/v1/app-host/instances` and
`.../{instance_id}`), which the edge prefers over `legacy.read` and
`legacy.write` by static-over-parameter precedence, and lists them in
`credential_routes`. That makes the legacy manifest contract minor 2.
