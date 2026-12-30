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


def _open_private(path):
    flags = os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK
    source = os.fdopen(os.open(path, flags), "rb")
    info = os.fstat(source.fileno())
    if (info.st_uid != os.geteuid() or info.st_nlink != 1
            or info.st_mode != stat.S_IFREG | 0o600):
        source.close()
        raise ValueError
    return source


def _private_bytes(path, limit):
    with _open_private(path) as source:
        raw = source.read(limit + 1)
    if len(raw) > limit:
        raise ValueError
    return raw


def _private_parent(path):
    parent = path.parent.lstat()
    return (stat.S_ISDIR(parent.st_mode) and parent.st_uid == os.geteuid()
            and not parent.st_mode & 0o077)


def _load(origin_allowed, path=None, *, expired=False):
    path = path or os.getenv("OZMA_FEDERATION_PAIR_FILE")
    if not path:
        return None
    try:
        return parse_offer(_private_bytes(path, 65536), origin_allowed, expired=expired)
    except (OSError, ValueError, TypeError, RecursionError):
        return None


def parse_offer(raw, origin_allowed, *, expired=False):
    try:
        if len(raw) > 65536:
            return None
        pair = json.loads(raw.decode(), object_pairs_hook=_unique)
        ids = {"target", "client", "window", "camera"}
        if isinstance(pair, dict) and 'recipient' in pair:
            ids.add('recipient')
        if not isinstance(pair, dict) or pair.keys() != ids | {"origin", "credentials", "expires_at"}:
            return None
        if not all(isinstance(pair[k], str) and pair[k].isprintable()
                   and pair[k].strip() and pair[k] == pair[k].strip() for k in ids):
            return None
        if pair["camera"] == pair["window"] or not origin_allowed(pair["origin"]):
            return None
        if (type(pair["expires_at"]) is not int or not 0 < pair["expires_at"] < 2**53
                or (not expired and pair["expires_at"] <= time.time())):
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


_JOURNAL_LIMIT = 1024 * 1024


def _read_journal(path):
    try:
        raw = _private_bytes(path, _JOURNAL_LIMIT)
    except FileNotFoundError:
        return {"revision": None, "session_id": None, "ended": False,
                "retired": [], "handoff": None}
    record = json.loads(raw.decode(), object_pairs_hook=_unique)
    if (not isinstance(record, dict) or record.keys() != {
            "revision", "session_id", "ended", "retired", "handoff"}):
        raise ValueError
    revision, sid = record["revision"], record["session_id"]
    retired, handoff = record["retired"], record["handoff"]
    if (not isinstance(retired, list) or type(record["ended"]) is not bool
            or any(not re.fullmatch(r"[0-9a-f]{64}", r) for r in retired)
            or (revision is not None and not re.fullmatch(r"[0-9a-f]{64}", revision))
            or revision in retired or (revision is None and (sid or record["ended"]))
            or (sid is not None and not re.fullmatch(r"[A-Za-z0-9_-]{1,256}", sid))
            or (handoff is not None and (not sid or not re.fullmatch(r"[0-9a-f]{64}", handoff)))):
        raise ValueError
    return record


def _save(path, record):
    _save_bytes(path, json.dumps(record).encode())


def _save_bytes(path, raw):
    if len(raw) > _JOURNAL_LIMIT:
        raise ValueError  # Never evict tombstones to make space.
    with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as tmp:
        try:
            os.fchmod(tmp.fileno(), 0o600)
            tmp.write(raw)
            tmp.flush()
            os.fsync(tmp.fileno())
            os.replace(tmp.name, path)
        except Exception:
            os.unlink(tmp.name)
            raise
    directory = os.open(path.parent, os.O_DIRECTORY | os.O_RDONLY)
    try:
        os.fsync(directory)
    finally:
        os.close(directory)


def _identity(path, info, raw):
    # Inodes can be reused across restarts. Bind to the destination, file
    # metadata and exact bytes, without persisting receiver credentials.
    key = [str(path.absolute()), info.st_dev, info.st_ino, info.st_mtime_ns]
    return hashlib.sha256(json.dumps(key).encode() + raw).hexdigest()


