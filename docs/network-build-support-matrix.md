# Network build support and evidence matrix (experimental)

This matrix reports only exercised code/fixture coverage. Fixture-backed import
is not live provider qualification, verified forwarding, or write support.

| Provider/operation | Implementation and evidence | Status | Limits / residuals |
|---|---|---|---|
| Linux rtnetlink inventory | `controller/network_ir/linux.py`; `n2-linux-cases.json`; tests: complete, empty, partial, unavailable; raw unknown fields retained. | Controller import fixture-backed; separate read-only collector | `linux_collector.py` was exercised separately against a Debian 12 guest (2026-12-03, see [provider testability](network-provider-testability-plan.md)); no controller live wiring. Inventory does not establish policy or reachability. |
| Linux nftables import | Same module; scoped success/empty/error/unavailable/mismatch fixtures; opaque rules critical. | Fixture-only import; policy indeterminate | No semantic rule translator, lowering, or apply. |
| RouterOS bridge/VLAN inventory | `controller/network_ir/routeros.py`; success/empty/partial/unavailable/unknown fixtures and sanitized read-only RB5009 observation on 2026-12-03. | Read-only inventory subset observed; adapter fixture-backed | One device/model/revision: RB5009UG+S+, RouterOS 7.18.2 stable, build 2025-03-11. No firewall-policy, forwarding, write, recovery, or broad version qualification. Inactive ports retain unknown operational offload. |
| RouterOS policy/configure operations | Inventory/VLAN facts remain separate from policy. RouterOS CHR 7.25.2 REST firewall reads are recorded in [provider testability](network-provider-testability-plan.md) and remain opaque. | Read subset observed; effective policy indeterminate | No native policy translation or controller writes; no physical-router policy or forwarding qualification. |
| Controller inventory API | `/api/v1/network/inventory`, `/api/v1/network/inventory/{scope}/explain`; normal `build_app`, read-scope guard, allowlisted normalized fields; fixture startup via `OZMA_NETWORK_IR_FIXTURES`. | Read-only fixture integration | No live refresh worker/provider wiring. Failed refresh status is retained separately; last good snapshot is not overwritten. |
| Display flow / management isolation | [Experimental shared vector](network-flow-fixture-encoding.md) binds authored selectors, path and policy to Linux and RouterOS fixture inventory. | Complete synthetic inference for both providers; partial or unknown when evidence is insufficient | IPv4 viewer-to-display UDP/443 permitted; IPv4 viewer-to-management denied. No native policy inference or verified forwarding. Inventory-only fixtures still yield indeterminate. |
| Linux namespace flow lab | [Readout and reproducer](network-linux-flow-lab-evidence.md), Ubuntu `6.8.0-151-generic` x86_64, observed 2026-12-08. | Measured display delivery and bounded management non-delivery for IPv4 UDP/443 | Matching nftables accept/drop counters and management receiver control. Separate from controller/SDK replay; no broader isolation or RouterOS qualification. |
| N4 plan/apply boundary | `n4_fake.py`; fake-only tests, opt-in durable journal via temporary-file/atomic replace. | Fake target only | No real provider writer or N5 qualification. |

## N3 verification

- Network IR/API and existing IoT/router/Wi-Fi/DNS/routing compatibility suites: 823 passed.
- `git diff --check`: passed.
- No live writes or physical router changes.

## N3 exit assessment

**PARTIAL.** The normal controller entry point loads both provider fixtures into
the read-only scoped API. The shared vector covers the two scoped outcomes as
synthetic inferences and exercises stale, partial, missing and unknown critical
evidence. The API redacts raw provider data and requires read scope when auth
is enabled. Failed refreshes retain the last good inventory without making a
complete flow claim. The experimental encoding is available for review. The
Linux namespace lab measures the two narrower UDP flows outside the controller.
Controller integration of qualified live evidence, RouterOS flow qualification,
stable Resource Graph bindings and SDK publication remain open. No write
grants are exposed.
