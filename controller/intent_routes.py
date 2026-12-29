"""Read-only stream route evidence for intent context."""

from typing import Any


def observed_routes(state: Any) -> dict[str, Any]:
    """Report router activity, which does not establish media delivery.

    StreamRouter endpoint IDs are arbitrary labels, not confirmed device IDs.
    Even a match against inventory cannot establish a binding.
    """
    result = {
        "evidence": "unavailable",
        "active_route_count": None,
        "active_output_count": None,
        "device_bindings": [],
    }
    router = getattr(state, "stream_router", None)
    if router is None:
        return result
    try:
        routes = router.list_routes()
    except Exception:
        # Router errors can contain private endpoint details.
        return result
    if not isinstance(routes, list):
        return result

    active = outputs = 0
    for route in routes:
        if not isinstance(route, dict) or not isinstance(route.get("active"), bool):
            return result
        if route["active"]:
            if not isinstance(route.get("outputs"), list):
                return result
            active += 1
            outputs += len(route["outputs"])
    result.update(evidence="stream_router.active", active_route_count=active,
                  active_output_count=outputs)
    return result
