"""One operator-provisioned, view-only offline pair per controller process."""

import hashlib
import http.client
import ipaddress
import json
import os
from pathlib import Path
import re
import stat
import tempfile
import threading
import time

from fastapi import APIRouter, HTTPException, Request
from fastapi.responses import JSONResponse
from starlette.concurrency import run_in_threadpool


def _mesh_origin(origin):
    match = re.fullmatch(r"http://(10\.\d+\.\d+\.\d+):17385", origin)
    return bool(match and ipaddress.IPv4Address(match[1]))


def _unique(items):
    result = dict(items)
    if len(result) != len(items):
        raise ValueError
    return result


def _load(origin_allowed):
    path = os.getenv("OZMA_FEDERATION_PAIR_FILE")
    if not path:
        return None
    try:
        flags = os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK
        with os.fdopen(os.open(path, flags), "rb") as source:
            info = os.fstat(source.fileno())
            if (info.st_uid != os.geteuid() or info.st_nlink != 1
                    or info.st_mode != stat.S_IFREG | 0o600):
                return None
            raw = source.read(65537)
        if len(raw) > 65536:
            return None
        pair = json.loads(raw.decode(), object_pairs_hook=_unique)
        ids = {"target", "client", "window", "camera"}
        if not isinstance(pair, dict) or pair.keys() != ids | {"origin", "credentials", "expires_at"}:
            return None
        if not all(isinstance(pair[k], str) and pair[k].isprintable()
                   and pair[k].strip() and pair[k] == pair[k].strip() for k in ids):
            return None
        if pair["camera"] == pair["window"] or not origin_allowed(pair["origin"]):
            return None
        if type(pair["expires_at"]) is not int or not time.time() < pair["expires_at"] < 2**53:
            return None
        creds = pair["credentials"]
        if (not isinstance(creds, list) or len(creds) != 2
                or not all(re.fullmatch(r"[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+", c) for c in creds)
                or creds[0].split('.')[0] == creds[1].split('.')[0]):
            return None
        pair["revision"] = hashlib.sha256(raw).hexdigest()
        return pair
    except (OSError, ValueError, TypeError, RecursionError):
        return None


def _admit(pair, action, session_id):
    # A fresh direct connection: no environment proxies, redirects or replay.
    conn = http.client.HTTPConnection(pair["origin"].removeprefix("http://"), timeout=5)
    path = "/api/v1/sessions"
    body = None
    if action == "request":
        body = json.dumps({
            "client_id": pair["client"], "principal": "caller",
            "tracks": [{"track_id": key, "kind": "capture", "source_id": pair[key]}
                       for key in ("window", "camera")],
            "ttl_seconds": min(3600, pair["expires_at"] - int(time.time())),
        })
    else:
        path += f"/{session_id}"
        if action:
            path += f"/{action}"
    first, second = pair["credentials"]
    try:
        conn.request("POST" if action else "GET", path, body, {
            "Authorization": f"Bearer {first}", "X-Ozma-Required-Grant": second,
            "Content-Type": "application/json",
        })
        response = conn.getresponse()
        if response.status != (201 if action == "request" else 200):
            raise ValueError
        raw = response.read(262145)
        if len(raw) > 262144:
            raise ValueError
        data = json.loads(raw, object_pairs_hook=_unique)
    finally:
        conn.close()
    session = data["session"]
    sid = session["id"]
    if not re.fullmatch(r"[A-Za-z0-9_-]{1,256}", sid) or (session_id and sid != session_id):
        raise ValueError
    state = {
        "pending_consent": "pending", "preparing": "approved", "ready": "approved",
        "streaming": "active", "degraded": "active", "ended": "ended",
        "rejected": "ended", "failed": "ended", "timed_out": "ended",
    }[session["state"]]
    if action and state != {"request": "pending", "start": "active", "stop": "ended"}[action]:
        raise ValueError
    return sid, state, data


