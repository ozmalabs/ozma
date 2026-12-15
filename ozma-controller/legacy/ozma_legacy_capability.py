#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""Run the unchanged Ozma Python controller as the ``legacy`` capability.

Started by ``ozma-controller`` (plan node B3) with ``OZMA_CAPABILITY_SOCKET``
and ``OZMA_CAPABILITY_LAUNCH_HANDLE`` in its environment::

    python ozma_legacy_capability.py --manifest M --controller-dir D [--asgi-app MOD:ATTR] -- [main.py args]

It runs ``controller/main.py``'s own ``main()``, so configuration, every
manager and background service, signal handling and the shutdown sequence
are exactly main.py's. The one substitution is ``main.uvicorn``: its
``Server.serve()`` connects to the core over the capability wire and serves
the app main.py built (wrapped in the same middleware uvicorn would add,
``Config.load()``) through the ``ozma_capability`` ASGI adapter, instead of
binding a TCP port. The core listens on the API address and forwards every
route here.

Before the app sees a request, :class:`EdgeScope` undoes what the core's edge
did for the transitional credential pass-through (removed at C1): it moves
``x-ozma-legacy-credential-*`` back to ``authorization``, ``cookie`` and
``proxy-authorization``, sets ``scope["client"]`` and ``scope["server"]``
from the TCP addresses the edge saw, and restores the raw path of requests
the edge forwarded on a tunnel path. The edge removes any client-sent
``x-ozma-legacy-*`` header, so only the core sets them.

``--asgi-app MOD:ATTR`` serves that ASGI app instead of main.py (tests).

