# C5a device projection acceptance

Use the controller’s read-scoped graph endpoint:

```text
GET /api/v1/graph?include_peripherals=true&sensor_node=<registered-node-id>
```

`include_peripherals=true` inventories controller-local Linux USB and evdev.
`sensor_node` independently queries one registered node’s existing `/sensors`
route, checking node use permission before the request. The response augments
the read snapshot with ordinary graph devices, ports and links. It does not
create persistent graph state or a control route. The normal graph without
these options remains unchanged.

To label USB observations, set `OZMA_DEVICE_CATALOG` on the controller to a
local JSON array of draft Device Specification entries. The [fixture
catalog](../tests/fixtures/core-plan/c5a-device-catalog.json) demonstrates the
accepted USB `vid`/`pid` fields. A match is at VID/PID resolution; all candidates
and their source metadata remain visible. The scoped USB bus/port path identifies
the current attachment, including two units with no serial. It is not a durable
unit ID after replugging or replacing hardware. For the compound fixture the
kernel hub path owns observed numbered connectors and downstream links. Catalog
connector labels and unobserved internals do not become live topology.

For the Device IR case, use the embedded `sht31` device ID or an explicitly
loaded compiled artifact with the existing I²C sensor flags and exact target
allowlist. The existing `/sensors` API reports the artifact digest, provenance
and resolved bindings. The graph publishes `sensor.read.<output>` only after a
fresh successful sample (at most ten seconds old, using the node’s timestamp).
The configured artifact is partial model evidence: sampling the bus does not
authenticate a physical model or grant write access. The projection currently
accepts Device IR I²C sensor evidence; other providers remain on their original
interfaces. A stale sample or a failed latest attempt withdraws the executable
finding even if the node still retains the last reading for display.

| Gate | Result | Evidence |
|---|---|---|
| Keyboard/mouse through a standard class driver | PASS | Fixture traverses sysfs ancestry and normal evdev capability predicates. A read-only host probe also found two keyboard bindings and one mouse binding; no input was captured or forwarded. |
| Model resolution and two independently addressable units | PASS (fixture) | Two serial-less units of one model have different scoped resource IDs and event bindings; two mouse catalog candidates expose only the separately observed standard mouse capability. |
| Compound connectors and observed connections | PASS (fixture) | The dock’s hub component owns four observed numbered connectors. A read-only host probe reported one downstream USB edge; physical dock connector lettering and internal paths were not verified. |
| Supported Device IR provider with bindings and provenance | PASS (fixture) | Embedded SHT31 artifact executes against the existing transcript I²C backend and returns values and provider evidence via the node’s real `/sensors` router. The controller graph test uses a loopback node stub implementing that response. No attached SHT31 or live sensor bus exchange was verified. |
| Catalog only, missing/unsupported/denied provider | PASS (fixture) | Catalog-only functions, unreadable evdev, missing/unsupported/denied node, denied node ownership, and absent/stale/future sample cases yield residuals without an executable finding for the affected operation. |
| Physical dock or SHT31 end-to-end evidence | BLOCKED | No identified fixture hardware was available for that proof. |

Focused checks:

```sh
python -m pytest -q tests/unit/controller/test_node_api_token_proxy.py -k 'c5a or routing_graph'
python -m pytest -q tests/unit/test_routing
cargo test --locked -p ozma-node --lib sensor
cargo test --locked -p ozma-session --test core_plan
```

C1 resource, directional port, observation and residual shapes are reused
inside graph properties. The plan contract has no fields for bindings, artifact
provenance, or negative provider states beyond unsupported; the projection keeps
bindings and provenance as graph metadata and absence/denial as residuals. The
read snapshot is unversioned and cannot be used as an admission receipt.