def _publish(path, sid, data):
    offer, transport = data["offer"], data["transport"]
    if (offer["session_id"] != sid or not isinstance(offer["token"], str)
            or not offer["token"] or not isinstance(transport, dict) or not transport):
        raise ValueError
    # Publish only the complete file. Keep the inode pinned so cleanup never
    # mistakes a later receiver's replacement for our own file.
    tmp = tempfile.NamedTemporaryFile(mode="w", dir=path.parent, delete=False)
    try:
        os.fchmod(tmp.fileno(), 0o600)
        json.dump({"offer": offer, "transport": transport}, tmp, allow_nan=False)
        tmp.flush()
        os.link(tmp.name, path)
        return path, tmp
    except Exception:
        tmp.close()
        raise
    finally:
        os.unlink(tmp.name)


def build_router(require_admin, *, origin_allowed=_mesh_origin):
    router = APIRouter(prefix="/api/v1/federation/pair")
    lock = threading.Lock()
    revision = session_id = handoff = None
    state = "offered"

    def cleanup():
        nonlocal handoff
        if handoff:
            path, tmp = handoff
            try:
                if os.path.samestat(path.lstat(), os.fstat(tmp.fileno())):
                    path.unlink()
            except FileNotFoundError:
                pass
            tmp.close()
            handoff = None

    def update(action, expected):
        nonlocal revision, session_id, state, handoff
        with lock:
            pair = _load(origin_allowed)
            if not pair or pair["revision"] != revision:
                cleanup()
                if not pair:
                    return {"available": False}
                revision, session_id, state = pair["revision"], None, "offered"
            if action:
                allowed = {"request": ("offered",), "start": ("approved",),
                           "stop": ("pending", "approved", "active")}
                if expected != revision or state not in allowed[action]:
                    raise HTTPException(409, "Refresh pair status")
            output = os.getenv("OZMA_FEDERATION_HANDOFF_FILE") if action == "start" else None
            if output:
                path = Path(output)
                parent = path.parent.lstat()
                if (not stat.S_ISDIR(parent.st_mode) or parent.st_uid != os.geteuid()
                        or parent.st_mode & 0o077 or os.path.lexists(path)):
                    raise HTTPException(409, "Private handoff unavailable")
            if action or (session_id and state != "ended"):
                # A lost create response has no session ID to inspect. Retire
                # that revision. For other mutations require GET reconciliation.
                if action:
                    state = "ended" if action == "request" else "unknown"
                try:
                    session_id, state, data = _admit(pair, action, session_id)
                finally:
                    if action == "stop":
                        cleanup()
                # The operator may have rotated the file during network I/O.
                current = _load(origin_allowed)
                if not current or current["revision"] != revision:
                    cleanup()
                    raise HTTPException(409, "Refresh pair status")
                if output:
                    handoff = _publish(path, session_id, data)
            if state == "ended":
                cleanup()
            result = {k: pair[k] for k in ("target", "window", "camera", "expires_at", "revision")}
            if session_id:
                result["session_id"] = session_id
            return {"available": True, "state": state, **result}

    async def handle(request, action=None):
        require_admin(request)
        expected = None
        if action:
            try:
                if request.headers.get("content-type", "").split(";")[0] != "application/json":
                    raise ValueError
                body = json.loads(await request.body(), object_pairs_hook=_unique)
                if not isinstance(body, dict) or body.keys() != {"revision"} or not isinstance(body["revision"], str):
                    raise ValueError
                expected = body["revision"]
            except (ValueError, RecursionError):
                raise HTTPException(400, "Expected pair revision") from None
        try:
            result = await run_in_threadpool(update, action, expected)
        except (OSError, ValueError, TypeError, KeyError, RecursionError, http.client.HTTPException):
            raise HTTPException(502, "Pair operation unavailable") from None
        return JSONResponse(result, headers={"Cache-Control": "private, no-store"})

    @router.get("")
    async def inspect(request: Request):
        return await handle(request)

    @router.post("/request")
    async def request_pair(request: Request):
        return await handle(request, "request")

    @router.post("/start")
    async def start(request: Request):
        return await handle(request, "start")

    @router.post("/stop")
    async def stop(request: Request):
        return await handle(request, "stop")

    return router
