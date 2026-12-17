#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""The legacy discovery code as its own Python capability (plan node S-discovery, B6).

Started by ``ozma-controller`` through the workload backend when core-local
``capabilities.discovery.implementation`` is ``python``::

    python ozma_discovery_capability.py --manifest M --controller-dir D

with ``OZMA_CAPABILITY_SOCKET`` and ``OZMA_CAPABILITY_LAUNCH_HANDLE`` in
its environment (and, for an ABI 1.0 worker, the lease grant
``OZMA_LEASES``, see ``ozma-controller/src/delivery.rs``); they leave the
environment before any controller code runs. On ABI 1.1 the grant arrives
in ``register`` (:func:`leases_from_register`).

It imports ``controller/auto_configure.py``, ``node_reconciler.py`` and
``discovery.py`` unchanged and serves the nine discovery handlers of
``controller/api.py`` (copied below; ``_require_scope`` is gone, because the
core admits each request against the manifest route's scope and the SDK
checks the context again).

The legacy code reads and writes main.py's ``AppState``. Here it gets
:class:`CoreState`, which reaches the core registry through the contract:
``state.nodes`` is a cache of ``nodes.list`` refreshed every second,
``state.add_node`` is ``nodes.upsert`` and ``state.events.put`` publishes
the declared topic (``device_discovered``). Until the core owns the registry
(C lane) the core bridges these to main.py's ``AppState``.

Leases (core-local delivery until the host negotiates ABI 1.1):

* ``state`` (storage, exclusive): ``AutoConfigureManager(data_dir=<leased
  dir>)``; ``_save`` checks the lease marker before every write and raises
  once the core has moved the lease to another owner.
* ``mdns`` (port ``udp:5353``, shared): ``GET /api/v1/peers/discover``
  browses with its own zeroconf instance only when granted.
* ``lan-probes`` (network, profile ``lan-discovery``): a discovered device
  is fingerprinted (RTSP, HTTP, ONVIF probes) only when the profile allows
  its address; the native backend has no network isolation, so this check
  is the enforcement.
* ``settings`` (setting ``discovery``): not read; ``Config`` defaults apply,
  as in the legacy controller.

