#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""The legacy grid code as its own Python capability (plan node S-grid, P1).

Started by ``ozma-controller`` through the workload backend::

    python ozma_grid_capability.py --manifest M --controller-dir D

with ``OZMA_CAPABILITY_SOCKET`` and ``OZMA_CAPABILITY_LAUNCH_HANDLE`` in
its environment (and, for an ABI 1.0 worker, the lease grant in
``OZMA_LEASES``, JSON, see ``ozma-grid/src/leases.rs``); they leave the
environment before any grid code runs. On ABI 1.1 the grant arrives in
``register`` (:func:`leases_from_register`).

It imports ``controller/grid.py`` unchanged (``GridService`` and its data
classes) and serves the grid handlers of ``controller/api.py`` (copied
below from the grid section at ``c4b9b5466``, ``api.py:14825-14945``)
through the ``ozma_capability`` ASGI adapter. The only changes to the
handlers: ``_require_scope`` is gone, because the core admits each request
against the manifest route's scope and the SDK checks the context again;
and ``_grid()`` answers 503 until ``register`` has opened the leases, as
``build_app(grid=None)`` does.

Leases (core-local delivery until the contract has a lease record):

* ``state`` (storage, exclusive): ``GridService(data_dir=<leased dir>)``.
  ``_save`` checks the lease marker before every write and raises (500)
  once the core has moved the lease to another owner.
* ``settings`` (setting ``grid``): ``grid.name`` and ``grid.port`` through
  the core's ``settings.get``; unset keys keep the legacy defaults.
* ``mdns`` (port ``udp:5353``): when granted, ``GridService.start()`` (mDNS
  announcement and health loop); otherwise only the health loop runs.
* ``desk-health`` (network, egress profile ``grid-desks``): the health check
  contacts a Desk only if the profile allows its address; otherwise the
  Desk counts as not answering. The native backend has no network
  isolation, so this check is the enforcement.
