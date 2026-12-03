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
| **Linux guest — Debian 12, libvirt default NAT, observation 2026-12-03** | One live guest read via `ip -j` and `nft -j`, transcribed and sanitized into a checked-in fixture; importer test covers 2 interfaces and one included route. This is schema/fixture evidence, not a live collector. | nftables data remains opaque; default policy unknown, lowering unsupported, analysis indeterminate. | Namespace/veth and temporary nft table were created inside the disposable guest. SSH cleanup timed out and the explicit cleanup was never confirmed. The VM was gracefully shut down and its overlay preserved. After a later reboot, SSH worked again and the guest showed no nft tables, no network namespaces and no `veth-host`. These objects are runtime-only, so the reboot alone would remove them. A re-run in the same boot then created the namespace, veth pair and `inet ozma_nettest` table, and explicit cleanup removed all three. One run reported `veth-host` still present right after `ip netns delete`; no later run re-tested that, so cleanup deletes it explicitly regardless. A later run created an `inet ozma_nettest` table with an input chain and one rule inside the guest, read it back through the new collector as `complete`, then removed the table, namespace and `veth-host` explicitly with no reboot (uptime unchanged). After cleanup the guest listed no nft tables, no namespaces and only `lo`/`enp1s0`. Explicit cleanup is **verified**. | N2-L adapter remains fixture-only. A read-only collector (`controller/network_ir/linux_collector.py`) runs four fixed `ip -j` / `nft -j` argv lists through an injected runner. It is tested with a fake runner and a sanitized empty/error fixture, and ran once against this guest over SSH. It is not wired into any controller path; lowering and apply stay unsupported. The empty/error fixture is partly synthetic: three real failures are transcribed and two cases combine them (stated in its provenance). `ozma-network-test-linux2` (`192.168.122.147`, approved NAT) is shut off between test sessions and reusable. Guest cloud-init hostname is stale (`ozma-network-test-linux`) but domain is `ozma-network-test-linux2`. TODO: the cause of the earlier mid-session SSH timeout is unknown; it did not recur. TODO: no repo-level live-test harness; the write test ran as an out-of-tree script. |
| **MikroTik RB5009UG+S+, RouterOS 7.18.2 stable, build 2025-03-11, observed 2026-12-03** | Read-only SSH bridge/port/VLAN inventory. Sanitized transcription test; configured `hw=yes` distinct from operational `H`/inactive state. | **TODO:** authorized read-only firewall/filter/NAT export and named semantics fixture. Do not test mutations on physical device. | **NOT AUTHORIZED on hardware.** | One inventory subset only; no full snapshot, forwarding, policy, or broad RouterOS-version claim. TODO: improve structured API import and add fixture cases for versions/boards. |
| **RouterOS CHR 7.25.2 stable (x86_64, free tier), libvirt default NAT, observed 2026-12-03** | Two REST GET reads via `RouterOSProvider.read_raw` (bridge, bridge port, bridge VLAN), sanitized into a checked-in fixture: factory-empty and one test bridge with a VLAN 999 port. Importer tests cover `complete` status, interface counts, string-valued REST fields kept as observed, and no invented offload state. This is schema/fixture evidence, not a live collector. | Policy remains `unknown`; `allow-traffic` is indeterminate. Firewall filter/NAT/mangle were read with manual curl GETs (not `read_raw`): all empty on factory CHR, and one guest-only drop rule (`comment=ozma-nettest`) was added, read back and deleted (HTTP 204, list empty afterwards). The fixture keeps these under `firewall_observation`; the importer preserves them as opaque extension data and policy stays `unknown`. `RouterOSProvider.read_raw` now also GETs the filter, NAT and address-list tables. It ran live against this CHR three times with no reboot: factory (all empty), with one guest-only filter rule and one address-list entry (both `comment=ozma-nettest`), and after removal (all empty again). The three results are checked in as sanitized cases (`provider_firewall_observation`). Firewall reads are optional for inventory: a failed firewall read is recorded in `evidence.optional_read_errors` and does not downgrade a complete bridge inventory, while a failed bridge, port or VLAN read still gives `partial`. The delete calls' HTTP status was not captured because the provider transport returns `{}` for any empty 2xx body; the empty third read is the evidence. **TODO:** a named-semantics lowering with rule order/chain/action. | Guest-only bridge, VLAN interface, bridge port and bridge VLAN row (all `comment=ozma-nettest`) created over REST, read back through the provider, then deleted in reverse order (HTTP 204 each); removal **verified** by empty lists. | Image from download.mikrotik.com (no official checksum published; local SHA-256 recorded in the session report). `ozma-network-test-chr` shut off, autostart disabled, reusable. Does not qualify hardware offload, forwarding, persistence or any physical RouterOS board. REST error paths are covered by mocked-transport tests (HTTP 401/404/500 and timeout give `partial` or `unavailable`; a non-list body is recorded as `unexpected_response`). These are not CHR observations, and HTTP status/timeout causes are not distinguished. TODO: a v6/API-transport case if a v6 image is approved. |
| **FreeBSD 15.1-RELEASE-p8 amd64 stock cloud-init image (QEMU guest), libvirt default NAT, observed 2026-12-03** | `ifconfig -a`, `netstat -rn`, `sysctl net.inet.ip.forwarding` and `pfctl` output, hand-transcribed and sanitized into a checked-in fixture. FreeBSD has no `ip -j`, and no parser exists for its text output, so the Linux importers report `unavailable`. The pf rule text is stored as opaque strings. This is schema/fixture evidence, not a live collector. | Policy stays `unknown`. No pf adapter exists; rule order, `quick`, anchors, state and NAT/rdr semantics are unmapped. | Guest-only: loaded the `pf` module, loaded a 3-line ruleset (`pass quick` for ssh, an `anchor "ozma-nettest"`, `pass all`), enabled pf, loaded one `block drop` rule in the anchor, and read both back with `pfctl -sr` and `pfctl -a ozma-nettest -sr`. SSH stayed up throughout, because the ssh pass rule precedes the anchor. Then flushed the anchor, disabled pf, unloaded the module and removed the temp file. Afterwards `/dev/pf` was gone, `pf_enable` was `NO` and forwarding was `0`. No reboot. | Image from download.freebsd.org, SHA-256 verified against the published `CHECKSUM.SHA256`. `ozma-network-test-freebsd` is shut off, autostart disabled, reusable. This is stock FreeBSD, not pfSense or OPNsense (they need their own images and config.xml/API evidence). Does not qualify NAT/rdr, forwarding, `pf.conf` persistence, a reboot, or an anchor-order failure mode. TODO: a pf adapter, and a pfSense/OPNsense image if approved. |
| **OpenWrt 25.12.6 x86/64 generic ext4 (QEMU guest), libvirt default NAT, observed 2026-12-03** | `ubus`, `uci export` and `nft -j list ruleset` read over SSH and sanitized into a checked-in fixture. BusyBox `ip` in this release has no `-j`, so there is no rtnetlink JSON; the importer test treats it as `unavailable`. The fw4 nft ruleset imports through the Linux nftables adapter as opaque evidence. UCI (persistent config) and ubus (runtime) data stay opaque observations. This is schema/fixture evidence, not a live collector. | Policy stays `unknown`; `isolate` analysis is `indeterminate`; lowering unsupported. nft input policy `drop` and UCI `input REJECT` are observed, not mapped into the IR. No OpenWrt adapter exists. | Guest-only: one UCI firewall rule (`name=ozma-nettest`) was added, committed and applied with `fw4 reload`. It showed in UCI, in `/etc/config/firewall` and in the nft ruleset, then was deleted and reloaded. Afterwards `uci export firewall` was identical to the pre-test export and SSH stayed up throughout. The change persists on disk once committed, so it was not runtime-only. The `/etc/config/firewall` checksum differs from before although the exported config is identical, and the packet/byte counters on two `accept lan` rules differ (cause not investigated; `fw4 reload` recreates the rules); the post-removal nft ruleset otherwise matches ignoring handles. No reboot. | Image `openwrt-25.12.6-x86-64-generic-ext4-combined.img.gz` verified against the release `sha256sums`. `ozma-network-test-openwrt` is shut off, autostart disabled, reusable; its root password is only in `/tmp/opencode`. Does not qualify forwarding, a real board, reboot persistence or a different release. An offline adapter (`controller/network_ir/openwrt.py`) parses `uci export` text and combines UCI (persistent) with ubus and nft (runtime) into one snapshot, keeping them in separate keys. Firewall data stays in opaque extensions, policy stays `unknown`, and apply and lowering are unsupported. Tested against this fixture and synthetic parser cases only. TODO: fw4 chain-order and zone semantics, UCI features beyond option/list, `ip-full` or rtnetlink-based collection, and a live collector. |
| **Windows host** | **TODO:** fixed-build NetAdapter/NetTCPIP/NetSecurity export fixture; separate Hyper-V identities. | TODO: active firewall policy ownership and profile semantics. | TODO: disposable Windows VM only, policy readback and recovery. | Not tested. |
| **UniFi** | **TODO:** named controller/API and gateway/device/firmware fixture; intent vs effective provisioning. | TODO: documented policy semantics, unknown API operations remain unavailable. | TODO: no live write until separately authorized lab. | Not tested. |
| **D-Link SNMP** | **TODO:** exact model/hardware revision and sanitized IF-MIB/Q-BRIDGE-MIB fixture. | TODO: unknown MIB objects preserved; do not inherit capability across revisions. | TODO: write operations only with model-specific authorization; initially inventory-only. | Not tested. |
| **Resource Graph** | Current graph remains separate from Network IR observations. | **TODO:** stable resource reference mapping and snapshot-generation/freshness behavior. | Never route recommendation directly to a device write. | N3 API is read-only fixture surface; end-to-end path evidence TODO. |

