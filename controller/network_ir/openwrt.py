"""Offline OpenWrt fixture adapter.

Accepts already-collected `uci export`, `ubus` and `nft -j` data only; performs
no host commands and exposes no mutation operation. UCI (persistent config) and
ubus/nft (runtime state) stay in separate, labeled evidence and are never merged.
"""
from __future__ import annotations

import shlex
from copy import deepcopy
from typing import Any

from .linux import import_nftables


def parse_uci_export(text: str | None) -> tuple[list[dict[str, Any]], list[str]]:
    """Parse `uci export` text into ordered sections; unparsable lines are reported."""
    sections: list[dict[str, Any]] = []
    errors: list[str] = []
    for number, line in enumerate((text or "").splitlines(), 1):
        stripped = line.strip()
        if not stripped or stripped.startswith("#"):
            continue
        try:
            words = shlex.split(stripped, comments=False, posix=True)
        except ValueError as exc:
            errors.append(f"line {number}: {exc}")
            continue
        keyword = words[0]
        if keyword == "package":
            continue
        if keyword == "config" and len(words) in (2, 3):
            sections.append({"type": words[1], "name": words[2] if len(words) == 3 else None,
                             "options": {}, "lists": {}})
        elif keyword in ("option", "list") and len(words) == 3 and sections:
            current = sections[-1]
            if keyword == "option":
                current["options"][words[1]] = words[2]
            else:
                current["lists"].setdefault(words[1], []).append(words[2])
        else:
            errors.append(f"line {number}: unrecognised UCI statement")
    return sections, errors


def import_openwrt(observations: dict[str, Any] | None, *, scope: str, observed_at: str,
                   max_age_seconds: int = 60) -> dict[str, Any]:
    """Map supplied UCI/ubus/nft observations without interpreting firewall semantics."""
    source = deepcopy(observations) if isinstance(observations, dict) and observations else None
    errors: list[str] = []
    if source is None:
        status = "unavailable"
        errors.append("openwrt observation unavailable")
        network, firewall, ubus, nft = [], [], [], None
    else:
        network, net_errors = parse_uci_export(source.get("uci_network"))
        firewall, fw_errors = parse_uci_export(source.get("uci_firewall"))
        errors += [f"uci network {e}" for e in net_errors] + [f"uci firewall {e}" for e in fw_errors]
        if not network:
            errors.append("uci network observation unavailable")
        if not firewall:
            errors.append("uci firewall observation unavailable")
        ubus = source.get("ubus_network_interface")
        if not isinstance(ubus, list):
            errors.append("ubus network interface observation unavailable")
            ubus = []
        nft = import_nftables(source.get("nftables"), scope=scope, observed_at=observed_at,
                              max_age_seconds=max_age_seconds)
        if nft["evidence"]["status"] != "complete":
            errors += [f"nftables {e}" for e in nft["evidence"]["errors"]]
        status = "complete" if not errors else "partial"

    runtime = {item.get("interface"): item for item in ubus if isinstance(item, dict)}
    interfaces = []
    for section in network:
        if section["type"] != "interface" or not section["name"]:
            continue
        raw = {"uci": deepcopy(section)}
        if section["name"] in runtime:
            raw["ubus"] = deepcopy(runtime[section["name"]])
        interfaces.append({"resource_id": f"openwrt:uci:interface:{section['name']}", "scope": scope,
                           "name": section["name"], "source": "uci", "raw": raw})

    extensions = [{"namespace": "openwrt:uci-firewall", "name": "sections", "critical": True,
                   "value": deepcopy(firewall)}] if firewall else []
    if nft is not None:
        extensions += deepcopy(nft["extensions"])
    return {
        "version": "network-ir-experimental-1", "scope": scope, "interfaces": interfaces,
        "evidence": {"source": "openwrt:fixture", "scope": scope, "status": status,
                     "observed_at": observed_at, "max_age_seconds": max_age_seconds,
                     "errors": errors, "raw": source},
        # UCI and fw4 firewall semantics are not normalized into this policy model.
        "policy": {"default": "unknown", "rules": []},
        "persistent": {"uci_network": network, "uci_firewall": firewall},
        "runtime": {"ubus_network_interface": deepcopy(ubus),
                    "nftables": nft["evidence"]["raw"] if nft else None},
        "extensions": extensions,
        "operation_support": {},
    }


def supported_operations() -> dict[str, str]:
    return {"import-uci": "fixture-only", "import-ubus": "fixture-only",
            "import-nftables": "fixture-only", "lower-firewall": "unsupported",
            "apply-uci": "unsupported", "configure-interface": "unsupported",
            "configure-firewall": "unsupported"}
