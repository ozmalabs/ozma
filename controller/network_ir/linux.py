"""Offline Linux rtnetlink/nftables fixture adapters.

Accepts already-collected JSON-shaped data only; deliberately performs no host
commands and exposes no mutation operation.
"""
from __future__ import annotations

from copy import deepcopy
from typing import Any


def import_rtnetlink(raw: dict[str, Any] | None, *, scope: str,
                     observed_at: str, max_age_seconds: int = 60) -> dict[str, Any]:
    """Map supplied link/address/route observations without discarding raw fields."""
    source = deepcopy(raw) if isinstance(raw, dict) else None
    sections = source if source is not None else {}
    required = ("links", "addresses", "routes")
    present = [key for key in required if isinstance(sections.get(key), list)]
    if source is None:
        status, errors = "unavailable", ["rtnetlink observation unavailable"]
    else:
        errors = [f"{key} observation unavailable" for key in required if key not in present]
        status = "complete" if not errors else "partial"

    links = sections.get("links", []) if isinstance(sections.get("links"), list) else []
    addresses = sections.get("addresses", []) if isinstance(sections.get("addresses"), list) else []
    routes = sections.get("routes", []) if isinstance(sections.get("routes"), list) else []
    interfaces = []
    for link in links:
        if not isinstance(link, dict) or not link.get("ifindex"):
            errors.append("link with missing ifindex cannot be normalized")
            status = "partial"
            continue
        idx = str(link["ifindex"])
        interfaces.append({
            "resource_id": f"linux:ifindex:{idx}", "scope": scope,
            "name": link.get("ifname", ""),
            "raw": {"link": deepcopy(link), "addresses": [deepcopy(a) for a in addresses
                    if isinstance(a, dict) and a.get("ifindex") == link["ifindex"]]},
        })
    snapshot = {
        "version": "network-ir-experimental-1", "scope": scope,
        "interfaces": interfaces,
        "evidence": {"source": "linux:rtnetlink-fixture", "scope": scope,
                     "status": status, "observed_at": observed_at,
                     "max_age_seconds": max_age_seconds,
                     "errors": errors, "raw": source},
        # rtnetlink observes topology, not firewall policy.
        "policy": {"default": "unknown", "rules": []},
        "routes": deepcopy(routes),
        "operation_support": {"inventory": "exact"} if status == "complete" else {},
    }
    return snapshot


def import_nftables(raw: dict[str, Any] | None, *, scope: str,
                    observed_at: str, max_age_seconds: int = 60) -> dict[str, Any]:
    """Import scoped nft JSON as opaque evidence; no unsafe rule translation."""
    scoped = isinstance(raw, dict) and raw.get("scope") == scope
    available = scoped and isinstance(raw.get("nftables"), list)
    status = ("partial" if available and raw.get("error") else
              "complete" if available else ("partial" if raw is not None else "unavailable"))
    error = (["nftables scope missing or mismatch"] if isinstance(raw, dict) and raw.get("scope") != scope else
             [str(raw["error"])] if available and raw.get("error") else
             [] if available else ["nftables ruleset unavailable or malformed"])
    return {
        "version": "network-ir-experimental-1", "scope": scope, "interfaces": [],
        "evidence": {"source": "linux:nftables-fixture", "scope": scope,
                     "status": status, "observed_at": observed_at,
                     "max_age_seconds": max_age_seconds, "errors": error,
                     "raw": deepcopy(raw)},
        # Raw nft rules remain opaque; even their default verdict is not
        # normalized into this policy model.
        "policy": {"default": "unknown", "rules": []},
        "extensions": [{"namespace": "linux:nftables", "name": "raw-ruleset",
                        "critical": True, "value": deepcopy(raw)}] if available else [],
        "operation_support": {},
    }


def lower_nftables(snapshot: dict[str, Any]) -> dict[str, Any]:
    """Offline lowering result: report exact only for explicitly supported IR.

    This initial adapter does not translate rules: opaque imported nft syntax,
    stateful expressions, sets/maps and hook semantics are explicitly residual.
    """
    return {"status": "unsupported", "ruleset": None,
            "residuals": ["Linux nftables lowering is not implemented; no rules emitted."],
            "source_scope": snapshot.get("scope"),
            "raw_preserved": snapshot.get("evidence", {}).get("raw")}


def supported_operations() -> dict[str, str]:
    return {"observe-rtnetlink": "fixture-only", "import-nftables": "fixture-only",
            "lower-nftables": "unsupported", "apply-nftables": "unsupported",
            "configure-link": "unsupported", "configure-bridge": "unsupported",
            "configure-vlan": "unsupported", "configure-route": "unsupported"}