Grid (plan node P1): ``main.GridService`` is replaced by
:class:`SwitchableGrid`, which holds no grid state and answers ``503 Grid
service not available`` (as ``build_app(grid=None)``) until the core hands
it the grid storage lease on the control path ``/_ozma/legacy/grid``. The
core does that only while core-local ``grid.implementation`` is ``legacy``,
and takes it back before another implementation starts, so grid state has
one owner. The edge refuses client requests under ``/_ozma/legacy/`` and
strips client ``x-ozma-legacy-*`` headers, so only the core reaches it.
"""
import asyncio
import importlib
import json
import logging
import os
import signal
import sys
import types
from urllib.parse import unquote

# The launch secret leaves the environment before any controller code runs:
# main.py starts child processes (ozma-drivers) that must not inherit it.
from ozma_capability import Capability, read_launch_environment
from ozma_capability import wire
from ozma_capability.asgi import AsgiAdapter, _TOO_LARGE
from ozma_capability.streams import BodyTooLarge, StreamAborted

SOCKET, LAUNCH_HANDLE = read_launch_environment()

log = logging.getLogger('ozma.legacy_capability')

# Workaround for an SDK race (to fix in B2): Session._read_loop handles the
# hello response by resolving a future and, when the core's `register` is
# already buffered behind it, reads that request before Session.start() has
# resumed to mark hello as answered, then closes the connection ("request
# before hello was answered"). Yielding to the event loop after each frame
# lets start() finish first. The core sends `register` only after the hello
# response, as the contract requires.
_read_frame = wire.read_frame


async def _read_frame_then_yield(reader):
    env = await _read_frame(reader)
    # shield() and wait_for() in Session._request take two loop turns to wake start().
    for _ in range(5):
        await asyncio.sleep(0)
    return env


wire.read_frame = _read_frame_then_yield

CARRIER = b'x-ozma-legacy-'
CREDENTIAL = b'x-ozma-legacy-credential-'
TUNNELS = ('/_ozma/legacy/ws', '/_ozma/legacy/http')
GRID_CONTROL = '/_ozma/legacy/grid'
GRID_MARKER = '.ozma-lease.json'


class SwitchableGrid:
    """``grid.GridService`` for main.py, owned by the core (see module docs).

    main.py constructs it with the name, port and data directory it would
    give ``GridService`` and calls ``start()``/``stop()``; ``start()`` does
    nothing. While the core has given it the lease, every other attribute
    is the real ``GridService``'s, built with main.py's name and port and
    the leased directory. Otherwise attribute access raises the 503 the
    handlers' ``_grid()`` raises when there is no grid.
    """

    instance = None

    def __init__(self, name='Ozma Grid', port=7381, data_dir=None):
        self.__dict__['_args'] = (name, port, data_dir)
        self.__dict__['_inner'] = None
        self.__dict__['_epoch'] = None
        SwitchableGrid.instance = self

    def __getattr__(self, name):
        inner = self.__dict__.get('_inner')
        if inner is None:
            from fastapi import HTTPException
            raise HTTPException(503, 'Grid service not available')
        return getattr(inner, name)

    async def start(self):
        log.info('grid: waiting for the core to grant the grid storage lease')

    async def stop(self):
        await self._release()

    async def _activate(self, directory, epoch):
        if self._inner is not None:
            await self._release()
        import grid as grid_module
        from pathlib import Path
        name, port, _ = self._args
        svc = grid_module.GridService(name=name, port=port, data_dir=Path(directory))
        with open(os.path.join(directory, GRID_MARKER), 'rb') as f:
            held = json.loads(f.read())
        if held.get('holder') != 'legacy' or held.get('epoch') != epoch:
            raise RuntimeError(f'lease marker {held} does not grant epoch {epoch} to legacy')
        save = svc._save

        def _save():
            with open(os.path.join(directory, GRID_MARKER), 'rb') as f:
                now = json.loads(f.read())
            if now != held:
                log.error('grid storage lease lost (held epoch %s, now %s); write refused', epoch, now)
                raise RuntimeError('grid storage lease lost')
            save()
        svc._save = _save
        await svc.start()
        self.__dict__['_inner'] = svc
        self.__dict__['_epoch'] = epoch
        log.info('grid: storage lease epoch %s granted, serving from %s', epoch, directory)

    async def _release(self):
        svc = self.__dict__.get('_inner')
        self.__dict__['_inner'] = None
        self.__dict__['_epoch'] = None
        if svc is not None:
            await svc.stop()
            log.info('grid: storage lease released')

    def status(self):
        return {'active': self.__dict__.get('_inner') is not None, 'epoch': self.__dict__.get('_epoch')}


async def grid_control(receive, send):
    body = b''
    while True:
        message = await receive()
        body += message.get('body', b'')
        if not message.get('more_body'):
            break
    request = json.loads(body or b'{}')
    switch = SwitchableGrid.instance
    status, out = 200, {'active': False, 'epoch': None, 'present': switch is not None}
    try:
        if switch is not None:
            if request.get('own') is True:
                await switch._activate(request['dir'], request['epoch'])
            elif request.get('own') is False:
                await switch._release()
            out = {**switch.status(), 'present': True}
    except Exception as error:  # noqa: BLE001 - reported to the core
        log.exception('grid control failed')
        status, out = 500, {'error': str(error), **(switch.status() if switch else {})}
    payload = json.dumps(out).encode()
    await send({'type': 'http.response.start', 'status': status,
                'headers': [(b'content-type', b'application/json')]})
    await send({'type': 'http.response.body', 'body': payload})


def restore_scope(scope):
    """The ASGI scope as uvicorn would have built it for the original request."""
    headers, credentials, meta = [], [], {}
    for name, value in scope['headers']:
        if name.startswith(CREDENTIAL):
            credentials.append((name[len(CREDENTIAL):], value))
        elif name.startswith(CARRIER):
            meta[name[len(CARRIER):]] = value
        else:
            headers.append((name, value))
    scope = dict(scope)
    scope['headers'] = headers + credentials
    raw = meta.get(b'raw-path')
    if raw is not None:
        scope['raw_path'] = raw
        scope['path'] = unquote(raw.decode('latin-1'))
    host, port = meta.get(b'client-host'), meta.get(b'client-port')
    if host is not None:
        scope['client'] = (host.decode('latin-1'), int(port or b'0'))
    host, port = meta.get(b'server-host'), meta.get(b'server-port')
    if host is not None:
        scope['server'] = (host.decode('latin-1'), int(port or b'0'))
    return scope


class EdgeScope:
    """ASGI middleware: restore what the core's edge carried (see module docs)."""

    def __init__(self, app):
        self.app = app

    async def __call__(self, scope, receive, send):
        if scope['type'] == 'http' and scope['path'] == GRID_CONTROL:
            control = dict(scope['headers']).get(b'x-ozma-legacy-control')
            if control == b'grid' and dict(scope['headers']).get(b'x-ozma-legacy-raw-path') is None:
                await grid_control(receive, send)
                return
        if scope['type'] in ('http', 'websocket'):
            scope = restore_scope(scope)
            if scope['path'] in TUNNELS and scope.get('raw_path', b'').decode('latin-1') in TUNNELS:
                # A tunnel path without its carrier never comes from the edge.
                if scope['type'] == 'websocket':
                    await send({'type': 'websocket.close', 'code': 1008})
                else:
                    await send({'type': 'http.response.start', 'status': 404,
                                'headers': [(b'content-type', b'application/json')]})
                    await send({'type': 'http.response.body', 'body': b'{"detail":"Not Found"}'})
                return
        await self.app(scope, receive, send)


