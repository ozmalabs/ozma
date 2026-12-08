# Network features: assessment, build and integration plan

**Status:** proposed execution plan. Phase IDs are work packages for a future
session. The [Network IR proposal](../../network-ir.md) and
[NetworkDeviceSpec proposal](../../network-device-spec.md) describe the design;
this plan specifies the order, owners, and evidence required to implement it.

## Assessment

| Area | Starting point | Integration gap |
|---|---|---|
| Controller and host services | [`main.py`](../../../controller/main.py#L628) starts separate IoT VLAN, Wi-Fi AP, DNS filter and router-mode managers; [`api.py`](../../../controller/api.py) exposes existing `/api/v1/iot/*` and `/api/v1/router/*` surfaces. | Preserve those callers. Identify which manager owns persistent config, effective kernel state and each write scope before connecting a reconciler. DHCP/DNS and Wi-Fi are dependencies in v1; do not absorb their configuration surfaces wholesale. |
| Managed devices | [`iot_network.py`](../../../controller/iot_network.py#L784) selects native Linux, UniFi, MikroTik, OpenWrt and pfSense. [`net_integrations`](../../../controller/net_integrations) has a separate narrow backend contract and a RouterOS implementation. | Two interfaces with overlapping responsibilities. The narrow contract can turn read errors into empty snapshots; compatibility methods can return success without applying policy. Baseline both paths, identify actual callers, and adapt qualified operations individually rather than declaring vendor-wide support. |
| Fabric routing | The [routing engine](../../routing/implementation.md) discovers devices, builds pipelines and scores paths; the draft [network device model](../../routing/devices.md#network-switches-and-routers) already names ports, VLANs and management surfaces. | Share resource IDs and publish scoped evidence; a fabric route recommendation cannot itself mutate network configuration. Distinguish a physical connector from directional graph ports and from a scoped OS/provider interface. |
| Network management | [Security posture](../../routing/security.md) calls for management-network separation and IoT isolation. Mesh and relay are current Ozma transport concerns. | No common forwarding/policy contract or versioned target capability/deviation catalog substantiated by these paths. Model management reachability independently, including the dependencies of a proposed change. Keep Ozma mesh compatibility and transport failover on their current path. |
| Qualification | Provider APIs, existing implementation and lab fixtures are different evidence levels. | No support claim without operation-level coverage, named revisions and recorded results. Inventory coverage does not imply dry-run, write, recovery or verified reachability. |

### Repository baseline

The following ran successfully on the planning checkout (**698 passed**).
Repeat it on the execution branch and record any differences. These tests are
controller and routing regressions, not provider or lab qualification.

```sh
python3 -m pytest tests/unit/controller/test_iot_network.py \
  tests/unit/controller/test_router_mode.py \
  tests/unit/controller/test_wifi_ap.py \
  tests/unit/controller/test_dns_filter.py tests/unit/test_routing \
  -q -p no:cacheprovider
```

## Release scope and contracts

The first release is **read-only inventory and policy analysis**: import a
bounded lab topology, show provenances and blind spots, explain display-flow
reachability and management-segment isolation, and dry-run a proposed policy
where an adapter can lower it. A later release qualifies managed writes one
target and one operation at a time. Start with Linux and RouterOS; cover
UniFi, Windows and D-Link read-only using exact revisions. OpenWrt and pfSense
remain visible as existing compatibility paths pending equivalent evidence.

- **Network IR** carries interface and topology references, protocol profiles,
  transformations, traffic selectors, ordered policy, defaults and observed
  forwarding evidence. Initial semantics: Ethernet/VLAN, IPv4/IPv6 and the
  transport selectors needed by the fixture, plus a non-IP SocketCAN selector
  fixture. Other profiles may round-trip opaquely. An unknown critical field
  yields an indeterminate result or blocks lowering; it is never erased to
  broaden a rule.
- **NetworkDeviceSpec** carries model, family, hardware, software and API
  applicability, limits, capabilities by operation, and evidenced deviations.
  Keep local instance exceptions and credentials outside the shared catalog.
- **Provider** observes or lowers/executes a qualified subset on a scoped
  target. Return explicit complete/partial/unavailable observations, scope,
  freshness, and opaque or unsupported data. Separate operation authority
  from provider selection. Read-only adapters receive no write authority.
- **Feedback and residual** are shared across surfaces. Distinguish inferred
  permitted/denied/indeterminate from measured flow evidence, and command
  acknowledgement from readback. A residual identifies the requirement,
  limiting constraint or missing evidence, and available recourse.

Dependency order: **N0 → N1 → (N2-L, N2-M, N2-U, N2-W, N2-D) → N3 → N4 → N5**.
N3 can start against N1 fixtures while adapter work runs; its exit requires
both Linux and RouterOS. The three other adapter packages can land separately
after N1. They do not block the Linux/RouterOS read-only release if their
coverage is reported as pending. N6 is incremental and follows qualification.

## Agent work packages

### N0 — Baseline and boundaries

**Owner:** integration lead. Trace normal UI/API callers, startup flags, state
storage and privilege boundaries for IoT, router mode, both backend contracts,
Wi-Fi/DNS/DHCP and graph discovery. Produce a matrix keyed by operation and
provider: code path, tested revision, ownership, read/write/verify support,
and unavailable/partial behaviour. Identify fixtures and commands the next
agents can reproduce. Record data provenance and redistribution terms before
vendoring provider exports or catalogs. Keep this phase to source and fixture
work; do not reconfigure a live deployment.

**Exit:** name the two initial concrete lab targets and versions, the normal
controller compatibility checks, the owned lab change boundary, and any
equipment or privilege blockers. An untested path is recorded as unverified.

### N1 — Shared model and conformance fixtures

**Owner:** contract agent. Own experimental IR and result types, common golden
fixtures, and validators. Draft with the current controller as the first
consumer; keep the serialized contract language-neutral. Use an isolated
controller module rather than introducing a new runtime for this phase. Agree
provider input/output and fixture formats at merge before forking adapters.
Defer publishing a stable SDK schema until N3 exercises two adapters.

**Exit:** fixtures cover scoped interface identity across rename/reimport,
connector sharing and directional ports, VLAN/default policy and rule order,
IPv4/IPv6 and non-IP selectors, unknown critical extensions, stale/partial
evidence, and a model/firmware deviation that changes an operation’s result.
Fixtures include exact/unsupported/indeterminate results and expected residuals.

### N2 — Provider adapters (parallel tracks)

**Owners:** one agent per selected track, each owning only its adapter and
fixtures. First import recorded, sanitised data; separately qualify any live
read against a named target. Report facts and read coverage per operation.

| Track | Surface and deliverable | Required fidelity case |
|---|---|---|
| **N2-L Linux** | Interface, bridge/VLAN and route observations via rtnetlink; scoped nftables import and offline lowering for the fixture subset. | Namespace and persistent-config owner stay explicit; unmodelled hook/order or offload state yields a residual. |
| **N2-M RouterOS** | Reuse the qualified REST/native transport pieces under `controller/net_integrations/`; import bridge/VLAN and the fixture policy subset, then lower offline. | Keep configured versus operational offload separate and scope claims to the model, chip and RouterOS version. |
| **N2-U UniFi** | Import documented site/device/network observations for a named API and gateway/controller combination. | Controller intent and device provisioning/effective state are distinct; an absent operation is not an empty successful result. |
| **N2-W Windows** | Import adapter, route and active firewall observations from fixed OS-build fixtures; optional separate Hyper-V profile where available. | Record source and management ownership for active policy, and separate host and virtual-switch interface identities. |
| **N2-D D-Link** | Import one named hardware revision's interface/VLAN inventory from standard or vendor-specific SNMP fixture data. | A different revision or missing MIB object cannot prove the same capabilities; report partial observations. |

**Exit per track:** provider fixtures reproduce success, empty, partial, and
unavailable cases where applicable; unknown data survives import with scope;
the provider reports unsupported operations explicitly. Linux and RouterOS
also run the shared offline dry-run fixture. No live writes in N2.

### N3 — Read-only controller, graph and policy integration

**Owner:** integration agent. Own controller/API and graph wiring; adapter
agents keep their module boundaries. Add a scoped read-only inventory and
explain/dry-run surface. Show matched device/profile, freshness, enforcement
point, supported and unmodelled semantics, and residuals. Make the graph
consume scoped facts by stable reference. Let existing routing use the
result as evidence without turning a session request into a network write.
Batch updates by snapshot and avoid replacing good observations with failed
reads. Reuse existing auth and surface only allowlisted/redacted fields.

**Exit:** through the normal controller entry point, load a Linux and RouterOS
lab fixture, explain a declared display flow and blocked management flow, and
show indeterminate for stale/missing critical evidence. Existing IoT/router
routes and mesh/session behaviour pass baseline compatibility checks. The
read-only worker has no device write grants. Review the exercised contract for
SDK extraction and publish a support matrix with exact revisions.

### N4 — Write planning and reconciliation contract

**Owner:** change-coordination agent. Implement inspectable plan/approve/apply
boundaries behind an opt-in surface; use fake targets in this phase. Plans
include desired effects, observed revision/fingerprint, per-operation owner,
ordering and management-path impact, adapter capability and a recovery plan.
Serialize writes per owned resource, bound retries, and persist enough state to
read back and reconcile after interruption. An uncertain result triggers
observation before retry. Do not claim an atomic multi-device transaction.

**Exit:** deterministic tests prove stale plans are rejected; repeated requests
do not reapply completed changes; partial failure, lost acknowledgement,
process restart, overlapping operations and a management-path dependency
produce the expected state and residual. Unqualified targets remain read-only.

### N5 — Live qualification and compatibility bridge

**Owner:** lab/operator agent and integration reviewer. Begin with one bounded
Linux operation against resources explicitly owned by Ozma in an authorised
lab. Capture before/after configuration, observed forwarding, continuing
management reachability, recovery and drift. Repeat on one RouterOS revision
only if it meets the same required guarantees. After qualification migrate
one existing IoT or router-mode operation through the new path behind opt-in;
keep one writer per resource and preserve existing API behaviour.

**Exit:** record scope, versions, plan and evidence without credentials.
Demonstrate desired and undesired flows from agreed endpoints, explain the
limits of the evidence, and verify recovery after a controlled failure. Gate
the migration on the compatibility checks from N0. If live access, permission
or recovery guarantees are missing, record a blocker and retain dry-run only.

### N6 — Expand capability coverage

**Owner:** separate provider agents after qualification. Add one independently
testable capability at a time: UniFi policy or VLANs, Windows host firewall or
Hyper-V policy, D-Link management on a proven hardware revision, OpenWrt/pfSense,
or additional standards-based providers. Add DHCP, DNS, Wi-Fi, overlays and
new packet profiles when an actual intent needs them. Each package names the
operations, versions, default/persistence semantics, evidence and recovery it
supports. Extend policy semantics only when two mappings or a concrete unmet
requirement justify it.

## Handoff and merge rules

Give each execution agent the phase ID, this plan, the applicable linked
specs, and its approved fixture or lab scope. Use separate worktrees for
parallel tracks. N1 owns shared contracts; N2 tracks own provider code and
fixtures; N3 owns API and graph wiring. Send shared-contract gaps back to the
integration lead rather than changing types independently. For each phase
return the commit or diff, commands run and results, fixture and target
versions, resolved and unresolved residuals, and explicit **PASS / PARTIAL /
BLOCKED** against the exit criteria. Merge only after reviewing the evidence.