"""
import argparse
import asyncio
import ipaddress
import json
import logging
import os
import socket
import sys
from typing import Any

# Secrets and grants leave the environment before the grid code is imported.
from ozma_capability import Capability, read_launch_environment

SOCKET, LAUNCH_HANDLE = read_launch_environment()
# ABI 1.0 workers: the grant in the environment (P1); 1.1: in register.
LEASES = json.loads(os.environ.pop('OZMA_LEASES', '{}'))

log = logging.getLogger('ozma.grid_capability')
CORE = 'org.ozma.controller.core'
MARKER = '.ozma-lease.json'
HOLDER = 'python'


def _args(argv):
    p = argparse.ArgumentParser()
    p.add_argument('--manifest', required=True)
    p.add_argument('--controller-dir', required=True)
    return p.parse_args(argv)


ARGS = _args(sys.argv[1:])
sys.path.insert(0, os.path.abspath(ARGS.controller_dir))

import grid as legacy_grid  # noqa: E402  controller/grid.py, unchanged
from fastapi import FastAPI, HTTPException, Request  # noqa: E402

app = FastAPI(docs_url=None, redoc_url=None, openapi_url=None)
service: legacy_grid.GridService | None = None


def _grid() -> Any:
    if service is None:
        raise HTTPException(503, "Grid service not available")
    return service


# ── Grid handlers: controller/api.py at c4b9b5466, grid section ─────────────

@app.get("/api/v1/grid/state")
async def grid_show_state(request: Request) -> dict[str, Any]:
    """Full Grid Show state: desks, claims, feeds."""
    return _grid().show_state()

# Desks
@app.get("/api/v1/grid/desks")
async def grid_list_desks(request: Request) -> dict[str, Any]:
    return {"desks": _grid().list_desks()}

@app.get("/api/v1/grid/desks/{desk_id}")
async def grid_get_desk(request: Request, desk_id: str) -> dict[str, Any]:
    desk = _grid().get_desk(desk_id)
    if not desk:
        raise HTTPException(404, f"Desk {desk_id} not found")
    return desk.to_dict()

@app.post("/api/v1/grid/desks")
async def grid_register_desk(request: Request) -> dict[str, Any]:
    """Register a Desk with the Grid."""
    body = await request.json()
    from grid import DeskInfo
    desk = DeskInfo(
        id=body["id"],
        name=body.get("name", body["id"]),
        host=body["host"],
        port=body.get("port", 7380),
        marks=body.get("marks", []),
        failover_group=body.get("failover_group", ""),
        priority=body.get("priority", 0),
    )
    _grid().register_desk(desk)
    return {"ok": True, "desk_id": desk.id}

@app.put("/api/v1/grid/desks/{desk_id}")
async def grid_update_desk(request: Request, desk_id: str) -> dict[str, Any]:
    """Update mutable fields on a Desk."""
    body = await request.json()
    desk = _grid().update_desk(desk_id, **body)
    if not desk:
        raise HTTPException(404, f"Desk {desk_id} not found")
    return desk.to_dict()

@app.delete("/api/v1/grid/desks/{desk_id}")
async def grid_unregister_desk(request: Request, desk_id: str) -> dict[str, Any]:
    _grid().unregister_desk(desk_id)
    return {"ok": True, "desk_id": desk_id}

# Claims
@app.get("/api/v1/grid/claims")
async def grid_list_claims(request: Request) -> dict[str, Any]:
    return {"claims": _grid().list_claims()}

@app.post("/api/v1/grid/claims")
async def grid_claim_mark(request: Request) -> dict[str, Any]:
    """Claim a Mark for a Desk."""
    body = await request.json()
    mark_id = body.get("mark_id", "")
    desk_id = body.get("desk_id", "")
    if not mark_id or not desk_id:
        raise HTTPException(400, "mark_id and desk_id are required")
    shared = body.get("shared", False)
    ok = _grid().claim_mark(mark_id, desk_id, shared=shared)
    return {"ok": ok, "mark_id": mark_id, "desk_id": desk_id}

@app.delete("/api/v1/grid/claims/{mark_id}")
async def grid_release_mark(
    request: Request, mark_id: str, desk_id: str = ""
) -> dict[str, Any]:
    """Release a Mark claim."""
    if not desk_id:
        body = await request.json() if request.headers.get("content-type") == "application/json" else {}
        desk_id = body.get("desk_id", "")
    ok = _grid().release_mark(mark_id, desk_id)
    return {"ok": ok, "mark_id": mark_id}

@app.get("/api/v1/grid/desks/{desk_id}/failover-candidates")
async def grid_failover_candidates(request: Request, desk_id: str) -> dict[str, Any]:
    """Return online failover candidates for a Desk."""
    return {"candidates": [d.to_dict() for d in _grid().failover_candidates(desk_id)]}

# Feeds
@app.get("/api/v1/grid/feeds")
async def grid_list_feeds(request: Request) -> dict[str, Any]:
    return {"feeds": _grid().list_feeds()}

@app.get("/api/v1/grid/feeds/{feed_id}")
async def grid_get_feed(request: Request, feed_id: str) -> dict[str, Any]:
    feed = _grid().get_feed(feed_id)
    if not feed:
        raise HTTPException(404, f"Feed {feed_id} not found")
    return feed.to_dict()

@app.post("/api/v1/grid/feeds")
async def grid_register_feed(request: Request) -> dict[str, Any]:
    """Publish a Desk as a Feed source."""
    body = await request.json()
    from grid import FeedSource
    feed = FeedSource(
        feed_id=body["feed_id"],
        desk_id=body["desk_id"],
        name=body.get("name", body["feed_id"]),
        hls_url=body.get("hls_url", ""),
        rtsp_url=body.get("rtsp_url", ""),
        audio=body.get("audio", False),
    )
    _grid().register_feed(feed)
    return {"ok": True, "feed_id": feed.feed_id}

@app.delete("/api/v1/grid/feeds/{feed_id}")
async def grid_unregister_feed(request: Request, feed_id: str) -> dict[str, Any]:
    ok = _grid().unregister_feed(feed_id)
    if not ok:
        raise HTTPException(404, f"Feed {feed_id} not found")
    return {"ok": True, "feed_id": feed_id}

@app.post("/api/v1/grid/feeds/{feed_id}/subscribe")
async def grid_subscribe_feed(request: Request, feed_id: str) -> dict[str, Any]:
    """Subscribe the caller's Desk to a Feed."""
    body = await request.json()
    desk_id = body.get("desk_id", "")
    if not desk_id:
        raise HTTPException(400, "desk_id is required")
    ok = _grid().subscribe_feed(feed_id, desk_id)
    if not ok:
        raise HTTPException(404, f"Feed {feed_id} not found")
    return {"ok": True, "feed_id": feed_id, "desk_id": desk_id}

@app.post("/api/v1/grid/feeds/{feed_id}/unsubscribe")
async def grid_unsubscribe_feed(request: Request, feed_id: str) -> dict[str, Any]:
    """Unsubscribe a Desk from a Feed."""
    body = await request.json()
    desk_id = body.get("desk_id", "")
    ok = _grid().unsubscribe_feed(feed_id, desk_id)
    if not ok:
        raise HTTPException(404, f"Feed {feed_id} not found")
    return {"ok": True, "feed_id": feed_id, "desk_id": desk_id}

# ── End of the copied handlers ───────────────────────────────────────────────


def _read_marker(directory):
    with open(os.path.join(directory, MARKER), 'rb') as f:
        return json.loads(f.read())


def fence_storage(svc, directory):
    """Refuse every write once the lease marker no longer names this owner."""
    held = _read_marker(directory)
    if held.get('holder') != HOLDER:
        raise RuntimeError(f'storage lease is held by {held.get("holder")}, not {HOLDER}')
    save = svc._save

    def _save():
        now = _read_marker(directory)
        if now != held:
            log.error('storage lease lost (held epoch %s, marker now epoch %s for %s); write refused',
                      held.get('epoch'), now.get('epoch'), now.get('holder'))
            raise RuntimeError('storage lease lost')
        save()
    svc._save = _save
    return held


