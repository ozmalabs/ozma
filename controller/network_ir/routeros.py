"""Read-only RouterOS bridge/VLAN import and offline policy evaluation.

The importer accepts already-read RouterOS resources so fixture and live-read
provenance remain explicit. It performs no writes and makes no hardware support
claims beyond the observed fields.
"""
from __future__ import annotations

from datetime import datetime, timezone
from typing import Any

try:
    from controller.net_integrations.mikrotik import (
        REST_BASE, REST_BRIDGE, REST_BRIDGE_PORT, REST_BRIDGE_VLAN, MikroTikClient,
    )
except ModuleNotFoundError:
    # The controller runs with its own directory on sys.path (flat module names).
    from net_integrations.mikrotik import (
        REST_BASE, REST_BRIDGE, REST_BRIDGE_PORT, REST_BRIDGE_VLAN, MikroTikClient,
    )
from .model import OperationResult, analyze

# Firewall lists are read as opaque evidence; no policy is lowered from them.
_FIREWALL_READS = (("firewall_filter", f"{REST_BASE}/ip/firewall/filter"),
                   ("firewall_nat", f"{REST_BASE}/ip/firewall/nat"),
                   ("firewall_address_list", f"{REST_BASE}/ip/firewall/address-list"))
_FIREWALL_KEYS = frozenset(key for key, _ in _FIREWALL_READS)


class RouterOSProvider:
    """Bridge/VLAN subset adapter over the existing MikroTik GET transport."""

    def __init__(self, client: MikroTikClient | None = None):
        self.client = client

    async def read_raw(self) -> dict[str, Any]:
        """Read bridge and firewall lists; preserve failures instead of empty data."""
        if self.client is None:
            raise RuntimeError("RouterOS client is required for device reads")
        results: dict[str, Any] = {}
        errors: dict[str, str] = {}
        for key, path in (("bridge", REST_BRIDGE), ("bridge_ports", REST_BRIDGE_PORT),
                          ("bridge_vlans", REST_BRIDGE_VLAN),
                          *_FIREWALL_READS):
            try:
                value = await self.client._call("GET", path)
            except Exception as exc:
                errors[key] = type(exc).__name__
                continue
            if value is None:
                errors[key] = "unavailable"
            elif not isinstance(value, list):
                errors[key] = "unexpected_response"
            else:
                results[key] = value
        if errors:
            results["_read_errors"] = errors
        return results

    def import_snapshot(self, raw: Any, *, scope: str) -> dict[str, Any]:
        """Map fixture/provider resources to experimental Network IR snapshot."""
        raw = raw if isinstance(raw, dict) else {}
        errors = raw.get("_read_errors", {})
        required = ("bridge", "bridge_ports", "bridge_vlans")
        missing = [key for key in required if key not in raw]
        # Firewall reads are optional for inventory: a failed firewall read is
        # recorded in evidence but does not downgrade bridge inventory status.
        required_errors = {k: v for k, v in errors.items() if k not in _FIREWALL_KEYS}
        optional_errors = {k: v for k, v in errors.items() if k in _FIREWALL_KEYS}
        status = "unavailable" if len(missing) == len(required) else (
            "partial" if missing or required_errors else "complete")
        bridge_rows = raw.get("bridge")
        bridges = bridge_rows if isinstance(bridge_rows, list) else ([bridge_rows] if isinstance(bridge_rows, dict) else [])
        port_rows = raw.get("bridge_ports")
        port_rows = port_rows if isinstance(port_rows, list) else []
        vlan_rows = raw.get("bridge_vlans")
        vlan_rows = vlan_rows if isinstance(vlan_rows, list) else []
        interfaces = []
        for row in port_rows:
            if not isinstance(row, dict) or not row.get("interface"):
                continue
            interface = {"resource_id": f"routeros-interface:{row['interface']}",
                         "scope": scope, "name": row["interface"],
                         "routeros": dict(row)}
            if "hw_configured" in row or "hw-oper" in row or "hw_operational" in row:
                interface["offload"] = {
                    "configured": row.get("hw_configured", row.get("hw")),
                    "operational": row.get("hw_operational", row.get("hw-oper")),
                }
            interfaces.append(interface)
        extensions = [{"namespace": "mikrotik.com", "name": "raw-bridge-vlan",
                       "critical": False, "value": {"bridge": bridges,
                                                       "bridge_ports": port_rows,
                                                       "bridge_vlans": vlan_rows,
                                                       "additional": {k: v for k, v in raw.items()
                                                                      if k not in required and k != "_read_errors"}}}]
        if errors:
            extensions.append({"namespace": "mikrotik.com", "name": "read-errors",
                               "critical": False, "value": dict(errors)})
        support = {"inventory": "exact"} if status == "complete" else {}
        return {"version": "network-ir-experimental-1", "scope": scope,
                "interfaces": interfaces,
                "evidence": {"source": "mikrotik-routeros", "scope": scope,
                             "status": status,
                             "observed_at": datetime.now(timezone.utc).isoformat(),
                             "max_age_seconds": 60,
                             **({"optional_read_errors": optional_errors}
                                if optional_errors else {})},
                # VLAN membership is topology, not traffic authorization.
                # No firewall policy is inferred from bridge VLAN rows.
                "policy": {"default": "unknown", "rules": []},
                "extensions": extensions, "operation_support": support,
                "provider_observations": {"bridges": bridges,
                                          "vlan_entries": vlan_rows,
                                          "read_errors": dict(errors)}}

    def evaluate(self, snapshot: dict[str, Any], *, operation: str,
                 now: str) -> OperationResult:
        """Lower the imported fixture/read offline with the shared N1 oracle."""
        policy = snapshot.get("policy", {})
        has_policy = policy.get("default") in {"allow", "deny"} or bool(policy.get("rules"))
        if operation != "inventory" and not has_policy:
            from .model import OperationStatus, Residual
            residual = Residual(operation,
                                "RouterOS policy evidence was not observed.",
                                "Observe and qualify the relevant policy source before evaluating this operation.")
            return OperationResult(operation, OperationStatus.INDETERMINATE,
                                   (residual,))
        if operation != "inventory":
            from .model import OperationStatus, Residual
            if snapshot.get("operation_support", {}).get(operation) != "exact":
                return OperationResult(
                    operation, OperationStatus.UNSUPPORTED,
                    (Residual(operation, "RouterOS provider does not declare exact policy support.",
                              "Qualify this operation against the explicit policy source."),))
        return analyze(snapshot, now=now, operation=operation)