class LegacyAdapter(AsgiAdapter):
    """The SDK adapter, except that a response the app streams
    (``more_body=True``) is streamed from its first body message.

    The SDK buffers small chunks until 32 KiB, which holds back
    server-sent events and other slow streams (``/api/v1/nodes/{id}/serial/stream``)
    that uvicorn delivers as they are written. To upstream into the B2
    adapter; the rest of ``_http`` is the SDK's, unchanged.
    """

    async def _http(self, exchange):
        body = exchange.body_chunks()
        finished = asyncio.Event()
        body_done = False
        too_large = False
        aborted = False
        head = None
        buffer = bytearray()
        out = None

        async def receive():
            nonlocal body_done, too_large, aborted
            if not body_done:
                try:
                    chunk = await body.__anext__()
                    return {'type': 'http.request', 'body': chunk, 'more_body': True}
                except StopAsyncIteration:
                    body_done = True
                    return {'type': 'http.request', 'body': b'', 'more_body': False}
                except BodyTooLarge:
                    body_done = True
                    if exchange.responded:
                        raise
                    too_large = True
                    await exchange.respond(413, *_TOO_LARGE)
                    finished.set()
                except StreamAborted:
                    body_done = aborted = True
                    finished.set()
            await finished.wait()
            return {'type': 'http.disconnect'}

        async def send(message):
            nonlocal head, out
            if too_large or (aborted and not exchange.responded):
                return
            kind = message['type']
            if kind == 'http.response.start':
                head = (message['status'], message.get('headers', []))
                return
            if kind != 'http.response.body' or head is None:
                return
            data = message.get('body', b'')
            more = message.get('more_body', False)
            if out is None:
                buffer.extend(data)
                if not more and len(buffer) <= wire.INLINE_BODY_BYTES:
                    await exchange.respond(head[0], head[1], bytes(buffer))
                    finished.set()
                    return
                # Changed from the SDK: no buffering while more_body is set.
                out = await exchange.respond(head[0], head[1], streamed=True)
                data = bytes(buffer)
                buffer.clear()
            if data:
                await out.send_data(data)
            if not more:
                await out.close()
                finished.set()

        try:
            try:
                await self.app(self._scope(exchange, 'http'), receive, send)
            except Exception:
                if too_large:
                    return
                if aborted:
                    raise StreamAborted(exchange.request_id) from None
                raise
            if too_large:
                return
            if aborted:
                raise StreamAborted(exchange.request_id)
            if not exchange.responded:
                if head is not None and out is None:
                    await exchange.respond(head[0], head[1], bytes(buffer))
                else:
                    raise RuntimeError('ASGI application returned without a response')
            elif out is not None and not out.closed:
                raise RuntimeError('ASGI application ended a streamed response early')
            if out is not None:
                await out.flush()
        finally:
            finished.set()
            await body.aclose()


def _terminate_self():
    # main.py's own SIGTERM handler runs its shutdown sequence.
    os.kill(os.getpid(), signal.SIGTERM)


