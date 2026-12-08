# Host hardware capability coverage plan

**Status:** implementation plan

**Reference inventory:** the reference host and its CoolerControl disk monitor.

**Scope:** general host hardware inventory, telemetry, and thermal-control inputs. Ozma does not need to reproduce the setup repository's service deployment or homelab inventory management.

## Goal

The [standards review](../../host-hardware-standards-review.md) and
[SDK hardware profile](../../../sdk/spec/prose/profiles/host-hardware.md) capture the
portable identity, relationship and observation requirements. The implementation
sequence below retains the runtime collector and hardware qualification work.

Make Ozma capable of discovering and representing the *classes* of hardware in the reference setup, with provider-specific collection behind stable models. Queen is a useful acceptance host because it combines SATA, SAS, NVMe, two SAS3008 HBAs, GPUs, multiple NICs, and a fan controller. Device names and this machine's topology must not become assumptions in shared code.

Ozma already has the main seams: the device graph models instances and relationships; `ozma-hardware` builds a host snapshot and backs the node hardware API; `ozma-thermal` reads hwmon sensors and owns opt-in PWM control; storage health has separate authenticated node routes. The work is to make hardware inventory a correlated subgraph of the existing device graph, reconcile overlaps, fill source gaps, and make the data contracts honest and extensible. It must not become a parallel inventory whose records drift from Devices.

## Reference hardware classes and current coverage

| Class from setup | Ozma surface today | Gap to close |
|---|---|---|
| CPU, memory, motherboard/BIOS | `ozma-hardware` snapshot | Improve actual Linux coverage and represent unavailable readings as unavailable rather than numeric zero. Keep detailed per-core/SPD data optional by platform. |
| GPUs | `ozma-hardware` snapshot | Check sensor parity and source provenance; no queen-specific GPU assumptions. |
| SATA, SAS, NVMe block devices | `ozma-hardware` storage + storage-health routes | Ensure SCSI/SAS devices enumerate consistently and merge inventory, SMART, temperature, and I/O by stable device identity. Avoid duplicate competing pollers. |
| SAS HBAs / storage controllers | PCIe inventory can identify devices | Missing general controller inventory and controller sensor provider. Add HBA temperature as a generic controller sensor, not a `lsiutil` field in the common model. |
| Disk temperatures | SMART data and thermal hwmon sources overlap | One normalized sensor catalog should include temperatures from hwmon, SMART/SCSI log pages, NVMe, and controller-specific providers. Preserve per-drive readings. |
| Temperature aggregates | Not a first-class hardware concept | Support derived groups (for example hottest member of a configured storage group) with member IDs, freshness, and an explicit aggregation rule. Do not bake `max_temp`/`hba_max` names into collectors. |
| Fans, PWM, voltage rails | `ozma-thermal` hwmon | Retain hwmon as one provider. Let policies refer to normalized discovered sensor IDs regardless of whether readings came from hwmon or another read-only provider. Preserve current explicit opt-in and restore guarantees for control. |
| NICs and link counters | `ozma-hardware` network snapshot | Check speed/rate and link metadata on queen's 10GbE/2.5GbE/1GbE interfaces; missing driver data must remain distinguishable from a down link. |
| Power/battery | `ozma-hardware` battery/RAPL | Model optional power sources and platform-specific availability; queen has no battery and uses desktop power telemetry. |
| Chassis/enclosure identity and physical layout | Python `agent/chassis_db.py` has chassis models, instances, locations, and bay maps; `agent/storage_manager.py` discovers SES enclosures and slot mappings | Reconcile with the Rust node/controller surfaces and represent these as graph entities related to the existing server/device identity. Join SMBIOS/FRU and enclosure identity to a model when known, and retain operator-supplied location/layout when hardware cannot identify it. |
| Manufacturer management interfaces | Device database describes BMC families; node definitions have BMC fields; enclosure manager has Linux/FreeBSD SES paths | Add provider entities and management relationships to the hardware graph, with capability discovery and per-vendor qualification. Do not make an OEM protocol a required dependency for basic inventory. |
| ZFS pools, datasets, VMs, containers, services | Not host hardware inventory | These are resource/service classes. Expose through dedicated storage/platform integrations where needed; do not overload physical disk records or claim container orchestration parity as part of this hardware plan. |

