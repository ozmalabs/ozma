#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Restrict the controller's HTTP API to loopback and the trusted proxy net."""

from __future__ import annotations

import ipaddress
import os
import subprocess
import sys


TABLE = "ozma_api_guard"


def proxy_network() -> ipaddress.IPv4Network:
    value = os.environ.get("OZMA_API_PROXY_CIDR", "").strip()
    if not value:
        raise SystemExit("OZMA_API_PROXY_CIDR must name the trusted reverse-proxy IPv4 subnet")
    try:
        network = ipaddress.ip_network(value, strict=True)
    except ValueError as error:
        raise SystemExit(f"Invalid OZMA_API_PROXY_CIDR: {error}") from error
    if not isinstance(network, ipaddress.IPv4Network) or not network.is_private:
        raise SystemExit("OZMA_API_PROXY_CIDR must be a private IPv4 network")
    return network


def remove() -> None:
    subprocess.run(
        ["nft", "delete", "table", "inet", TABLE],
        check=False, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )


def apply() -> None:
    network = proxy_network()
    remove()
    rules = f"""
table inet {TABLE} {{
    chain input {{
        type filter hook input priority -5; policy accept;
        iifname \"lo\" tcp dport 7380 accept
        ip saddr {network} tcp dport 7380 accept
        tcp dport 7380 counter drop
    }}
}}
"""
    subprocess.run(["nft", "-f", "-"], input=rules, text=True, check=True)


def main() -> None:
    if len(sys.argv) != 2 or sys.argv[1] not in {"apply", "remove"}:
        raise SystemExit(f"Usage: {sys.argv[0]} apply|remove")
    if sys.argv[1] == "apply":
        apply()
    else:
        remove()


if __name__ == "__main__":
    main()
