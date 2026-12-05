# Network build N0 baseline and boundaries

**Status: PARTIAL; live writes BLOCKED.** Source and regression baseline plus one authorized read-only MikroTik inventory observation. No device changes were made. The read is not forwarding, policy, write, recovery, or end-to-end flow qualification.

## Scope and evidence

Repository revision inspected: `73a1a58b306168f2dadbc50dc614490abe2d7509` (`work/network-build-n0`). Source paths below refer to this revision. The baseline tests exercise controller/routing regressions, not provider APIs or hardware. Every target-level capability, firmware behavior, persistence guarantee, and recovery path is therefore **UNVERIFIED**.

Normal compatibility command (plan's baseline):

```sh
python3 -m pytest tests/unit/controller/test_iot_network.py \
  tests/unit/controller/test_router_mode.py \
  tests/unit/controller/test_wifi_ap.py \
  tests/unit/controller/test_dns_filter.py tests/unit/test_routing \
  -q -p no:cacheprovider
```

Result in this isolated worktree: `698 passed in 3.37s`. User independently reports the same 698/698 result in primary checkout. This is not live qualification.

## Caller, startup, state, privilege boundaries

- `controller/main.py:134-146` has controller CLI flags (`--debug`, devices, bind/port, virtual-only); no IoT/router target or authorization flag was found. `controller/main.py:207-226` optionally initializes the separate `net_integrations` provider from `OZMA_NETWORK_*` config (`controller/config.py:141-145,185-189`).
- `controller/main.py:628-644` unconditionally starts `IoTNetworkManager`, `WiFiAPManager`, `DNSFilterManager`, and `RouterModeManager`; DNS filter conf dir is injected into router mode. All are passed to `build_app` at `main.py:852`.
- API call paths are in `controller/api.py`: Wi-Fi AP status/config/interface routes near 12920; DNS filter routes near 14230; IoT and router routes are registered in the same app (search `iot_` and `router_`). Existing callers should remain the compatibility surface; this phase adds none. No matching front-end code was found under `site/` by a source search; UI caller coverage is unverified.
- State paths differ: IoT `controller/iot_network.py:38` uses `controller/iot_network.json`; router `controller/router_mode.py:57` uses `controller/router_mode_state.json`; Wi-Fi AP `controller/wifi_ap.py:52` uses `controller/wifi_ap_state.json`; DNS filter defaults to `/var/lib/ozma/dns_filter_state.json` and cache under `/var/lib/ozma/dns_filter_cache` (`dns_filter.py:430-431`). Runtime-generated state is not a checked-in lab fixture.
- Privilege boundary is not explicit in source as a service capability/grant model. Native IoT backend invokes `nft` (`iot_network.py:206-306`), and router mode manages host NAT/DHCP/DNS/firewall services. These operations likely require host privileges; exact service user/capabilities and authorization boundary must be confirmed on the deployment before any write. External backend credentials are config/env sourced; no secret values recorded.

## Operation/provider matrix

“Tested revision” means source revision above, not a tested hardware/software revision. No lab revision is positively evidenced.

| Provider / operation | Code path / caller | Ownership | Read / write / verify evidence | Unavailable or partial behavior |
|---|---|---|---|---|
| Native Linux IoT VLAN and device/onboarding rules | `controller/iot_network.py:206-306,784-818`; IoT API in `api.py`; manager starts in `main.py:628-631` | Host network/kernel state; IoT JSON manager inventory/config | Writes via subprocess `nft` and compatibility methods; config save before provisioning. No universal readback/verification contract evidenced. | If nft missing, logs and skips rule application (development path); boolean compatibility result may not mean effective policy. Live behavior unverified. |
| UniFi IoT VLAN/rules | `iot_network.py:336+`; selectable by `configure_backend` | Controller/device config ownership not distinguished in adapter contract | Compatibility `HardwareBackend` operations; no exact controller/device/API revision evidence; verification unverified. | Backend/API errors may degrade to false/success-compatible responses; operation-specific semantics unverified. |
| MikroTik IoT compatibility backend | `iot_network.py:436+`; selected by `configure_backend` | RouterOS config and operational state | Compatibility methods; no named model/RouterOS version, qualified readback, or recovery evidence. | Vendor-wide claims unsupported; UNVERIFIED. |
| OpenWrt IoT compatibility backend | `iot_network.py:533+` | Router config and host/device state | Uses RPC and pushes generated nft rules; no target version or effective-state verification. | Error handling/readback/recovery unverified. |
| pfSense IoT compatibility backend | `iot_network.py:615+` | Firewall appliance configuration | Compatibility operations; exact version and verification unverified. | Unverified. |
| Narrow backend contract: topology, VLAN, port, DHCP lease/reservation | `controller/net_integrations/base.py:35-200`; optional factory in `main.py:207-226` | Provider/device config; distinct from IoT manager state | `NetworkBackend.get_topology`, `ensure_vlan`, `assign_port`, DHCP methods. Contract calls for empty snapshot on read failure; writes return `ProvisionResult`/bool. No mandatory read-after-write verification. | Failure-to-empty topology can mask unavailable as empty; must report as partial/unavailable in any future adapter integration. |
| Narrow MikroTik REST/API adapter | `controller/net_integrations/mikrotik.py` (`_RestTransport` around lines 90-123; API fallback thereafter), factory/config above | RouterOS device; credentials held in controller config | REST supports GET/POST/PUT/PATCH/DELETE over `http://` base URL in visible code; non-2xx/exception returns `None`; API v6 fallback uses librouteros. Read/write paths exist, but device/version qualification and readback semantics unverified. | `None` can collapse errors; fallback behavior/version compatibility unverified. Transport security/auth suitability must be assessed before lab use. |
| Router mode: NAT, DHCP, DNS, IoT nftables | `controller/router_mode.py:220+`; starts unconditionally `main.py:641-644`; API `api.py` router routes | Host interfaces/kernel rules and dnsmasq configuration; router JSON manager config | Generates dnsmasq config and manages host services/firewall. No provider readback/verified reachability contract. | Host tool/service absence and privilege behavior need target inspection; not qualified. |
| Wi-Fi AP config/status/interface probe | `controller/wifi_ap.py`; API `api.py:12920-12947`; starts `main.py:633-635` | Host wireless interface and hostapd config; JSON state | Reads config/status/probe and exposes set-config; effective AP verification unverified. | Hardware/driver/hostapd absence and partial probe behavior not qualified. |
| DNS filtering/blocklists | `controller/dns_filter.py`; API `api.py:14230-14440`; starts `main.py:637-639`, conf-dir passed to router | DNS filter JSON/cache plus generated dnsmasq snippets; router's dnsmasq consumes snippets | Read/write config/source/allow/block lists; updates external sources; check API is manager-level, not observed DNS traffic verification. | Fetch/update and dnsmasq activation failures may leave stale state; effective forwarding/block behavior unverified. |
| DHCP | Router mode dnsmasq and narrow provider lease/reservation methods | May be host dnsmasq, provider appliance, or both; ownership not unified | Existing settings/API exist in separate paths; no single authoritative state or end-to-end lease verification contract evidenced. | Ownership conflict/partial state possible; target-specific attribution required. |
| Graph discovery/routing | `controller/api.py:3426-3492` graph reads; routing explain/feasibility/evaluate near 3551-3673; graph model/engine in `controller/routing/` | Ozma in-memory graph and discovery sources; not device config owner | Graph/device/link snapshot and route recommendation/evaluation are available; no graph operation itself authorizes network writes. No imported provider facts path evidenced. | Snapshot/recommendation is not measured forwarding; stale/missing evidence semantics require operator/device observations. |

The two backend contracts overlap in IoT/VLAN and MikroTik support but are not interchangeable: broad IoT `HardwareBackend` compatibility methods may report booleans/success without policy application; narrow `NetworkBackend` provides topology/result structs but explicitly permits empty snapshots on errors. Qualify each operation individually; do not infer vendor-wide support.

## Fixtures, provenance, redistribution

Reproducible source regression fixture command is the baseline command above. Existing provider tests are discoverable with:

```sh
rg -n 'MikroTik|mikrotik|NetworkBackend|IoTNetworkManager|RouterModeManager' tests
```

No sanitized provider export, named-version device snapshot, or lab capture was identified as N0 evidence. Do not vendor provider exports/catalog data until its origin, exact source/version, sanitization, license, redistribution permission, and secrets/PII review are documented. Repository source is AGPL-3.0-only with OzmaPluginException headers in relevant controller files; this does not grant redistribution rights to vendor exports, MIBs, or documentation.

## Exit criteria and operator input

- **Normal compatibility checks: PASS** for the source-level regression command (698/698 here and independently reported in primary checkout).
- **Source/fixture boundary: PASS**; no deployment changes or credentials used.
- **Two concrete lab targets and versions: BLOCKED / not evidenced.** Do not infer a MikroTik model or RouterOS version from comments/constants. Operator must provide (1) exact Linux target identity, distribution/kernel version, interface ownership and Ozma-owned resource boundary; and (2) exact MikroTik model/revision, RouterOS version, API transport/version, and resource scope. Confirm whether both targets are actually available and authorized for read-only qualification.
- **Owned lab change boundary: BLOCKED / operator input required.** Identify named owner, isolated lab/VLAN/interface/port/subnet resources, allowed operations, out-of-band recovery path, maintenance window, and explicit authorization. No live writes are in N0 regardless.
- **Privilege/equipment: BLOCKED / operator input required.** Provide controller service account/capabilities and host service ownership for nftables, dnsmasq, hostapd; confirm lab connectivity and hardware. Provide least-privilege read-only provider credentials via approved secret channel only (not in this document).
- **Normal UI callers: PARTIAL.** API entry points located; no UI caller found by source search. Provide intended UI repository/path or confirm controller API is the only supported current caller.

## Authorized read-only RouterOS observation (2026-12-03)

The operator authorized use of `MIKROTIK_PASSWORD` from `/home/matt/code/setup/config/local.env`
for read-only SSH inventory commands. The secret was supplied only through the
process environment and is not recorded here. The device reported MikroTik
RB5009UG+S+, RouterOS 7.18.2 stable, build 2025-03-11, arm64. Read-only commands
queried identity/resources and `/interface bridge`, `/interface bridge port`,
and `/interface bridge vlan` inventory. No configuration commands were run.

The sanitized transcription and provenance are in
`controller/network_ir/fixtures/routeros-live-rb5009-2026-12-03.json` and are
covered by `test_sanitized_live_rb5009_observation_imports_without_inference`.
The importer produced complete inventory evidence for the queried subset,
retained configured `hw=yes` separately from operational status, left
operational offload unknown on inactive ports, and left policy default unknown.
This is a synthetic transcription of a live read, not the raw device response;
it does not establish full-snapshot completeness, policy semantics, reachability,
or forwarding behavior. N0 remains partial until the exact Linux target and
authorized resource/change boundary are supplied; all live writes remain
blocked.

## Authorized disposable Linux VM boundary (2026-12-03)

The operator clarified that the writable test target may be a general Linux/BSD
VM (it need not run RouterOS) and approved libvirt's existing `default` NAT
network (`192.168.122.0/24`, outbound NAT, no direct inbound LAN attachment).
A new Debian 12 cloud VM, `ozma-network-test-linux`, was created with a separate
qcow2 overlay over the cached Debian cloud image. No existing VM, host bridge,
or libvirt network was repurposed. The VM is currently stuck in libvirt's
`in shutdown` state although no matching QEMU process was found; monitor queries
return EOF. No force-stop, undefine, or disk modification was performed. The
owner/libvirt administrator must inspect its QEMU log/runtime state before
recovery or further VM work. The overlay and cloud-init ISO remain preserved.

The planned Linux observation test needs no guest writes: collect
`ip -j -details link show`, `ip -j address show`, `ip -j -details route show
table all`, and `sudo nft -j list ruleset` inside the isolated guest, then feed
sanitized output to the fixture importer. The current N2-L adapter remains
fixture-only; this guest check would validate observation inputs, not provider
collection support or policy lowering. No VM observation has yet been collected.

N0 is not complete against its named-target exit demand until operator supplies the above facts. No live provider or end-to-end behavior is claimed.

## Later phase status (2026-12-03)

- **N1 — PASS:** experimental shared model, validators, and golden fixtures are
  implemented. Focused network IR tests pass.
- **N2-L / N2-M — PARTIAL:** Linux and RouterOS importers are fixture-backed;
  RouterOS also consumed the sanitized read-only RB5009 inventory transcription.
  Linux has no live collector. Neither adapter claims policy writes or end-to-end
  forwarding qualification.
- **N3 — PARTIAL:** read-only `/api/v1/network/inventory` and
  `/api/v1/network/inventory/{scope}/explain` routes load fixture snapshots via
  `OZMA_NETWORK_IR_FIXTURES`, enforce read scope when auth is enabled, expose
  allowlisted fields, retain last-good snapshots on refresh failure, and report
  critical/stale/missing evidence indeterminate. Display and management flow
  outcomes remain indeterminate because current observations do not describe
  end-to-end topology/enforcement evidence. Independent review found no
  confirmed issue in reviewed auth/freshness/redaction paths; fixture mode and
  broader import edge cases were not fully reviewed.
- **N4 — PARTIAL:** fake-only plan/approve/apply and scenario tests are present.
  The fake journal can persist to a test-selected file using atomic replace;
  no live provider writer exists.
- **N5 — BLOCKED:** physical RB5009 is read-only. User authorized test-VM writes
  and approved libvirt default NAT, but the disposable Debian VM is in stale
  libvirt `in shutdown` state with no QEMU process. No VM qualification has
  occurred. N5 may qualify one bounded Linux operation on a usable VM only;
  that would not qualify RouterOS writes on the physical router.
- **N6 — PARTIAL:** fixture assertions ensure RouterOS unknown variants remain
  opaque and inventory evidence does not imply write support. No new live
  capability or exact revision claim is made.

Combined verification on `integration/network-build-reviewed`: 41 network
IR/N3/N4 tests passed; the compatibility baseline passed 699 tests;
`git diff --check` passed. This branch remains isolated from moving upstream
because current-origin merge conflicts in unrelated Rust code were encountered.
It has not been merged to or pushed to `main`.