## Proposed shape

1. **Separate inventory from observations.** Inventory records describe host components and relationships; observations carry value, unit, source, sample time, and status. Keep a stable component ID distinct from volatile paths such as `/dev/sdb`, `/sys/class/hwmon/hwmon3`, and PCI enumeration order.
2. **Use provider adapters.** Linux providers may read sysfs/hwmon, invoke bounded `smartctl`/`nvme`/`sg_logs`, or use an optional controller utility. The common model must not depend on a particular executable or vendor. A missing tool, unsupported command, permission error, timeout, absent sensor, and stale last-known value are separate states.
3. **Share readings across APIs.** Hardware inventory, storage health, the thermal status API, controller proxies, and metrics should consume the same normalized observation IDs. Avoid a second independent poller for a device just because a consumer needs its value.
4. **Keep control separate.** Discovery and telemetry remain read-only. A thermal policy may select any compatible temperature observation. PWM writes still require explicit enablement, authorization, fail-safe behavior, and restoration of firmware control.
5. **Make derived values explicit.** Aggregates are declared groups over stable observation IDs with a function (max/min/mean), freshness threshold, and missing-member policy. Return the contributing members and status; never silently convert missing data to a plausible temperature.
6. **Preserve compatibility.** Extend the current `HardwareSnapshot` and thermal APIs additively where possible. Version any externally consumed schema if a breaking normalization is needed; retain compatibility aliases while callers move.
7. **Connect physical identity to topology.** A chassis model describes possible bays and slots; a chassis instance records this machine's identity and location; enclosure/SES or BMC observations map live devices to physical slots. Keep model data, live topology, and operator-maintained location as separate sources.
8. **Make the existing device graph canonical.** Hardware inventory enriches and relates to existing graph devices using the graph's identity, deduplication, location, provenance, and freshness rules. A host snapshot is a collection response or projection, not a second canonical object store.

## Hardware graph model

Build on the existing Device/Port/Link graph primitives and `HardwareIdentity` fields in `docs/routing/graph-primitives.md`. Extend the canonical graph schema where it lacks hardware containment, attachment, management, or measurement relationships; do not imply that the current routing relationship vocabulary already covers these. Represent hardware at the level needed to correlate inventory, telemetry, physical position, and control paths:

```text
host/device ─contains──────────── chassis instance ─has-slot────── bay/slot
     │                               │                                │
     ├─contains── motherboard/CPU/RAM/GPU/NIC/PSU/fan                └─contains── drive
     │                   │                                              │
     │                   └─connected-via── bus/controller/port──────────┘
     └─managed-via── BMC/service ─observes/controls── sensors/components
                                      │
                                      └─reports── timestamped observations
model catalog ─model-of── physical instance       thermal group ─member-of── observations
```

- **Reuse Device identity.** A physical server, BMC, storage enclosure, disk, NIC, GPU, and other independently identifiable units link to existing graph Device IDs where those entities already exist. Do not mint duplicate device records just to serve the hardware endpoint. Embedded components may be graph sub-entities with `contained_by`/`part_of` relationships and their own identity only when useful.
- **Keep catalog models separate from instances.** A chassis/model database entry describes a family or configuration. The graph instance carries serial/asset evidence and `model_of`/catalog-match provenance. A model match must not collapse multiple physical units into one graph node.
- **Represent topology as typed relationships.** Include containment, installed-in/slot occupancy, bus attachment, connection, management, observes, controls, and physical location. Use existing Port/Link semantics where a connection is a signal or transport path; define the missing hardware relationship types in the canonical graph schema rather than creating a parallel bespoke topology format.
- **Make identity reconciliation evidence-based.** Correlate SMBIOS, DMI, FRU, PCI IDs, MACs, WWNs, SMART serials, SES slot IDs, BMC inventory, and operator assignments with source and confidence. Hardware model tuples are not unique instance IDs. Conflicts remain visible for resolution; do not silently merge on vendor/model/name alone.
- **Attach telemetry to graph entities.** Sensors are graph entities or typed observation sources attached to the component they measure. Each observation includes metric, value/unit, source/provider, sample time, freshness, and availability. This lets a disk temperature be traced through disk → bay → enclosure → server and lets thermal policy consume the same reading.
- **Treat aggregates as graph queries/views.** A hottest-drive group is a configured selection over observation entities with explicit membership/freshness and derivation metadata, not a synthetic device or collector-specific metric name.
- **Preserve source and time on relationships.** Dynamic relations such as “drive occupies slot 4” can change; store observation time/source and validity so replacement history is retained. Static relations such as a CPU belonging to a motherboard can use a slower refresh policy.
- **Expose consistent projections.** Hardware and storage APIs, fleet/device views, metrics, and thermal control read graph-backed facts or a shared cached projection. They must resolve the same canonical entity and observation IDs.

