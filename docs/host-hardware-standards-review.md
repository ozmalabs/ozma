# Correlated host hardware graph: standards and SDK review

**Reviewed source:** [Host hardware capability coverage plan](host-hardware-capability-plan.md),
merged in `6f9d9aed0`. **Finding:** use a hardware profile of the existing graph,
not a parallel inventory. The plan has the right seams: device identity,
attachment and containment, independent observations, shared read paths, and
separate thermal authority. The missing contract details are identity scope,
correlation history, measurement selection and safe handover of control.

## Comparable systems

| Source | Reuse and limits |
|---|---|
| [DMTF Redfish](https://www.dmtf.org/standards/redfish) and [SNIA Swordfish](https://www.snia.org/tech_activities/standards/curr_standards/swordfish) | Map systems, chassis, controllers, devices, sensors and logical storage by explicit relations. A service URI or slot is a provider locator, not a cross-host asset ID. A standard schema does not qualify every firmware operation. |
| [ENTITY-MIB, RFC 6933](https://www.rfc-editor.org/rfc/rfc6933.html), [ENTITY-SENSOR-MIB, RFC 3433](https://www.rfc-editor.org/rfc/rfc3433.html) and [OpenConfig platform](https://github.com/openconfig/public/blob/master/release/models/platform/openconfig-platform.yang) | Reuse independently typed containment and sensor metadata: quantity, units/scale, operational status, update semantics and uncertainty about removability or internal topology. A provider's index is scoped; a zero or sentinel has meaning only under that source's contract. |
| [DMTF PMCI/PLDM](https://www.dmtf.org/standards/pmci) and [Linux hwmon ABI](https://docs.kernel.org/hwmon/sysfs-interface.html) | Treat management transport and provider, inventory, sensor readings and effectful commands as separate capabilities. Normalize documented units at the boundary. Handle missing, faulted and unsupported channels; enumeration names are not identity. |
| [NetBox device bays](https://netbox.readthedocs.io/en/stable/models/dcim/devicebay/) and [NMDA, RFC 8342](https://www.rfc-editor.org/rfc/rfc8342.html) | Retain a bay and the occupant separately. Reconcile expected placement and operational reports without letting either overwrite the other. Imported infrastructure catalogs are not live proof of occupancy. |

## Decisions incorporated in the SDK draft

- **Identity requires typed scope and strength.** Asset, incarnation, bay,
  path and logical storage object can have different IDs. Correlation rules
  belong to a declared identity namespace and scope; matching a serial of
  unspecified scope, a model, `/dev` name, or a reused slot cannot prove
  identity. Multipath can name one logical unit on several routes; the LUN,
  namespace, partition, virtual disk and physical device remain distinct.
  Retain conflicting claims and explicit reconciliation decisions.
- **Relations have history.** Record the validity and source of occupancy,
  attachment and management relationships. A drive can move and a bay can
  receive a replacement. A partial provider snapshot cannot retire an
  unseen asset. Geometry and operator placement do not prove electrical or
  management reachability.
- **Readings need measurement semantics.** Distinguish a named sensor,
  measured quantity, provider, unit, sample/ingest times and status. An NVMe
  composite and a device sensor can both be temperatures without measuring
  the same thing. Reuse a bounded collector or cache where authorized; retain
  alternative reports and define source preference, freshness and conflict
  handling for consumers. Aggregates carry member selection, coverage, unit,
  age and missing-member semantics. A valid zero remains zero.
- **Control is independently qualified.** Do not promote discovered sensors
  or a management credential into actuation rights. Preserve explicit PWM
  opt-in, effective writer, fallback and restoration. The existing hwmon
  implementation attempts restoration on `Drop` and keeps failed restores
  retryable; it is not evidence that a process crash or broken control path
  restores the original mode. Qualify that separately before promising it.

## Implementation implications

The current [`StorageInfo`](../ozma-hardware/src/lib.rs) uses concrete numeric
fields, including a default `0.0` temperature. Follow the merged plan's
additive migration: expose a normalized optional reading with status and
provenance alongside legacy projections first. Do not interpret every legacy
zero as unknown or change the existing serializer implicitly. Identify the
writer and cache bound for each observation before changing polling. Keep
`smartctl`, SES, vendor utilities, BMC credentials and live host qualification
in the runtime, not the SDK. The reference fixture can prove identity and
reading semantics without touching the reference host or hardware controls.

See the [SDK hardware profile](../sdk/spec/prose/profiles/host-hardware.md)
and [deterministic vectors](../sdk/conformance/golden/host-hardware-draft.json).