Not moved: ``DiscoveryService``'s node browser, controller announcement and
peer browser stay in the legacy controller (``legacy/split_services.json``,
``retained``). ``peers/discover`` browses with its own zeroconf instance and
leaves out this controller's announcement (a local address on the API port,
``OZMA_API_PORT``), as the legacy code leaves out the record it registered.
"""
import argparse
import asyncio
import dataclasses
import ipaddress
import json
import logging
import os
import socket
import sys
from typing import Any

from ozma_capability import Capability, read_launch_environment

SOCKET, LAUNCH_HANDLE = read_launch_environment()
# ABI 1.0 workers: the grant in the environment (P1); 1.1: in register.
LEASES = json.loads(os.environ.pop('OZMA_LEASES', '{}'))

log = logging.getLogger('ozma.discovery_capability')
CORE = 'org.ozma.controller.core'
TOPIC = 'org.ozma.controller.discovery.device_discovered'
MARKER = '.ozma-lease.json'
HOLDER = 'python'
REFRESH_S = 1.0
# nodeRegistration of the core contract (core_service.rs NODE_REGISTRATION_FIELDS).
REGISTRATION = (
    'id', 'host', 'port', 'role', 'hw', 'fw_version', 'proto_version', 'proto_major', 'proto_minor',
    'capabilities', 'machine_class', 'display_outputs', 'vnc_host', 'vnc_port', 'stream_port',
    'stream_path', 'api_port', 'audio_type', 'audio_sink', 'audio_vban_port', 'mic_vban_port',
    'capture_device', 'camera_streams', 'frigate_host', 'frigate_port', 'seat_id', 'mesh_transports',
    'mesh_quic_port', 'mesh_quic_fingerprint', 'sunshine_port', 'vm_guest_ip', 'pci_devices',
)
EVENT_FIELDS = ('ip', 'mac', 'vendor', 'device_type', 'rtsp_count', 'onvif', 'hostname')


def _args(argv):
    p = argparse.ArgumentParser()
    p.add_argument('--manifest', required=True)
    p.add_argument('--controller-dir', required=True)
    return p.parse_args(argv)


ARGS = _args(sys.argv[1:])
sys.path.insert(0, os.path.abspath(ARGS.controller_dir))

import auto_configure as legacy_ac  # noqa: E402  controller/auto_configure.py, unchanged
import node_reconciler as legacy_nr  # noqa: E402
import discovery as legacy_discovery  # noqa: E402
from state import NodeInfo  # noqa: E402
from fastapi import FastAPI, HTTPException, Request  # noqa: E402

app = FastAPI(docs_url=None, redoc_url=None, openapi_url=None)
auto_configure = None
node_reconciler = None
discovery = None
session = None


class CoreEvents:
    """``state.events``: the events the legacy code puts, published as topics."""

    async def put(self, event):
        if event.get('type') != 'device_discovered' or session is None:
            return
        data = {k: event[k] for k in EVENT_FIELDS if k in event}
        try:
            await session.publish(TOPIC, 1, data)
        except Exception:  # noqa: BLE001 - an event lost is logged, as a full queue would be
            log.exception('publishing device_discovered failed')


def node_from_view(view):
    fields = {f.name for f in dataclasses.fields(NodeInfo)}
    kwargs = {k: v for k, v in view.items() if k in fields}
    return NodeInfo(**kwargs)


class CoreState:
    """The part of ``AppState`` the discovery code uses, through the core."""

    def __init__(self):
        self.nodes = {}
        self.active_node_id = None
        self.events = CoreEvents()

    async def refresh(self):
        result = await session.call(CORE, 1, 'nodes.list', {})
        self.nodes = {v['id']: node_from_view(v) for v in result['nodes']}
        self.active_node_id = result.get('active_node_id')

    async def add_node(self, node, source='auto-configure'):
        registration = {}
        for k in REGISTRATION:
            v = getattr(node, k, None)
            if v is not None:
                registration[k] = v
        await session.call(CORE, 1, 'nodes.upsert', {'node': registration, 'source': source})
        await self.refresh()


state = CoreState()


async def _refresh_loop():
    while True:
        try:
            await state.refresh()
        except Exception:  # noqa: BLE001 - the next turn retries
            log.debug('nodes.list failed', exc_info=True)
        await asyncio.sleep(REFRESH_S)


def _ac() -> Any:
    if auto_configure is None:
        raise HTTPException(503, "Auto-configure not available")
    return auto_configure


# ── Discovery handlers: controller/api.py at 733d4ab04 ──────────────────────

# api.py:1488
@app.get("/api/v1/peers/discover")
async def discover_peers(request: Request) -> dict:
    """Probe mDNS for _ozma-ctrl._tcp.local. peers (5 s scan)."""
    if not discovery:
        return {"controllers": []}
    found = await discovery.discover_controllers(timeout=5.0)
    return {"controllers": found}


# api.py:11250
@app.get("/api/v1/reconciled_nodes")
async def list_reconciled(request: Request) -> dict:
    if node_reconciler is None:
        raise HTTPException(503, "Node reconciler not available")
    return {"nodes": node_reconciler.list_reconciled()}


@app.post("/api/v1/reconciled_nodes/bind")
async def bind_nodes(body: dict, request: Request) -> dict:
    if node_reconciler is None:
        raise HTTPException(503, "Node reconciler not available")
    node_reconciler.bind(body["hardware_node_id"], body["software_node_id"])
    return {"ok": True}


# api.py:14720-14774
@app.get("/api/v1/auto-configure/devices")
async def ac_list_devices(request: Request) -> dict[str, Any]:
    """List all discovered devices on the PoE subnet."""
    return {"devices": _ac().list_devices()}


@app.get("/api/v1/auto-configure/devices/{ip}")
async def ac_get_device(request: Request, ip: str) -> dict[str, Any]:
    """Get a single discovered device by IP."""
    dev = _ac().get_device(ip)
    if dev is None:
        raise HTTPException(404, f"No device at {ip}")
    return dev.to_dict()


@app.post("/api/v1/auto-configure/devices/{ip}/register")
async def ac_register_device(request: Request, ip: str) -> dict[str, Any]:
    """Register a discovered device as an Ozma node."""
    body = await request.json()
    name = body.get("name", "")
    if not name:
        raise HTTPException(400, "name is required")
    machine_class = body.get("machine_class", "camera")
    result = await _ac().register_device(ip, name, machine_class=machine_class)
    if not result.get("ok"):
        raise HTTPException(404, result.get("error", f"No device at {ip}"))
    return result


@app.post("/api/v1/auto-configure/devices/{ip}/ignore")
async def ac_ignore_device(request: Request, ip: str) -> dict[str, Any]:
    """Suppress future notifications for this device."""
    dev = _ac().get_device(ip)
    if dev is None:
        raise HTTPException(404, f"No device at {ip}")
    _ac().ignore_device(ip)
    return {"ok": True, "ip": ip}


@app.post("/api/v1/auto-configure/devices/{ip}/unignore")
async def ac_unignore_device(request: Request, ip: str) -> dict[str, Any]:
    """Re-enable notifications for a previously ignored device."""
    dev = _ac().get_device(ip)
    if dev is None:
        raise HTTPException(404, f"No device at {ip}")
    _ac().unignore_device(ip)
    return {"ok": True, "ip": ip}


@app.post("/api/v1/auto-configure/scan")
async def ac_scan_now(request: Request) -> dict[str, Any]:
    """Trigger an immediate PoE subnet scan."""
    await _ac().scan_now()
    return {"ok": True}

# ── End of the copied handlers ───────────────────────────────────────────────


def _read_marker(directory):
    with open(os.path.join(directory, MARKER), 'rb') as f:
        return json.loads(f.read())


def fence_storage(svc, directory, method='_save'):
    """Refuse every write once the lease marker no longer names this owner."""
    held = _read_marker(directory)
    if held.get('holder') != HOLDER:
        raise RuntimeError(f'storage lease is held by {held.get("holder")}, not {HOLDER}')
    save = getattr(svc, method)

    def _save(*a, **k):
        now = _read_marker(directory)
        if now != held:
            log.error('storage lease lost (held epoch %s, marker now epoch %s for %s); write refused',
                      held.get('epoch'), now.get('epoch'), now.get('holder'))
            raise RuntimeError('storage lease lost')
        return save(*a, **k)
    setattr(svc, method, _save)
    return held


def egress_allows(grant, host):
    """Whether ``host`` (any port) is in the egress profile (rules of delivery.rs)."""
    try:
        ip = ipaddress.ip_address(host)
    except ValueError:
        return False
    for rule in (grant or {}).get('allow', []):
        dest, _, _port = rule.rpartition(':')
        try:
            if ip in ipaddress.ip_network(dest, strict=False):
                return True
        except ValueError:
            if dest == host:
                return True
    return False


def fence_egress(svc, grant):
    fingerprint = svc._fingerprint

    async def _fingerprint(ip, mac):
        if not egress_allows(grant, ip):
            log.info('device %s outside the lan-discovery egress profile; not probed', ip)
            return legacy_ac.AutoConfigureDevice(ip=ip, mac=mac)
        return await fingerprint(ip, mac)
    svc._fingerprint = _fingerprint


def _is_local(ip):
    try:
        with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as sock:
            sock.bind((ip, 0))
        return True
    except OSError:
        return False


def skip_self(svc):
    """Leave out this controller's own announcement, as the legacy code
    does (it compares with the record it registered, which lives in the
    legacy controller): a local address on the API port."""
    probe = svc.discover_controllers
    api_port = int(os.environ.get('OZMA_API_PORT', '7380'))

    async def discover_controllers(timeout=5.0):
        found = await probe(timeout=timeout)
        return [c for c in found if not (c.get('api_port') == api_port and _is_local(c.get('host', '')))]
    svc.discover_controllers = discover_controllers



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
_tasks = []


@capability.on('register')
async def _register(request):
    global auto_configure, node_reconciler, discovery
    if auto_configure is not None:
        return
    if not LEASES:
        # ABI 1.1: the grant arrives in register, not in the environment.
        LEASES.update(leases_from_register(request))
    directory = LEASES.get('storage', {}).get('state')
    if not directory:
        raise RuntimeError('no storage lease for resource state')
    from pathlib import Path
    ac = legacy_ac.AutoConfigureManager(state=state, data_dir=Path(directory))
    held = fence_storage(ac, directory)
    fence_egress(ac, LEASES.get('egress', {}).get('lan-probes'))
    await ac.start()
    reconciler = legacy_nr.NodeReconciler(state)
    await reconciler.start()
    if 'mdns' in LEASES.get('ports', {}):
        from config import Config
        from zeroconf.asyncio import AsyncZeroconf
        svc = legacy_discovery.DiscoveryService(Config(), state)
        svc._azc = AsyncZeroconf()
        skip_self(svc)
        discovery = svc
    else:
        log.info('no mdns lease: peers/discover answers no controllers')
    auto_configure, node_reconciler = ac, reconciler
    log.info('discovery storage lease opened: %s (epoch %s)', directory, held.get('epoch'))


@capability.on('serve')
async def _serve(_request):
    # Calls to the core are accepted once the generation serves.
    _tasks.append(asyncio.ensure_future(_refresh_loop()))


async def _stop_all():
    global auto_configure, node_reconciler, discovery
    for t in _tasks:
        t.cancel()
    ac, nr, svc = auto_configure, node_reconciler, discovery
    auto_configure = node_reconciler = discovery = None
    if nr is not None:
        await nr.stop()
    if ac is not None:
        await ac.stop()
    if svc is not None and svc._azc is not None:
        await svc._azc.async_close()
    log.info('discovery stopped')


@capability.on('unregister')
async def _unregister(_request):
    await _stop_all()


async def main():
    global session
    session = await capability.connect(SOCKET, launch_handle=LAUNCH_HANDLE)
    log.info('discovery capability connected to the core (generation %s)', session.generation)
    loop = asyncio.get_running_loop()
    stop = asyncio.Event()
    import signal
    for sig in (signal.SIGTERM, signal.SIGINT):
        loop.add_signal_handler(sig, stop.set)
    closed = asyncio.ensure_future(session.wait_closed())
    waiter = asyncio.ensure_future(stop.wait())
    await asyncio.wait({closed, waiter}, return_when=asyncio.FIRST_COMPLETED)
    if not closed.done():
        await session.close()
    await _stop_all()


if __name__ == '__main__':
    logging.basicConfig(level=logging.INFO, format='%(asctime)s %(levelname)s %(name)s: %(message)s')
    asyncio.run(main())