## Implementation sequence

### 1. Contract and reconciliation

**Partial implementation:** Linux and Windows hardware snapshots now add
`storage[].smart.temperature_reading` for parsed SMART reports. It identifies
the `smartctl` source field and collection time, and distinguishes a numeric
reading (including zero) from a report with no usable temperature. An absent
reading record, including on older snapshots, carries no new evidence. The
legacy numeric fields are unchanged. This reuses the collector's existing
SMART report; it does not add another probe or assert sensor sample time.
The node storage-health parser now emits the same reading shape alongside its
legacy integer temperature. It preserves that endpoint's existing preference
for NVMe composite temperature before the generic `temperature.current`
field and identifies which source was selected. A failed probe has no
temperature-reading record; a parsed report without usable temperature has a
reading with no value. The two endpoints can still collect independently;
identical reading shapes do not imply a single observation or a shared cache.

- Map `ozma-hardware::StorageInfo` and the storage-health API to canonical device-graph entities and observations; document which collector owns each field.
- Define the hardware graph entity/relationship profile, graph IDs, identity correlation rules, provenance/confidence fields, and static-versus-dynamic relationship freshness.
- Map existing host, chassis, enclosure, and physical-drive records onto existing Device IDs before creating any new IDs. Specify a migration/reconciliation path for Python agent inventory and Rust hardware snapshots.
- Define common component, sensor-observation, and derived-group types with optional values and explicit availability/freshness/provenance.
- Decide how old numeric zero defaults serialize during migration; zero must not mean both “measured zero” and “unknown.”
- Keep per-platform collectors behind the existing collector abstraction and avoid making Linux-only fields mandatory.

### 2. Storage-class completeness

**Source audit:** the current Linux inventory iterates `/sys/block`, excludes
device-mapper entries by name, and calls `smartctl` without a protocol argument
even though the collector receives an interface label. That label can be a
legacy SATA fallback when no transport attribute exists. Treat it and the
device path as display/locator data, not graph identity or proof of the
right protocol. Disambiguating SAS, NVMe namespaces and multipath calls for
qualified source evidence rather than changing command selection from a
name heuristic. The storage-health route already exposes optional readings
and bounded per-device probe failures; sharing its collection/cache lifecycle
with inventory remains a separate step.
Linux disk-rate compatibility fields now reuse the counter-reset handling
already used for NIC telemetry, so a decreased counter after a reset or path
reuse does not underflow. That legacy zero rate is not evidence of zero I/O
or a resolved physical identity.

- Audit `/sys/block` filtering and stable IDs for whole devices, partitions, multipath, device mapper, and virtual block devices.
- Verify `smartctl` protocol selection for SATA, SAS/SCSI, and NVMe; include useful SCSI log-page temperature and NVMe composite/sensor temperatures when reported.
- Reuse the storage-health route's bounded command, path validation, output limits, and typed unavailable/error behavior.
- Preserve per-device identity and distinguish temperature source and age; merge readings instead of overwriting a real value with a default.

### 3. Controller and bus class

