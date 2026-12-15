# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Bounded Python client for the controller core's registered-node gateway."""

from __future__ import annotations

import asyncio
import base64
import json


class NodeHttpResponse:
    """Small response object compatible with the migrated controller callers."""

    def __init__(self, status_code: int, headers: dict[str, str], content: bytes):
        self.status_code = status_code
        self.headers = headers
        self.content = content
        self.text = content.decode("utf-8", errors="replace")

    def json(self):
        return json.loads(self.content)


async def request(call, node_id, method, path, *, port="api", headers=None,
                  body=None, timeout=5.0):
    """Send a bounded request through ``nodes.http`` without node credentials.

    Large and long-lived bodies need a scoped gateway handle or edge-forward
    route; they must not be buffered by this helper.
    """
    if not isinstance(node_id, str) or not node_id:
        raise ValueError("node_id is required")
    if method not in ("GET", "HEAD", "POST", "PUT", "PATCH", "DELETE"):
        raise ValueError("unsupported node HTTP method")
    if not isinstance(path, str) or not path.startswith("/") or path.startswith("//"):
        raise ValueError("node HTTP path must be absolute-path form")
    if port not in ("api", "stream"):
        raise ValueError("node HTTP port must be api or stream")

    pairs = []
    for name, value in (headers or {}).items():
        lower = str(name).lower()
        if lower in {"authorization", "cookie", "host", "content-length",
                     "connection", "transfer-encoding", "proxy-authorization"}:
            raise ValueError(f"forbidden node HTTP header: {name}")
        if "\r" in str(name) or "\n" in str(name) or "\r" in str(value) or "\n" in str(value):
            raise ValueError("node HTTP headers cannot contain line breaks")
        pairs.append([str(name), str(value)])
    args = {"node_id": node_id, "method": method, "path": path,
            "port": port, "headers": pairs}
    if body is not None:
        raw = body.encode("utf-8") if isinstance(body, str) else bytes(body)
        if len(raw) > 32 * 1024:
            raise ValueError("inline node HTTP request body exceeds 32 KiB")
        args["body_b64"] = base64.b64encode(raw).decode("ascii")

    result = await asyncio.wait_for(call("nodes.http", args), timeout=timeout)
    try:
        content = base64.b64decode(result.get("body_b64") or "", validate=True)
    except (ValueError, TypeError) as error:
        raise RuntimeError("core returned an invalid node HTTP body") from error
    response_headers = {}
    for pair in result.get("headers") or []:
        if isinstance(pair, (list, tuple)) and len(pair) == 2:
            response_headers[str(pair[0]).lower()] = str(pair[1])
    return NodeHttpResponse(int(result["status"]), response_headers, content)
