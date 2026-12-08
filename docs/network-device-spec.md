# NetworkDeviceSpec and provider landscape

**Status: design proposal.** The sources below identify reuse candidates and
documented platform differences. They are not an Ozma support matrix.

See the [build and integration plan](network-build-integration-plan.md) for
agent work packages, merge order and qualification gates. The [experimental
two-provider flow vector](network-flow-fixture-encoding.md) exercises the
controller's Linux and RouterOS inventory bindings without device applicability
or capability claims.

## What to reuse

| Existing work | What Ozma can take from it | Boundary |
|---|---|---|
| [NetBox](https://netbox.readthedocs.io/en/stable/) and its [Device Type Library](https://github.com/netbox-community/devicetype-library) | Import model and module templates, interface inventory, cabling, IPAM and VLAN records; map them to Device Specification and Resource Graph identities. | Inventory or intended design is not observed forwarding. Check upstream data license and provenance before redistribution. |
| IETF YANG: [interfaces](https://www.rfc-editor.org/rfc/rfc8343.html), [topology](https://www.rfc-editor.org/rfc/rfc8345.html), [routing](https://www.rfc-editor.org/rfc/rfc8349.html), [ACLs](https://www.rfc-editor.org/rfc/rfc8519.html), [YANG Library](https://www.rfc-editor.org/rfc/rfc8525.html); [OpenConfig](https://www.openconfig.net/projects/models/) | Reuse object semantics and mappings for interfaces, network instances, forwarding, ACLs and telemetry. Import advertised module revisions, features and deviations. Bind via NETCONF or [gNMI](https://github.com/openconfig/reference/blob/master/rpc/gnmi/gnmi-specification.md) as appropriate. | An advertised schema does not establish support for each operation, accurate readback, atomicity across devices, or packet-level effect. Keep paths and vendor augmentations in the provider mapping. |
| [OpenConfig Feature Profiles](https://github.com/openconfig/featureprofiles/blob/main/proto/metadata.proto) | Adopt the idea of explicit exceptions tied to vendor, hardware model, software version, and conformance tests. Its metadata includes missing telemetry, scale limits, and order-dependent operations. | Test deviations are inputs to capability evaluation, not permission to waive an Ozma requirement. |
| [NAPALM](https://napalm.readthedocs.io/en/latest/support/) and [Ansible network resource modules](https://docs.ansible.com/projects/ansible/latest/network/user_guide/network_resource_modules.html) | Reuse tested getters, parsed exports, offline renderers or deployment backends where covered. Use their separation of gather, parse, render and apply, and NAPALM's per-driver transaction/rollback matrix. | Qualify each operation on the actual platform. A render or successful commit does not verify packet behaviour; merging, replacing, and overriding have different ownership implications. |
| [Batfish](https://batfish.readthedocs.io/en/latest/supported_devices.html) | Optional offline reachability and change-analysis provider for supported snapshots. Import results with the snapshot identity, parse coverage and unresolved assumptions. | Documented support includes several enterprise OSes, FRR, SONiC and host iptables. Do not infer coverage for the named Ozma targets or for nftables. Analysis is evidence about a model, not live readback. |
| [IANA protocol registries](https://www.iana.org/protocols), [IF-MIB](https://www.rfc-editor.org/rfc/rfc2863.html), [Q-BRIDGE-MIB](https://www.rfc-editor.org/rfc/rfc4363.html) | Reuse protocol identifiers and standard observations across providers; use SNMP MIBs for interface and VLAN inventory where implemented. | A number registry is not protocol semantics; a readable object is not evidence that the whole policy is observable or writable. |

Use these as import sources, interfaces, or independent validation. Keep
[Network IR](network-ir.md) as the common vocabulary for desired policy,
observations and effective behaviour, including non-IP profiles. Neither a
vendor configuration tree nor a tool's feature matrix should define that vocabulary.

## Provider coverage to investigate

| Target | Best initial surface | Distinctions to capture in the catalog |
|---|---|---|
| **UniFi** | Versioned [UniFi Network API](https://developer.ui.com/) for site/device inventory and documented network operations. [Firewall policy writes](https://developer.ui.com/network/v10.6.106/updatefirewallpolicy) are documented for specific API versions. | Controller/API version and site ownership are independent of gateway, switch and AP models and firmware. Capture controller configuration separately from device provisioning and observed enforcement. Treat legacy APIs as a distinct provider profile. |
| **MikroTik** | RouterOS REST or native API; Ozma already has adapters for both transports in [`mikrotik.py`](../controller/net_integrations/mikrotik.py). | Distinguish RouterOS versions, switch silicon and configured datapath. The [bridge port reference](https://manual.mikrotik.com/docs/cli-reference/interface/bridge/port/) distinguishes configured `hw` from operational offload, and documents limits tied to bridge settings. Do not apply a RouterOS profile to a SwOS device. |
| **Windows** | [NetAdapter](https://learn.microsoft.com/en-us/powershell/module/netadapter/get-netadapter), [NetTCPIP](https://learn.microsoft.com/en-us/powershell/module/nettcpip/), and [NetSecurity](https://learn.microsoft.com/en-us/powershell/module/netsecurity/get-netfirewallrule) for host observations. [Hyper-V](https://learn.microsoft.com/en-us/windows-server/virtualization/hyper-v/get-started/create-a-virtual-switch-for-hyper-v-virtual-machines) is a separate surface for virtual switch, attachment and VLAN state. | OS edition/build, installed role, and NIC/driver are distinct. Keep active firewall policy separate from the source and ownership of each rule; do not assume the right to alter policy managed elsewhere. |
| **Linux / OpenWrt** | Linux [rtnetlink](https://docs.kernel.org/networking/netlink_spec/rt_link.html), [nftables JSON](https://netfilter.org/projects/nftables/manpage.html), and where relevant [devlink](https://docs.kernel.org/networking/devlink/index.html). On OpenWrt import [UCI](https://openwrt.org/docs/guide-user/base-system/uci) / [ubus](https://openwrt.org/docs/techref/ubus) intent alongside effective kernel state. | Scope observations to the network namespace. Match kernel, platform, NIC/driver, offload, and the tool owning persistent configuration. On OpenWrt distinguish board/firmware and switch model; changing runtime state and changing the persistent source are separate operations. Linux [SocketCAN](https://docs.kernel.org/networking/can.html) is a candidate for a non-IP inventory fixture. |
| **D-Link** | Begin with authorised SNMP reads using standard MIBs plus model-specific MIBs. [DGS-1210-28P support](https://support.dlink.com/resource/products/DGS-1210-28P/) publishes separate hardware revision trees; [DGS-1210-28/ME release notes](https://support.dlink.com/resource/products/DGS-1210-28-ME/REVB/HOTFIX/DGS-1210-28_ME_REVB_RELEASE_NOTES_v7.02B056_HOTFIX.pdf) explicitly scope a UI fix to a build and hardware branch. | Qualify by product line, exact model, hardware revision and firmware. Treat CLI/API/MIB availability, readback and persistence as per-operation facts. The UI fix illustrates how to scope an issue record; it says nothing about forwarding. |
| **Other providers** | Keep boundaries open for pfSense, NETCONF/gNMI targets, cloud VPC controllers, and overlay controllers. Import each provider's own topology and policy objects through typed mappings. | Map provider resources to fabric identities without requiring physical hardware. A service's API, tenant, region, release channel, plan or enabled feature can define capability more precisely than a chassis SKU. |

Multiple providers can contribute observations about one instance: for example,
a site's controller reports intended configuration, SNMP reports operational
status, and a probe provides evidence about a particular flow. Each observation
retains its source and scope. Write authority belongs to a designated manager
for the resource and operation; adapter precedence never grants it.

## NetworkDeviceSpec

`NetworkDeviceSpec` is a network facet of [Device Specification](routing/device-database.md#2-entry-schema).
It describes a family or target profile, including software-only targets, at
the resolution needed to make a decision. Reuse the existing model and physical
port references. Keep individual serials, local exceptions and live state with
the instance rather than publishing them in a shared catalog.

| Field group | Proposed content |
|---|---|
| **Identity and applicability** | Stable spec ID and revision; classes, family and model references; match predicates for hardware revision, ASIC, firmware/build, provider/API version, enabled features and environment. Resolve applicable profiles together instead of forcing hardware, OS and controller into one inheritance tree. |
| **Interfaces and datapath** | Connector references, logical interfaces and containment; software and offloaded enforcement stages, directions and visibility; protocol profile references; shared tables or budgets. |
| **Capabilities by operation** | Inventory, configuration read, operational read, dry-run, write, verify, and recovery support separately. Include scoped maxima, units, resource sharing, transaction boundaries and persistence guarantees. Distinguish `unknown`, `unsupported`, and `conditional` from demonstrated support. |
| **Deviations** | Stable issue ID, applicability predicates, affected operation and consequence, known affected/fixed revisions if evidenced, required checks, evidence, and a tested alternative if one exists. Distinguish hard limit, intentional difference, device defect, adapter defect, and unverified report. |
| **Evidence and lifecycle** | Source references and dates, claim quality, fixture/test references and verification revision. Preserve contradictory evidence. Reevaluate affected capabilities after device firmware, API or adapter changes. |

Evaluate support against the matched catalog claims, adapter coverage, live
conditions, and required guarantees. A coarse family match can provide defaults,
but an unresolved variant cannot prove support for an operation that depends on
it. A narrower claim only supersedes a broader one where applicability and
evidence support it; unresolved conflicts remain visible. Local overrides can
block operations or add observations without publishing a new family claim.

Keep issue records declarative: a record can constrain an operation, require
verification, or refer to an adapter's named, qualified alternative. It does
not carry executable scripts or silently weaken policy. For example, if a
RouterOS plan requires switch-chip forwarding and the live offload state is
unknown, return that residual with the observation needed to proceed. If all
the user requires is functional forwarding, software forwarding might still
satisfy their separately stated performance and policy constraints.

## Ozma starting point and first acceptance slice

[`IoTNetworkManager`](../controller/iot_network.py#L784) already selects
native Linux, UniFi, MikroTik, OpenWrt and pfSense backends. The separate
[`NetworkBackend`](../controller/net_integrations/base.py#L141) contract covers
topology, VLANs, port assignment and DHCP. These are reuse candidates, not
uniform capability guarantees. For example, that contract allows an empty
topology on read failure, and compatibility methods can report success without
applying policy. A Network IR importer needs explicit coverage and observation
status; a policy adapter needs independent evidence of effect.

1. Import the same small lab topology from **Linux and RouterOS** fixtures.
   Retain source IDs and revision, and dry-run one VLAN and one isolation
   requirement with exact, unsupported and indeterminate outcomes.
2. Seed **UniFi, Windows and D-Link** read-only fixtures for exact named API,
   OS or hardware revisions. Verify that an unknown variant does not inherit a
   write guarantee. Add a non-IP selector fixture and one catalog deviation
   whose applicability changes the resulting plan or feedback requirement.
3. Qualify writes by operation and target after read-only evidence is useful.
   Require readback coverage, ownership and recovery appropriate to the
   operation. Emit a receipt naming the matched profiles and revisions, what
   actually happened, and any residual. Put stable schemas and conformance
   fixtures in the SDK once these examples justify the shared fields.