- Add generic PCIe storage-controller inventory: vendor/device IDs, driver, slot/path, model label, and attached-device relationships where the OS exposes them.
- Add an optional Linux controller-sensor provider interface. Implement an LSI/Broadcom SAS provider using a bounded, configured executable/transport (including `lsiutil` where available), parsing only documented temperature fields and units.
- Treat “controller reports no sensor” as unavailable, not 25 °C or zero. An operator may configure a safe fallback policy at the consumer edge if required.
- Keep vendor-specific parsing and command arguments inside the provider; no `hba0`, port 1/2, or SAS3008 assumptions in core types.

### 4. Chassis data and manufacturer interfaces

- Reconcile the existing `agent/chassis_db.py`, `agent/storage_manager.py` SES mapping, `docs/routing/device-database.md` `ServerChassisSpec`/`BmcSpec`, and the Rust node hardware API. Reuse their concepts and fixtures rather than creating a second unrelated chassis catalog.
- Represent chassis model/specification, discovered chassis instance identity (manufacturer, model, serial/asset tag where available), physical location, installed components, bays, and current slot-to-drive mapping as distinct records with explicit provenance.
- Resolve chassis facts from SMBIOS/DMI and FRU first, then enrich from a local/community model catalog. Let operators correct incomplete or wrong firmware data; never infer a specific model from a broad vendor match alone.
- Define a manufacturer-interface adapter contract around capabilities such as inventory/FRU, sensors, fans, power supplies, drive slots, event logs, firmware inventory, and control. Implement standard Redfish and IPMI providers where available, then OEM adapters (for example iLO, iDRAC, XClarity, and Supermicro interfaces) behind the same contract.
- Discover interface capabilities and supported operations at runtime. Vendor/model/firmware combinations differ; report the actual supported subset and qualification evidence rather than treating a brand name as proof of compatibility.
- Prefer authenticated, encrypted management transports. Keep BMC credentials in the existing secret/configuration boundary; do not expose passwords, session tokens, or sensitive serials in logs or metrics. Certificate verification and explicit trust configuration must be supported.
- Keep management reads separate from actions. Inventory, telemetry, and event-log reads are read-only by default. Power control, firmware changes, and enclosure LED actions require separate capability authorization, an auditable operation, and explicit operator policy; a generic monitoring credential must not grant them implicitly.
- Preserve offline operation: machines without a BMC, or with a vendor interface Ozma has not qualified, still get local DMI, sysfs, hwmon, SMART, and SES coverage where available.

### 5. Graph integration and correlation

- Implement hardware discovery as graph updates: upsert entities by canonical stable identity, attach new identity evidence, and reconcile provider observations without duplicating existing Devices.
- Add or reuse typed relationships for server/chassis containment, component installation, bus/controller attachment, drive-to-slot occupancy, BMC management, sensor measurement targets, and location.
- Preserve multiple identity claims and their sources. Report ambiguous matches for operator resolution; never merge solely because two providers return the same model or display name.
- Define lifecycle behavior for hot-plug, replacement, missing devices, reused `/dev` names, firmware changes, and BMC/SES slot remapping. Retire or mark stale graph assertions without deleting historical evidence.
- Provide graph queries/projections for “what is this component?”, “where is it?”, “what slot is it in?”, “what observes it?”, “what management path reaches it?”, and “what other facts came from this same device?”

### 6. Thermal and aggregation integration

- Feed normalized temperature observations to `ozma-thermal` alongside hwmon readings.
- Add configured groups for drive, controller, chassis, or other zones. Derive queen-like hottest-drive and hottest-HBA inputs from membership, not hard-coded export names.
- Include freshness and source status in thermal state. A required sensor becoming stale/unavailable must take the existing fail-safe path and be visible in API output.
- Keep all PWM control restrictions and safe restoration semantics unchanged while generalizing sensor sources.

### 7. API, metrics, and operator configuration