def egress_allows(grant, host, port):
    """The ``grid-desks`` profile rules of ``ozma-grid/src/leases.rs``."""
    try:
        resolved = {ipaddress.ip_address(info[4][0]) for info in socket.getaddrinfo(host, port, proto=socket.IPPROTO_TCP)}
    except (OSError, ValueError):
        resolved = set()
    try:
        literal = {ipaddress.ip_address(host)}
    except ValueError:
        literal = set()
    for rule in grant.get('allow', []):
        dest, _, p = rule.rpartition(':')
        if not dest or (p != '*' and p != str(port)):
            continue
        try:
            if '/' in dest:
                net = ipaddress.ip_network(dest, strict=False)
                if any(ip in net for ip in literal | resolved):
                    return True
                continue
            ip = ipaddress.ip_address(dest)
            if ip in literal | resolved:
                return True
            continue
        except ValueError:
            pass
        if dest.lower() == str(host).lower():
            return True
    return False


def fence_egress(svc, grant):
    check = svc._check_desk_health

    async def _check_desk_health(desk):
        host, port = str(desk.host), str(desk.port)
        allowed = grant is not None and port.isdigit() and await asyncio.get_running_loop().run_in_executor(
            None, egress_allows, grant, host, int(port))
        if not allowed:
            log.debug('desk %s:%s outside the grid-desks egress profile; not contacted', host, port)
            return False
        return await check(desk)
    svc._check_desk_health = _check_desk_health


async def setting(request, key):
    from ozma_capability import Fault
    try:
        result = await request.call(CORE, 1, 'settings.get', {'key': key})
    except Fault as fault:
        if fault.fault == 'not_found':
            return None
        raise
    return result.get('value')



def leases_from_register(request):
    """P1's grant shape from the ``register`` lease records (ABI 1.1). A port
    the core withholds arrives with a ``:0`` address (no port) and counts as
    not granted; an egress destination becomes a ``<host>:<port>`` rule."""
    out = {'storage': {}, 'settings': {}, 'ports': {}, 'egress': {}}
    for lease_id, lease in request.leases.items():
        if lease.kind == 'storage':
            out['storage'][lease_id] = lease.path
        elif lease.kind == 'setting':
            out['settings'][lease_id] = lease.name
        elif lease.kind == 'port' and lease.address and not lease.address.endswith(':0'):
            out['ports'][lease_id] = lease.address
        elif lease.kind == 'network':
            out['egress'][lease_id] = {'profile': '', 'allow': [f"{e['host']}:{e['port']}" for e in lease.egress]}
    return out


capability = Capability(ARGS.manifest, app=app)


@capability.on('register')
async def _register(request):
    global service
    if service is not None:
        return
    if not LEASES:
        # ABI 1.1: the grant arrives in register, not in the environment.
        LEASES.update(leases_from_register(request))
    directory = LEASES.get('storage', {}).get('state')
    if not directory:
        raise RuntimeError('no storage lease for resource state')
    name, port = 'Ozma Grid', 7381
    if 'settings' in LEASES.get('settings', {}):
        value = await setting(request, 'grid.name')
        name = value if isinstance(value, str) else name
        value = await setting(request, 'grid.port')
        port = value if isinstance(value, int) and not isinstance(value, bool) else port
    svc = legacy_grid.GridService(name=name, port=port, data_dir=legacy_grid.Path(directory))
    held = fence_storage(svc, directory)
    fence_egress(svc, LEASES.get('egress', {}).get('desk-health'))
    if 'mdns' in LEASES.get('ports', {}):
        await svc.start()
    else:
        log.info('no mdns lease: the grid is not announced')
        svc._data_dir.mkdir(parents=True, exist_ok=True)
        svc._tasks.append(asyncio.create_task(svc._health_loop(), name='grid-health'))
    service = svc
    log.info('grid storage lease opened: %s (epoch %s), name %r, port %s', directory, held.get('epoch'), name, port)


@capability.on('unregister')
async def _unregister(_request):
    global service
    svc, service = service, None
    if svc is not None:
        await svc.stop()
        log.info('grid stopped')


async def main():
    session = await capability.connect(SOCKET, launch_handle=LAUNCH_HANDLE)
    log.info('grid capability connected to the core (generation %s)', session.generation)
    loop = asyncio.get_running_loop()
    stop = asyncio.Event()
    for sig in ('SIGTERM', 'SIGINT'):
        import signal
        loop.add_signal_handler(getattr(signal, sig), stop.set)
    closed = asyncio.ensure_future(session.wait_closed())
    waiter = asyncio.ensure_future(stop.wait())
    await asyncio.wait({closed, waiter}, return_when=asyncio.FIRST_COMPLETED)
    if not closed.done():
        await session.close()
    if service is not None:
        await service.stop()


if __name__ == '__main__':
    logging.basicConfig(level=logging.INFO, format='%(asctime)s %(levelname)s %(name)s: %(message)s')
    asyncio.run(main())
