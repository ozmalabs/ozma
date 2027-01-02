"""One operator-provisioned, view-only offline pair per router."""

from contextlib import asynccontextmanager
import hashlib
import http.client
import ipaddress
import json
import os
from pathlib import Path
import re
import stat
import subprocess
import sys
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
            if 'recipient_sha256' in pair:
                if not re.fullmatch('[0-9a-f]{64}', pair['recipient_sha256']):
                    return None
                ids.add('recipient_sha256')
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
                "retired": [], "handoff": None, "launched": False}
    record = json.loads(raw.decode(), object_pairs_hook=_unique)
    if isinstance(record, dict):
        record.setdefault("launched", False)  # Pre-launch journals.
    if (not isinstance(record, dict) or record.keys() != {
            "revision", "session_id", "ended", "retired", "handoff", "launched"}
            or type(record["launched"]) is not bool):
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


def _handoff_path(handoff):
    if handoff is not None:
        return handoff
    output = os.getenv("OZMA_FEDERATION_HANDOFF_FILE")
    return Path(output) if output else None


def _verified_handoff(record, *, handoff=None):
    output = _handoff_path(handoff)
    if output and record["handoff"]:
        path = Path(output).absolute()
        if _private_parent(path) and stat.S_ISREG(path.lstat().st_mode):
            with _open_private(path) as source:
                info = os.fstat(source.fileno())
                raw = source.read(_JOURNAL_LIMIT + 1)
                if (_identity(path, info, raw) == record["handoff"]
                        and os.path.samestat(path.lstat(), info)):
                    return path, raw
    raise ValueError


def _viewer(record, pair, *, handoff=None):
    binary = Path(os.getenv("OZMA_FEDERATION_VIEWER_BIN", ""))
    if (sys.platform != "linux" or not binary.is_absolute()
            or binary.name != "ozma-receive" or not (os.getenv("DISPLAY") or os.getenv("WAYLAND_DISPLAY"))):
        return None
    try:
        info = binary.lstat()
        if (not stat.S_ISREG(info.st_mode) or info.st_uid not in (0, os.geteuid())
                or info.st_mode & 0o6022 or not os.access(binary, os.X_OK)):
            return None
        for parent in binary.parents:
            directory = parent.lstat()
            if (not stat.S_ISDIR(directory.st_mode) or directory.st_uid not in (0, os.geteuid())
                    or (directory.st_mode & 0o022 and not directory.st_mode & stat.S_ISVTX)):
                return None
        path, raw = _verified_handoff(record, handoff=handoff)
        offer = json.loads(raw)["offer"]
        expiry = offer["expires_at"]  # Receiver deadlines are Unix milliseconds.
        if (offer["session_id"] != record["session_id"] or type(expiry) is not int
                or not 0 < expiry < 2**64):
            return None
        deadline = min(pair["expires_at"], expiry / 1000)
        if deadline > time.time():
            return [str(binary), "--handoff", str(path), "--window"], deadline
    except (OSError, ValueError, KeyError, TypeError, RecursionError):
        pass
    return None


# Inbox withdrawal also calls _cleanup, even without a subsequent Setup poll.
_children = {}
_children_lock = threading.Lock()