- Expose controller inventory and observations via the existing hardware API; make thermal profiles address stable observation/group IDs.
- Expose chassis and management-controller identity/capabilities via hardware/device inventory APIs; keep manufacturer credentials and privileged control endpoints out of the read-only snapshot.
- Provide chassis model and instance configuration/import paths, including manual location and bay-layout corrections, and merge SES/BMC slot observations without losing their source.
- Add metrics from the same observation stream, with bounded labels (class, provider, stable sanitized ID); never use serial numbers as metric labels.
- Provide examples for a mixed SATA/SAS/NVMe host and for an HBA with no temperature sensor; configuration should select provider and policy, not inject shell commands.
- Document privileges and optional system packages per provider, plus explicit unsupported/unverified states.

### 8. Qualification on queen

- Compare Ozma output with `smartctl`, `sg_logs -t`, `nvme`, `lsiutil -p<n> -a 25,2,0,0`, sysfs, and CoolerControl's current files.
- Confirm every physical disk appears once with correct transport, model, capacity, and any available temperature; include NVMe and both HBAs.
- Confirm each disk, HBA, chassis/enclosure, and slot links to one canonical graph entity; trace each drive from server to controller/bus to SES slot and correlate its temperatures/SMART observations back to that entity.
- Confirm inventory and management providers enrich existing Device IDs rather than creating parallel duplicate records; exercise ambiguous identity and replacement cases with fixtures.
- Confirm missing/permission-denied/timeout cases remain typed and do not become fake values or stale-as-fresh readings.
- Verify derived groups identify their member set and thermal policies can consume them in read-only mode. Test PWM only through the existing explicit opt-in flow and a controlled maintenance procedure.
- Keep live hardware evidence distinct from fixture/unit evidence; the reference inventory is not proof of successful collection.
- Queen has a generic 4U 24-bay chassis and SAS3008 HBAs but no documented BMC in the setup inventory. Qualify chassis identity/catalog matching and SES slot mapping there; validate Redfish/IPMI/OEM adapters on representative supported hardware or captured protocol fixtures, and mark each vendor/model/firmware tuple accurately.

## Acceptance criteria

- The generic model covers each physical class listed above without encoding queen's device names or quantities.
- Hardware is queryable as a correlated subgraph of canonical Devices, with identity evidence, component relationships, physical slots, management paths, and sensor observations linked to the same entities.
- Existing Device identities are reused; ambiguous identity matches are surfaced and never silently merged.
- A SAS/SCSI drive temperature and a SAS HBA temperature can enter the same thermal policy input graph as hwmon CPU/GPU/board sensors.
- Chassis model, instance, physical location, bay topology, and live slot occupancy remain distinct and can be joined when evidence supports the relationship.
- Manufacturer interface providers share a capability-based contract; one vendor implementation cannot add vendor-specific fields or dependencies to the common inventory model.
- Readings expose value, unit, source, timestamp/freshness, and availability; missing information is not reported as a fabricated zero or neutral temperature.
- Storage health and hardware inventory do not run duplicate unbounded probes for the same device.
- Derived aggregates are configurable, traceable to members, and safe when members are missing or stale.
- Discovery remains read-only; PWM control remains opt-in and restores the previous controller mode.
- API and metrics changes are documented, and platform/provider qualification status is explicit.

## Likely implementation areas

- `ozma-hardware/src/lib.rs`: normalized observations, component identity, Linux block/controller collection.
- `ozma-hardware` platform modules: explicit supported/unsupported collector behavior.
- `ozma-thermal/src/model.rs` and `ozma-thermal/src/hwmon.rs`: provider-neutral temperature source boundary; retain hwmon PWM backend.
- `agent/chassis_db.py` and `agent/storage_manager.py`: existing chassis catalog/instance and SES slot mapping; align contracts and decide the migration/integration boundary with Rust.
- `docs/routing/graph-primitives.md`, device graph storage/query paths, and graph API: canonical identity and relationship schema, typed hardware edges, upsert/reconciliation, and correlated queries.
- `docs/routing/device-database.md` and node/controller APIs: existing chassis/BMC vocabulary and fleet-level exposure.
- `ozma-node`: hardware/thermal API wiring and shared polling/cache lifecycle.
- `docs/routing/hardware.md`, storage-health docs, thermal docs, and `docs/plan-execution-status.md`: contracts and evidence state.

The additive SMART projection above is the first runtime slice; shared
collection, stable correlation and hardware qualification remain open.