## Immediate execution order

1. One sanitized Debian 12 output transcription and an empty/error fixture
   with importer tests are done. TODO: repeat capture on other distributions;
   keep raw guest identifiers out of git.
2. A separate read-only Linux collector exists with fake-runner tests and one
   live run over SSH. TODO: wire it behind an explicit controller interface
   and test in an unprivileged namespace where possible.
3. One guest-only nftables write (table, chain, one rule) was created, read
   back through the collector and removed without a reboot. It ran as an
   out-of-tree script. TODO: management-path assertion inside a repo-level
   harness, and a test of recovery from a failed apply. Lowering and apply
   remain unsupported.
4. CHR 7.25.2 REST inventory fixture, a verified guest-only write/removal
   check, mocked REST error-path tests, and live provider reads of the
   firewall filter, NAT and address-list tables are done (rules kept as
   opaque data; policy stays `unknown`). TODO: named-semantics lowering (rule
   order, chain, action) before expanding RouterOS API fields; keep the
   RB5009 read-only.
5. An OpenWrt 25.12.6 x86/64 fixture and an offline adapter with parser and
   importer tests are done. A stock FreeBSD 15.1 pf fixture is done (not pfSense/OPNsense). Create
   provider fixtures for pfSense/OPNsense, Windows, UniFi and D-Link one at a
   time. Record exact versions or mark unknown applicability.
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
