# SPDX-License-Identifier: AGPL-3.0-only
"""The C0 core boot for the INT-1 replay (``int1_app:app``).

C1's ``replay_app`` (``ozma-controller-auth/gate/replay_app.py``: the C0
harness's own ``api.build_app`` boot, served as an ASGI app) plus one
gate-only route for the harness's ``internal`` step:

    POST /__replay/internal  {"op": "nodes_remove", "node_id": ..., "forget_token": ...}

It runs ``AppState.remove_node``, as the C0 Python target does. Through the
integrated binary that is the legacy launcher's registry shim, so the step
reaches the core's ``nodes.remove`` the way main.py's own removals do. The
route needs the ``x-int1-internal`` header with ``$OZMA_INT1_INTERNAL_SECRET``
(the target script sets both), and it sits behind the core's auth like
every legacy write route.
"""
import hmac
import json
import os

import replay_app

SECRET = os.environ.get("OZMA_INT1_INTERNAL_SECRET", "")
inner = replay_app.app


async def _body(receive):
    body = b""
    while True:
        message = await receive()
        body += message.get("body", b"")
        if not message.get("more_body"):
            return body


async def _answer(send, status, value):
    payload = json.dumps(value).encode()
    await send({"type": "http.response.start", "status": status,
                "headers": [(b"content-type", b"application/json")]})
    await send({"type": "http.response.body", "body": payload})


async def app(scope, receive, send):
    if scope["type"] == "http" and scope["path"] == "/__replay/internal" and scope["method"] == "POST":
        headers = dict(scope["headers"])
        given = headers.get(b"x-int1-internal", b"")
        if not SECRET or not hmac.compare_digest(given, SECRET.encode()):
            await _answer(send, 403, {"detail": "forbidden"})
            return
        req = json.loads(await _body(receive) or b"{}")
        if req.get("op") != "nodes_remove":
            await _answer(send, 400, {"detail": "unknown op"})
            return
        state = replay_app.state
        present = req["node_id"] in state.nodes
        await state.remove_node(req["node_id"], forget_token=bool(req.get("forget_token", False)))
        await _answer(send, 200, {"ok": True, "was_present": present})
        return
    await inner(scope, receive, send)
