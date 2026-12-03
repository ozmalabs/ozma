# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Projection from routing graph identity into the experimental C1 JSON shape."""

from .model import Port, PortRef


def directional_port_ref(port: Port, *, scope: str, connector_id: str) -> dict:
    """Attach known connector identity to a graph port; never infer it from a label."""
    ref = PortRef(port.device_id, port.id)
    if not all(value.strip() for value in (scope, connector_id, ref.device_id, ref.port_id)):
        raise ValueError("scope, connector, device and port IDs must be non-empty")
    return {
        "connector": {
            "resource": {"scope": scope, "resource_id": ref.device_id},
            "connector_id": connector_id,
        },
        "port_id": ref.port_id,
        "direction": port.direction.value,
    }
