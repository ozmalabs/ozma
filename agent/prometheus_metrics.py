# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""
Prometheus metrics for desktop agents.

Delegates emitter core and shared collectors to ``ozmalib.metrics`` and
appends agent-local deep hardware sensor metrics when available.
"""

from __future__ import annotations

from typing import Any

from ozmalib.metrics import (
    _c,
    _g,
    _info,
    collect_displays as _collect_displays,
    collect_hardware_info as _collect_hardware_info,
    collect_soft as _ozmalib_collect_soft,
    distro_name as _distro_name,
)


def _collect_agent_hwinfo(lb: str) -> str:
    """Collect agent-local deep hardware sensors (HWiNFO64 parity)."""
    try:
        from hardware_info import HardwareInfoCollector, collect_hwinfo_prometheus
        hw_collector = HardwareInfoCollector()
        hw_snap = hw_collector.snapshot()
        return collect_hwinfo_prometheus(hw_snap, lb)
    except Exception:
        return ""


def collect_soft(
    node_name: str,
    connect_client: Any = None,
    qmp_connected: bool = False,
    vm_status: str = "unknown",
) -> str:
    """Collect all metrics for an agent: shared soft metrics + deep hwinfo."""
    return _ozmalib_collect_soft(
        node_name=node_name,
        connect_client=connect_client,
        qmp_connected=qmp_connected,
        vm_status=vm_status,
        extra_collectors=[_collect_agent_hwinfo],
    )


__all__ = [
    "_c",
    "_collect_displays",
    "_collect_hardware_info",
    "_distro_name",
    "_g",
    "_info",
    "collect_soft",
]