def _cleanup(record):
    output = os.getenv("OZMA_FEDERATION_HANDOFF_FILE")
    if output and record["handoff"]:
        path = Path(output)
        try:
            if _private_parent(path) and stat.S_ISREG(path.lstat().st_mode):
                with _open_private(path) as source:
                    info = os.fstat(source.fileno())
                    raw = source.read(_JOURNAL_LIMIT + 1)
                    if (_identity(path, info, raw) == record["handoff"]
                            and os.path.samestat(path.lstat(), info)):
                        path.unlink()
        except (FileNotFoundError, ValueError):
            pass
    record["handoff"] = None


def _publish(path, sid, data, journal, record):
    offer, transport = data["offer"], data["transport"]
    if (offer["session_id"] != sid or not isinstance(offer["token"], str)
            or not offer["token"] or not isinstance(transport, dict) or not transport):
        raise ValueError
    raw = json.dumps({"offer": offer, "transport": transport}, allow_nan=False).encode()
    if len(raw) > _JOURNAL_LIMIT:
        raise ValueError
    with tempfile.NamedTemporaryFile(dir=path.parent) as tmp:
        os.fchmod(tmp.fileno(), 0o600)
        tmp.write(raw)
        tmp.flush()
        record["handoff"] = _identity(path, os.fstat(tmp.fileno()), raw)
        _save(journal, record)
        os.link(tmp.name, path)


def build_router(require_admin, *, origin_allowed=_mesh_origin, inbox=None):
    router = APIRouter(prefix="/api/v1/federation/pair")
    lock = inbox.lock if inbox else threading.Lock()
    observed = None

    def reconcile_file(journal, record):
        pair = _load(origin_allowed)
        if inbox and pair and not inbox.accepted(pair):
            pair = None
        revision = pair["revision"] if pair else None
        if revision in record["retired"]:
            pair = revision = None
        if record["revision"] != revision:
            _cleanup(record)
            if record["revision"]:
                record["retired"].append(record["revision"])
            record.update(revision=revision, session_id=None, ended=False)
            _save(journal, record)
        return pair

    def update(action, expected):
        nonlocal observed
        with lock:
            config = os.getenv("OZMA_FEDERATION_PAIR_FILE")
            if not config:
                return {"available": False}
            journal = Path(config + ".journal")
            if not _private_parent(journal):
                return {"available": False}
            record = _read_journal(journal)
            pair = reconcile_file(journal, record)
            if not pair:
                return {"available": False}
            revision, session_id = record["revision"], record["session_id"]
            # A durable request reservation without a confirmed ID is ambiguous.
            # Block replay without telling the operator that teardown succeeded.
            state = ("ended" if session_id else "unconfirmed") if record["ended"] else "offered"
            if session_id and not record["ended"]:
                # A new process has no trusted observation until a live GET.
                state = (observed[2] if observed and observed[:2] == (revision, session_id)
                         else "unknown")
            if action:
                allowed = {"request": ("offered",), "start": ("approved",),
                           "stop": ("pending", "approved", "active")}
                if expected != revision or state not in allowed[action]:
                    raise HTTPException(409, "Refresh pair status")
            output = os.getenv("OZMA_FEDERATION_HANDOFF_FILE") if action == "start" else None
            if output:
                path = Path(output)
                if not _private_parent(path) or os.path.lexists(path):
                    raise HTTPException(409, "Private handoff unavailable")
            if action or (session_id and state != "ended"):
                # A lost create response has no session ID to inspect. Retire
                # that revision. For other mutations require GET reconciliation.
                observed = None
                if action == "request":
                    record["ended"] = True
                    _save(journal, record)
                if action == "stop":
                    _cleanup(record)
                    _save(journal, record)
                session_id, state, data = _admit(pair, action, session_id)
                # The operator may have rotated the file during network I/O.
                current = reconcile_file(journal, record)
                if not current or current["revision"] != revision:
                    raise HTTPException(409, "Refresh pair status")
                if action == "request" or state == "ended":
                    record.update(session_id=session_id, ended=state == "ended")
                    _save(journal, record)
                if output:
                    _publish(path, session_id, data, journal, record)
                observed = revision, session_id, state
            if state == "ended" and record["handoff"]:
                _cleanup(record)
                _save(journal, record)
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
