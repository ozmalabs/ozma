# Network provider testability and support expansion plan

**Status:** execution backlog. Provider support is stated per operation and
evidence level; a fixture import is not live support, and a successful command
is not verified forwarding. Live MikroTik hardware remains read-only. Writes
are permitted only on operator-authorized disposable VMs/lab resources.

## Test levels

1. **Schema/fixture:** deterministic sanitized success, empty, partial,
   unavailable, unknown-field and wrong-scope cases.
2. **Local integration:** run provider read commands against an isolated guest
   or namespace. Capture sanitized output and feed the importer. Writes, if
   needed, are confined to disposable test resources and have before/after,
   management-path and rollback assertions.
3. **Named hardware/API read:** read-only inventory with exact model, firmware,
   API version, resource scope and observation date.
4. **Operation qualification:** one explicitly authorized write operation at
   a time, followed by independent readback, traffic verification, recovery and
   drift check. Never infer one operation from another.

## Current matrix and TODOs

| System / exact target | Inventory/read tests | Policy/lowering tests | Write/recovery tests | Current status / TODO |
|---|---|---|---|---|
| **Linux guest — Debian 12, libvirt default NAT, observation 2026-12-03** | One live guest read via `ip -j` and `nft -j`, transcribed and sanitized into a checked-in fixture; importer test covers 2 interfaces and one included route. This is schema/fixture evidence, not a live collector. | nftables data remains opaque; default policy unknown, lowering unsupported, analysis indeterminate. | Namespace/veth and temporary nft table were created inside the disposable guest. SSH cleanup timed out and the explicit cleanup was never confirmed. The VM was gracefully shut down and its overlay preserved. After a later reboot, SSH worked again and the guest showed no nft tables, no network namespaces and no `veth-host`. These objects are runtime-only, so the reboot alone would remove them. A re-run in the same boot then created the namespace, veth pair and `inet ozma_nettest` table, and explicit cleanup removed all three. `veth-host` was still present right after `ip netns delete`, so cleanup must delete it explicitly rather than rely on the namespace removal. After cleanup the guest listed no nft tables, no namespaces and only `lo`/`enp1s0`. Explicit cleanup is **verified**. | N2-L adapter remains fixture-only. `ozma-network-test-linux2` (`192.168.122.147`, approved NAT) is shut off between test sessions and reusable. Guest cloud-init hostname is stale (`ozma-network-test-linux`) but domain is `ozma-network-test-linux2`. TODO: the cause of the earlier mid-session SSH timeout is unknown; it did not recur. |
| **MikroTik RB5009UG+S+, RouterOS 7.18.2 stable, build 2025-03-11, observed 2026-12-03** | Read-only SSH bridge/port/VLAN inventory. Sanitized transcription test; configured `hw=yes` distinct from operational `H`/inactive state. | **TODO:** authorized read-only firewall/filter/NAT export and named semantics fixture. Do not test mutations on physical device. | **NOT AUTHORIZED on hardware.** | One inventory subset only; no full snapshot, forwarding, policy, or broad RouterOS-version claim. TODO: improve structured API import and add fixture cases for versions/boards. |
| **RouterOS CHR 7.25.2 stable (x86_64, free tier), libvirt default NAT, observed 2026-12-03** | Two REST GET reads via `RouterOSProvider.read_raw` (bridge, bridge port, bridge VLAN), sanitized into a checked-in fixture: factory-empty and one test bridge with a VLAN 999 port. Importer tests cover `complete` status, interface counts, string-valued REST fields kept as observed, and no invented offload state. This is schema/fixture evidence, not a live collector. | Policy remains `unknown`; `allow-traffic` is indeterminate. Firewall filter/NAT/mangle were read with manual curl GETs (not `read_raw`): all empty on factory CHR, and one guest-only drop rule (`comment=ozma-nettest`) was added, read back and deleted (HTTP 204, list empty afterwards). The fixture keeps these under `firewall_observation`; the importer preserves them as opaque extension data and policy stays `unknown`. **TODO:** add firewall reads to the provider and a named-semantics lowering with rule order/chain/action. | Guest-only bridge, VLAN interface, bridge port and bridge VLAN row (all `comment=ozma-nettest`) created over REST, read back through the provider, then deleted in reverse order (HTTP 204 each); removal **verified** by empty lists. | Image from download.mikrotik.com (no official checksum published; local SHA-256 recorded in the session report). `ozma-network-test-chr` shut off, autostart disabled, reusable. Does not qualify hardware offload, forwarding, persistence or any physical RouterOS board. REST error paths are covered by mocked-transport tests (HTTP 401/404/500 and timeout give `partial` or `unavailable`; a non-list body is recorded as `unexpected_response`). These are not CHR observations, and HTTP status/timeout causes are not distinguished. TODO: a v6/API-transport case if a v6 image is approved. |
| **FreeBSD/pfSense/OPNsense** | **TODO:** capture read-only interface/route/pf or API data from exact release. | TODO: pf rule order/state/NAT semantics and opaque extensions. | TODO: one disposable nested-VM operation only. | Not tested. |
| **OpenWrt** | **TODO:** UCI/ubus intent plus kernel state on named board/release; distinguish runtime from persistent config. | TODO: firewall4/nftables lowering and unknown chain/order residuals. | TODO: isolated disposable image, UCI rollback and reboot persistence. | Existing compatibility code is not qualification. |
| **Windows host** | **TODO:** fixed-build NetAdapter/NetTCPIP/NetSecurity export fixture; separate Hyper-V identities. | TODO: active firewall policy ownership and profile semantics. | TODO: disposable Windows VM only, policy readback and recovery. | Not tested. |
| **UniFi** | **TODO:** named controller/API and gateway/device/firmware fixture; intent vs effective provisioning. | TODO: documented policy semantics, unknown API operations remain unavailable. | TODO: no live write until separately authorized lab. | Not tested. |
| **D-Link SNMP** | **TODO:** exact model/hardware revision and sanitized IF-MIB/Q-BRIDGE-MIB fixture. | TODO: unknown MIB objects preserved; do not inherit capability across revisions. | TODO: write operations only with model-specific authorization; initially inventory-only. | Not tested. |
| **Resource Graph** | Current graph remains separate from Network IR observations. | **TODO:** stable resource reference mapping and snapshot-generation/freshness behavior. | Never route recommendation directly to a device write. | N3 API is read-only fixture surface; end-to-end path evidence TODO. |

