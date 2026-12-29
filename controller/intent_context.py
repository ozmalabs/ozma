"""Read-only request evidence; a controller HID route is not personal activity."""

import secrets
from types import SimpleNamespace
from typing import Any

from auth import AuthContext, SCOPE_ADMIN, has_scope
from intent_routes import observed_routes
from permissions import check_node_permission
from state import AppState


def verified_origin(state: AppState, authorization: str, shared_token: str) -> str | None:
    scheme, _, token = authorization.partition(" ")
    if scheme.lower() != "bearer" or not token or not token.isascii():
        return None
    candidate = token.encode()
    if secrets.compare_digest(candidate, shared_token.encode()):
        return None
    # find_by_token returns the first match, even for reused credentials.
    store = state.node_tokens
    matches = [node_id for node_id in store.node_ids()
               if secrets.compare_digest(store.get(node_id).encode(), candidate)]
    return matches[0] if len(matches) == 1 else None


def intent_context(state: AppState, ctx: AuthContext, origin: str | None,
                   stream_router: Any) -> dict[str, Any]:
    jwt = ctx.auth_method == "jwt"
    user = ctx.user_id if jwt and isinstance(ctx.user_id, str) and ctx.user_id.strip() else None
    active = None
    changes = []
    if user:
        visible = {node.id for node in state.nodes.values()
                   if check_node_permission(node, user, "use", state, allow_unowned=False)}
        if state.active_node_id in visible:
            active = state.active_node_id
            changes = state.focus_history.recent(user_id=user, visible_node_ids=visible,
                                                 active_node_id=active)

    # The router is controller-wide and has no per-user attribution.
    router = stream_router if jwt and has_scope(ctx, SCOPE_ADMIN) else None
    return {
        "user_id": user,
        "origin_device_id": origin if ctx.auth_method == "node" else None,
        "location": None,
        "active_device_id": active,
        "focus_history": changes,
        "routes": observed_routes(SimpleNamespace(stream_router=router)),
    }