def _spawn(identity, argv, deadline):
    env = {key: os.environ[key] for key in ("DISPLAY", "WAYLAND_DISPLAY", "XDG_RUNTIME_DIR",
                                          "XAUTHORITY", "HOME", "LANG") if key in os.environ}
    child = subprocess.Popen(argv, shell=False, env=env, close_fds=True,
                             stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    stop = threading.Event()

    def reap():
        try:
            while child.poll() is None:
                remaining = deadline - time.time()
                if remaining <= 0 or stop.wait(min(remaining, 0.5)):
                    child.terminate()
                    try:
                        child.wait(timeout=2)
                    except subprocess.TimeoutExpired:
                        child.kill()
                        child.wait()
                    break
        finally:
            with _children_lock:
                _children.pop(identity, None)

    worker = threading.Thread(target=reap, daemon=True, name="pair-viewer")
    with _children_lock:
        _children[identity] = stop
        try:
            worker.start()
        except RuntimeError:
            _children.pop(identity)
            child.kill()
            child.wait()
            raise ValueError from None
    return stop, worker


def _cleanup(record, *, handoff=None):
    with _children_lock:
        stop = _children.get(record["handoff"])
        if stop:
            stop.set()
    try:
        path, _ = _verified_handoff(record, handoff=handoff)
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


def build_router(require_admin, *, origin_allowed=_mesh_origin, inbox=None,
                 prefix="/api/v1/federation/pair", slot=None, handoff=None):
    if slot is not None or handoff is not None:
        if not all(isinstance(p, Path) and p.is_absolute() for p in (slot, handoff)):
            raise ValueError("Explicit pair slot and handoff must both be absolute Paths")
    lock = inbox.lock if inbox else threading.Lock()
    observed = None
    viewer = None

    @asynccontextmanager
    async def lifespan(app):
        try:
            yield
        finally:
            if viewer:
                stop, worker = viewer
                stop.set()
                await run_in_threadpool(worker.join, 3)

    router = APIRouter(prefix=prefix, lifespan=lifespan)

    def reconcile_file(journal, record):
        pair = _load(origin_allowed, slot)
        if inbox and pair and not inbox.accepted(pair):
            pair = None
        revision = pair["revision"] if pair else None
        if revision in record["retired"]:
            pair = revision = None
        if record["revision"] != revision:
            _cleanup(record, handoff=handoff)
            if record["revision"]:
                record["retired"].append(record["revision"])
            record.update(revision=revision, session_id=None, ended=False, launched=False)
            _save(journal, record)
        return pair

    def update(action, expected):
        nonlocal observed, viewer
        with lock:
            config = slot if slot is not None else os.getenv("OZMA_FEDERATION_PAIR_FILE")
            if not config:
                return {"available": False}
            journal = Path(f"{config}.journal")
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
                           "stop": ("pending", "approved", "active"), "launch": ("active",)}
                if expected != revision or state not in allowed[action]:
                    raise HTTPException(409, "Refresh pair status")
                if action == "launch" and (record["launched"] or not _viewer(record, pair, handoff=handoff)):
                    raise HTTPException(409, "Viewer unavailable")
            path = _handoff_path(handoff) if action == "start" else None
            if path:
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
                    _cleanup(record, handoff=handoff)
                    _save(journal, record)
                session_id, state, data = _admit(pair, None if action == "launch" else action, session_id)
                # The operator may have rotated the file during network I/O.
                current = reconcile_file(journal, record)
                if not current or current["revision"] != revision:
                    raise HTTPException(409, "Refresh pair status")
                if action == "request" or state == "ended":
                    record.update(session_id=session_id, ended=state == "ended")
                    _save(journal, record)
                if path:
                    _publish(path, session_id, data, journal, record)
                observed = revision, session_id, state
            if state == "ended" and record["handoff"]:
                _cleanup(record, handoff=handoff)
                _save(journal, record)
            result = {k: pair[k] for k in ("target", "window", "camera", "expires_at", "revision")}
            launch = (_viewer(record, pair, handoff=handoff)
                      if state == "active" and not record["launched"] else None)
            if action == "launch":
                if not launch:
                    raise HTTPException(409, "Viewer unavailable")
                # Reserve durably before exec: even a crash cannot replay a launch.
                record["launched"] = True
                _save(journal, record)
                if _viewer(record, pair, handoff=handoff) != launch:
                    raise HTTPException(409, "Viewer unavailable")
                viewer = _spawn(record["handoff"], *launch)
            if state == "active" and (launch or record["launched"]):
                result["can_launch"] = not record["launched"]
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

    @router.post("/launch")
    async def launch(request: Request):
        return await handle(request, "launch")

    return router