## Immediate execution order

1. Already captured one sanitized Debian 12 output transcription and added an
   importer test. TODO: cover empty/error outputs and repeat capture after
   supported guest access/cleanup is restored; keep raw guest identifiers out
   of git.
2. Add a separate Linux live collector behind an explicit read-only interface;
   test in unprivileged namespace where possible. Do not fold collection into
   the pure importer.
3. Add guest-only write tests for exactly one owned nftables operation, with
   isolated namespace, management-path assertion, independent readback, and
   cleanup. If the guest cannot demonstrate recovery, keep dry-run only.
4. CHR 7.25.2 REST inventory fixture and a verified guest-only write/removal
   check are done, as are mocked REST error-path tests. A manual CHR firewall
   read (empty and one guest-only rule) is recorded as opaque fixture data.
   TODO: add firewall reads to `RouterOSProvider` and policy lowering before
   expanding RouterOS API fields; keep the RB5009 read-only.
5. Create provider fixtures for pfSense/FreeBSD, OpenWrt, Windows, UniFi and
   D-Link one at a time. Record exact versions or mark unknown applicability.
6. Only after two provider mappings agree on vocabulary and tests, review SDK
   extraction and stable schema versioning.

## Safety and evidence rules

- The physical RB5009 is read-only. Never use `ensure_vlan`, `assign_port`,
  firewall writes, or RouterOS import/update commands against it.
- VM writes require the VM to be identified and attached only to the approved
  libvirt NAT or a stricter isolated network. Never bridge to the physical LAN
  for mutation tests.
- Before every write test record current test-VM state; after the test verify
  intended and unintended flows, readback, management access, and cleanup.
- Any missing version, operation semantics, scope, policy order, or recovery
  evidence produces `partial`, `unsupported`, or `indeterminate`, not a guessed
  success. Put untestable rows in the TODO column rather than claiming support.
