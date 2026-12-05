# Network build support and evidence matrix (experimental)

This matrix reports only exercised code/fixture coverage. Fixture-backed import
is not live provider qualification, verified forwarding, or write support.

| Provider/operation | Implementation and evidence | Status | Limits / residuals |
|---|---|---|---|
| Linux rtnetlink inventory | `controller/network_ir/linux.py`; `n2-linux-cases.json`; tests: complete, empty, partial, unavailable; raw unknown fields retained. | Fixture-only import | No live collector. Inventory does not establish policy or reachability. |
| Linux nftables import | Same module; scoped success/empty/error/unavailable/mismatch fixtures; opaque rules critical. | Fixture-only import; policy indeterminate | No semantic rule translator, lowering, or apply. |
| RouterOS bridge/VLAN inventory | `controller/network_ir/routeros.py`; success/empty/partial/unavailable/unknown fixtures and sanitized read-only RB5009 observation on 2026-12-03. | Read-only inventory subset observed; adapter fixture-backed | One device/model/revision: RB5009UG+S+, RouterOS 7.18.2 stable, build 2025-03-11. No firewall-policy, forwarding, write, recovery, or broad version qualification. Inactive ports retain unknown operational offload. |
| RouterOS policy/configure operations | Inventory/VLAN facts remain separate from policy; missing policy yields indeterminate; unsupported operations explicit. | Unsupported / indeterminate | No physical-router writes authorized. |
| Controller inventory API | `/api/v1/network/inventory`, `/api/v1/network/inventory/{scope}/explain`; normal `build_app`, read-scope guard, allowlisted normalized fields; fixture startup via `OZMA_NETWORK_IR_FIXTURES`. | Read-only fixture integration | No live refresh worker/provider wiring. Failed refresh status is retained separately; last good snapshot is not overwritten. |
| Display flow / management isolation | Explain operation returns indeterminate unless explicit end-to-end evidence exists. | Indeterminate | Existing N1/N2 fixtures do not contain topology path, enforcement-point, and flow evidence needed to prove either claim. |
| N4 plan/apply boundary | `n4_fake.py`; fake-only tests, opt-in durable journal via temporary-file/atomic replace. | Fake target only | No real provider writer or N5 qualification. |

## N3 verification

- Focused network IR/API suite: 37 passed.
- Existing IoT/router/Wi-Fi/DNS/routing compatibility command: 699 passed.
- `git diff --check`: passed.
- No live writes or physical router changes.

## N3 exit assessment

**PARTIAL.** The normal controller entry point now loads Linux and RouterOS
fixtures into a read-only scoped API, redacts provider-specific/raw data, and
requires read scope when auth is enabled. Stale or critical evidence returns
indeterminate; failed refreshes do not overwrite the last good observation.
The planned display-flow and blocked-management-flow outcomes remain
indeterminate because the fixtures do not encode those end-to-end paths. SDK
extraction is deferred until the shared contract has qualified live evidence
and more than fixture-only adapter support. No write grants are exposed.
