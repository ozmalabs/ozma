# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""
Prometheus metrics for soft nodes.

Delegates emitter core and shared collectors to ``ozmalib.metrics``.
"""

from __future__ import annotations

from ozmalib.metrics import (
    _c,
    _g,
    _info,
    collect_displays as _collect_displays,
    collect_hardware_info as _collect_hardware_info,
    collect_soft,
    distro_name as _distro_name,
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