async def serve_capability(server, app, manifest_path):
    """Serve ``app`` as the legacy capability until ``server.should_exit``.

    If the core closes the connection (unregister, or the core went away),
    the controller is stopped the way SIGTERM stops it: the worker shares
    the fate of its one connection, and the core starts a new generation.
    """
    adapter = LegacyAdapter(EdgeScope(app))
    capability = Capability(manifest_path, app=adapter)
    unregistered = False

    @capability.on('unregister')
    def _unregistered(_request):
        nonlocal unregistered
        unregistered = True

    try:
        session = await capability.connect(SOCKET, launch_handle=LAUNCH_HANDLE)
    except Exception:  # noqa: BLE001 - any failure to bind ends the worker
        log.exception('legacy capability could not connect to the core')
        _terminate_self()
        return
    server.started = True
    log.info('legacy capability connected to the core (generation %s)', session.generation)
    closed = asyncio.ensure_future(session.wait_closed())
    while not server.should_exit and not closed.done():
        await asyncio.wait({closed}, timeout=0.1)
    if not closed.done():
        await session.close()
    elif not server.should_exit:
        if unregistered:
            log.info('core unregistered the legacy capability; stopping the controller')
        else:
            log.error('core closed the legacy capability connection; stopping the controller')
        _terminate_self()
    if not unregistered:
        # Lifespan shutdown, as uvicorn runs it when serve() ends.
        try:
            await adapter.shutdown()
        except Exception:  # noqa: BLE001 - shutdown errors are logged, as uvicorn does
            log.exception('application shutdown failed')


def uvicorn_shim(real_uvicorn, manifest_path):
    """A ``uvicorn`` module whose Server serves through the core."""

    class Server:
        def __init__(self, config):
            self.config = config
            self.should_exit = False
            self.force_exit = False
            self.started = False

        async def serve(self, sockets=None):
            config = self.config
            if not config.loaded:
                config.load()
            await serve_capability(self, config.loaded_app, manifest_path)

    shim = types.ModuleType('uvicorn')
    shim.__getattr__ = lambda name: getattr(real_uvicorn, name)
    shim.Config = real_uvicorn.Config
    shim.Server = Server
    return shim


def run_asgi_app(spec, manifest_path):
    module_name, _, attribute = spec.partition(':')
    app = getattr(importlib.import_module(module_name), attribute or 'app')
    server = types.SimpleNamespace(should_exit=False, started=False)

    async def main():
        loop = asyncio.get_running_loop()
        for sig in (signal.SIGINT, signal.SIGTERM):
            loop.add_signal_handler(sig, lambda: setattr(server, 'should_exit', True))
        await serve_capability(server, app, manifest_path)

    logging.basicConfig(level=logging.INFO)
    asyncio.run(main())


def parse_args(argv):
    if '--' in argv:
        index = argv.index('--')
        own, rest = argv[:index], argv[index + 1:]
    else:
        own, rest = argv, []
    options = {'--manifest': None, '--controller-dir': None, '--asgi-app': None}
    it = iter(own)
    for arg in it:
        if arg not in options:
            raise SystemExit(f'ozma_legacy_capability: unknown argument {arg}')
        options[arg] = next(it, None)
    if not options['--manifest'] or not options['--controller-dir']:
        raise SystemExit('ozma_legacy_capability: --manifest and --controller-dir are required')
    return options, rest


def main(argv=None):
    options, rest = parse_args(sys.argv[1:] if argv is None else argv)
    manifest_path = os.path.abspath(options['--manifest'])
    controller_dir = os.path.abspath(options['--controller-dir'])
    # As `python main.py` from the controller directory: cwd and sys.path[0].
    os.chdir(controller_dir)
    sys.path[0] = controller_dir
    if options['--asgi-app']:
        run_asgi_app(options['--asgi-app'], manifest_path)
        return
    sys.argv = [os.path.join(controller_dir, 'main.py'), *rest]
    import uvicorn
    controller_main = importlib.import_module('main')
    controller_main.uvicorn = uvicorn_shim(uvicorn, manifest_path)
    controller_main.GridService = SwitchableGrid
    controller_main.main()


if __name__ == '__main__':
    main()
