#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""Run the unchanged Ozma Python controller as the ``legacy`` capability.

Started by ``ozma-controller`` (plan node B3) with ``OZMA_CAPABILITY_SOCKET``
and ``OZMA_CAPABILITY_LAUNCH_HANDLE`` in its environment::

    python ozma_legacy_capability.py --manifest M --controller-dir D [--split-services JSON] [--asgi-app MOD:ATTR] -- [main.py args]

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

Split-out capabilities (plan nodes P1, B6): ``--split-services JSON`` is the
legacy exclusion table (``legacy/split_services.json``): per capability, the
main.py service classes to replace. Each is replaced in main.py by a
stand-in (:func:`switchable`) that records how main.py constructs it, holds
no state, and answers ``503`` with the message ``build_app`` answers when the
service is missing, until the core grants the legacy capability that
capability's leases on the control path ``/_ozma/legacy/capability``. The
core does that only while core-local
``capabilities.<id>.implementation`` is ``legacy``, and takes them back
before another implementation starts, so the capability's state has one
owner. A grant builds the real service with main.py's arguments and the
leased storage directories, checks the storage lease marker and fences the
service's save method with it, then starts it.

Registry bridge (B6): ``/_ozma/legacy/core`` runs the core contract's
``nodes.*`` on main.py's ``AppState`` for split-out capabilities (the core
does not own the node registry before the C lane), and puts events the core
forwards onto ``state.events``.

The edge refuses client requests under ``/_ozma/legacy/`` and strips client
``x-ozma-legacy-*`` headers, so only the core reaches either path.

``--core-auth`` (plan node C1, experimental): the core authenticates every
request and forwards ``context.principal`` and ``scopes``; no user or node
credential reaches this process. :class:`CoreIdentityShim` maps the forwarded
identity onto what ``controller/auth.py``'s users expect, without editing
``controller/``:

* ``auth.verify_jwt`` (and so ``api.verify_jwt``, ``graphql_api``) accepts
  only a per-request random marker that :class:`EdgeScope` puts in the
  ``authorization`` header (or the WebSocket ``token`` parameter) for a user
  principal, and returns that principal's claims (``sub`` = the user ID, or
  ``admin`` for the legacy admin; ``scopes`` expanded, since Python's
  ``has_scope`` is not hierarchical). Every real JWT is refused: the core
  already checked it, against the current user and role;
* ``auth.is_wireguard_source`` is true only for the core's WireGuard
  principal, so the middleware's WireGuard branch follows the core;
* a node principal gets ``authorization: Bearer <its token>`` from the
  controller's own token store (``controller`` → ``OZMA_NODE_API_TOKEN``), so
  the node-token handlers (``_node_bearer_identity``, clipboard sync) check
  it unchanged; the core sent only the node ID;
* ``IdentityProvider.validate_session_from_request`` returns the user the
  core resolved from the ``ozma_session`` cookie (``x-ozma-legacy-session-user``);
* ``users.UserManager`` re-reads ``users.json`` when the core replaced it,
  since the core now serves the user routes;
* the core's ``user.created`` / ``user.deleted`` events are put on
  ``AppState.events`` as the Python handlers did.
"""
import asyncio
import contextvars
import hmac
import importlib
import json
import logging
import os
import secrets
import signal
import sys
import time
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
TUNNELS = ('/_ozma/legacy/ws', '/_ozma/legacy/http', '/_ozma/legacy/ws/write', '/_ozma/legacy/http/credential',
           '/_ozma/legacy/http/read', '/_ozma/legacy/http/write', '/_ozma/legacy/http/admin', '/_ozma/legacy/grant')
CAPABILITY_CONTROL = '/_ozma/legacy/capability'
CORE_BRIDGE = '/_ozma/legacy/core'
MARKER = '.ozma-lease.json'

# capability ID -> stand-ins main.py constructed.
STANDINS = {}
# Objects of main.py the bridge needs.
LEGACY = {'state': None}


def switchable(capability, spec, real_cls):
    """A stand-in class for ``real_cls`` (see the module docs)."""

    class Standin:
        def __init__(self, *args, **kwargs):
            d = self.__dict__
            d['_args'], d['_kwargs'] = args, kwargs
            d['_inner'], d['_epochs'], d['_attrs'] = None, None, {}
            STANDINS.setdefault(capability, []).append(self)

        def __getattr__(self, name):
            inner = self.__dict__.get('_inner')
            if inner is None:
                from fastapi import HTTPException
                raise HTTPException(503, spec['unavailable'])
            return getattr(inner, name)

        def __setattr__(self, name, value):
            inner = self.__dict__.get('_inner')
            self.__dict__['_attrs'][name] = value
            if inner is not None:
                setattr(inner, name, value)

        async def start(self):
            log.info('%s: %s waits for the core to grant the %s leases', capability, real_cls.__name__, capability)

        async def stop(self):
            await self._release()

        async def _activate(self, leases):
            if self.__dict__['_inner'] is not None:
                await self._release()
            from pathlib import Path
            kwargs = dict(self.__dict__['_kwargs'])
            held = {}
            for resource, kwarg in spec.get('storage', {}).items():
                grant = leases.get(resource)
                if not grant:
                    raise RuntimeError(f'no {resource} storage lease for {real_cls.__name__}')
                directory = grant['path']
                with open(os.path.join(directory, MARKER), 'rb') as f:
                    marker = json.loads(f.read())
                if marker.get('holder') != 'legacy' or marker.get('epoch') != grant['epoch']:
                    raise RuntimeError(f'lease marker {marker} does not grant epoch {grant["epoch"]} to legacy')
                held[directory] = marker
                kwargs[kwarg] = Path(directory)
            svc = real_cls(*self.__dict__['_args'], **kwargs)
            fence = spec.get('fence')
            if fence and held:
                save = getattr(svc, fence)

                def fenced(*a, **k):
                    for directory, marker in held.items():
                        with open(os.path.join(directory, MARKER), 'rb') as f:
                            now = json.loads(f.read())
                        if now != marker:
                            log.error('%s storage lease lost (held epoch %s, now %s); write refused',
                                      capability, marker.get('epoch'), now)
                            raise RuntimeError(f'{capability} storage lease lost')
                    return save(*a, **k)
                setattr(svc, fence, fenced)
            for name, value in self.__dict__['_attrs'].items():
                setattr(svc, name, value)
            await svc.start()
            self.__dict__['_inner'] = svc
            self.__dict__['_epochs'] = {k: v.get('epoch') for k, v in leases.items()}
            log.info('%s: %s granted, leases %s', capability, real_cls.__name__, self.__dict__['_epochs'])

        async def _release(self):
            svc = self.__dict__.get('_inner')
            self.__dict__['_inner'] = None
            self.__dict__['_epochs'] = None
            if svc is not None:
                await svc.stop()
                log.info('%s: %s released', capability, real_cls.__name__)

        def _status(self):
            return self.__dict__.get('_inner') is not None, self.__dict__.get('_epochs')

    Standin.__name__ = Standin.__qualname__ = f'Switchable{real_cls.__name__}'
    return Standin


def install_standins(controller_main, table):
    """Replace main.py's service classes named in the exclusion table."""
    for capability, entry in table.items():
        for spec in entry.get('switchable', []):
            real = getattr(controller_main, spec['symbol'], None)
            if real is None:
                raise SystemExit(f'ozma_legacy_capability: main.py has no {spec["symbol"]} ({capability})')
            setattr(controller_main, spec['symbol'], switchable(capability, spec, real))
            log.info('%s: main.%s is switchable', capability, spec['symbol'])


def record_state(controller_main):
    """Keep main.py's AppState for the registry bridge."""
    real = controller_main.AppState

    class RecordedAppState(real):
        def __init__(self, *args, **kwargs):
            super().__init__(*args, **kwargs)
            LEGACY['state'] = self

    RecordedAppState.__name__ = RecordedAppState.__qualname__ = real.__name__
    controller_main.AppState = RecordedAppState


async def _read_json(receive):
    body = b''
    while True:
        message = await receive()
        body += message.get('body', b'')
        if not message.get('more_body'):
            break
    return json.loads(body or b'{}')


async def _answer(send, status, out):
    payload = json.dumps(out).encode()
    await send({'type': 'http.response.start', 'status': status,
                'headers': [(b'content-type', b'application/json')]})
    await send({'type': 'http.response.body', 'body': payload})


async def capability_control(receive, send):
    request = await _read_json(receive)
    capability = request.get('capability')
    standins = STANDINS.get(capability, [])

    def status():
        states = [s._status() for s in standins]
        active = bool(states) and all(a for a, _ in states)
        return {'present': bool(standins), 'active': active,
                'epochs': states[0][1] if states else None, 'services': len(standins)}

    code, out = 200, None
    try:
        if request.get('own') is True:
            for s in standins:
                await s._activate(request.get('leases') or {})
        elif request.get('own') is False:
            for s in standins:
                await s._release()
        out = status()
    except Exception as error:  # noqa: BLE001 - reported to the core
        log.exception('%s control failed', capability)
        for s in standins:
            try:
                await s._release()
            except Exception:  # noqa: BLE001
                log.exception('%s release after a failed grant', capability)
        code, out = 500, {'error': str(error), **status()}
    await _answer(send, code, out)


def _node_view(node, state):
    view = node.to_dict()
    view['hid_active'] = state.active_node_id == node.id
    for k in ('stream_port', 'stream_path'):
        v = getattr(node, k, None)
        if v is not None:
            view[k] = v
    return view


async def core_bridge(receive, send):
    """The core contract's nodes.* on main.py's AppState (see the module docs)."""
    request = await _read_json(receive)
    method, args = request.get('method'), request.get('args') or {}
    state = LEGACY['state']
    try:
        if state is None:
            raise LookupError('unavailable', 'the legacy registry is not built')
        if method == 'nodes.list':
            ok = {'nodes': [_node_view(n, state) for n in state.nodes.values()],
                  'active_node_id': state.active_node_id}
        elif method == 'nodes.get':
            node = state.nodes.get(args['node_id'])
            if node is None:
                raise LookupError('not_found', f'no node {args["node_id"]}')
            ok = _node_view(node, state)
        elif method == 'nodes.upsert':
            from state import NodeInfo
            fields = dict(args['node'])
            # What the legacy sources set: auto-configure registers directly.
            fields['direct_registered'] = args['source'] == 'auto-configure'
            node = NodeInfo(**fields)
            new = node.id not in state.nodes
            await state.add_node(node)
            ok = {'new': new, 'node': _node_view(state.nodes[node.id], state)}
        elif method == 'nodes.remove':
            if args['node_id'] not in state.nodes:
                raise LookupError('not_found', f'no node {args["node_id"]}')
            await state.remove_node(args['node_id'])
            ok = {}
        elif method == 'legacy.events.put':
            await state.events.put(dict(args['event']))
            ok = {}
        else:
            raise LookupError('unsupported', f'{method}')
        await _answer(send, 200, {'ok': ok})
    except LookupError as error:
        fault, message = error.args if len(error.args) == 2 else ('invalid_request', str(error))
        await _answer(send, 200, {'err': {'fault': fault, 'message': message}})
    except (TypeError, KeyError, ValueError) as error:
        await _answer(send, 200, {'err': {'fault': 'invalid_request', 'message': str(error)}})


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


class CoreIdentity:
    """The identity the core forwarded for one request."""

    __slots__ = ('kind', 'id', 'scopes', 'marker', 'session_user')

    def __init__(self, kind, principal_id, scopes, marker, session_user):
        self.kind, self.id, self.scopes = kind, principal_id, scopes
        self.marker, self.session_user = marker, session_user

    def claims(self):
        now = int(time.time())
        return {'sub': self.id, 'scopes': list(self.scopes), 'iat': now, 'exp': now + 60}


_CORE_IDENTITY = contextvars.ContextVar('ozma_core_identity', default=None)
_HIERARCHY = ('read', 'write', 'admin')


def _expand(scopes):
    """The explicit scope list Python's has_scope needs (admin ⊇ write ⊇ read)."""
    top = max((_HIERARCHY.index(s) for s in scopes if s in _HIERARCHY), default=-1)
    return _HIERARCHY[:top + 1]


def _thaw(value):
    """Plain dicts and lists from the SDK's frozen event data."""
    from collections.abc import Mapping
    if isinstance(value, Mapping):
        return {k: _thaw(v) for k, v in value.items()}
    if isinstance(value, (list, tuple)):
        return [_thaw(v) for v in value]
    return value


class CoreIdentityShim:
    """``--core-auth``: map the core's principal onto controller/auth.py (module docs)."""

    def __init__(self):
        self.app_state = None

    def install(self):
        """Patch the controller modules; a no-op without them (edge tests)."""
        try:
            import auth
            import state as state_module
            import users
        except ImportError:
            log.warning('core-auth shim: controller modules not importable; not installed')
            return

        def verify_jwt(token, public_key, expected_audience=None, expected_issuer=None):
            ident = _CORE_IDENTITY.get()
            if ident is None or ident.kind != 'user' or not ident.marker or not isinstance(token, str):
                return None
            if not hmac.compare_digest(token.encode('utf-8', 'replace'), ident.marker.encode()):
                return None
            return ident.claims()

        def is_wireguard_source(client_ip, config):
            ident = _CORE_IDENTITY.get()
            return ident is not None and ident.kind == 'service' and ident.id.startswith('wireguard:')

        auth.verify_jwt = verify_jwt
        auth.is_wireguard_source = is_wireguard_source

        shim = self
        original_init = state_module.AppState.__init__

        def app_state_init(self_, *args, **kwargs):
            original_init(self_, *args, **kwargs)
            shim.app_state = self_

        state_module.AppState.__init__ = app_state_init
        self._fresh_user_manager(users.UserManager)
        try:
            import idp
        except ImportError:  # pragma: no cover - idp is part of the controller
            return
        original_validate = idp.IdentityProvider.validate_session_from_request

        def validate_session_from_request(self_, request):
            ident = _CORE_IDENTITY.get()
            if ident is not None:
                return ident.session_user
            return original_validate(self_, request)

        idp.IdentityProvider.validate_session_from_request = validate_session_from_request

    @staticmethod
    def _fresh_user_manager(cls):
        """Re-read users.json before each use when another process replaced it."""

        def stamp(path):
            try:
                st = os.stat(path)
            except OSError:
                return None
            return (st.st_ino, st.st_size, st.st_mtime_ns)

        def refresh(self_):
            current = stamp(self_._path)
            if getattr(self_, '_ozma_stamp', None) != current or current is None:
                self_._users = {}
                self_._zone = None
                self_._load()
                self_._ozma_stamp = current

        def wrap(name):
            original = getattr(cls, name)

            def method(self_, *args, **kwargs):
                refresh(self_)
                try:
                    return original(self_, *args, **kwargs)
                finally:
                    self_._ozma_stamp = stamp(self_._path)
            method.__name__ = name
            setattr(cls, name, method)

        for name in ('get_user', 'get_by_username', 'list_users', 'has_users', 'create_user',
                     'create_user_with_hash', 'update_user', 'delete_user', 'authenticate', 'set_zone'):
            wrap(name)
        count = cls.user_count.fget

        def user_count(self_):
            refresh(self_)
            return count(self_)
        cls.user_count = property(user_count)

    def identity(self, scope, headers_meta):
        """The CoreIdentity for a request, or None on an auth: none route."""
        try:
            from ozma_capability.asgi import capability_context
            principal = capability_context(scope).principal
            scopes = capability_context(scope).scopes
        except (KeyError, AttributeError):
            principal, scopes = None, ()
        session_user = headers_meta.get(b'session-user')
        session_user = session_user.decode('latin-1') if session_user else None
        if not principal:
            return CoreIdentity('none', '', (), None, session_user)
        kind, pid = principal.get('kind'), principal.get('id', '')
        marker = secrets.token_urlsafe(32) if kind == 'user' else None
        return CoreIdentity(kind, pid, _expand(scopes), marker, session_user)

    def node_token(self, node_id):
        if node_id == 'controller':
            return os.environ.get('OZMA_NODE_API_TOKEN', '').strip()
        store = getattr(self.app_state, 'node_tokens', None)
        return store.get(node_id) if store is not None else ''

    def apply(self, scope, ident):
        """Put the credential Python's own checks look for into the scope."""
        headers = [(n, v) for n, v in scope['headers'] if n not in (b'authorization',)]
        token = None
        if ident.kind == 'user':
            token = ident.marker
        elif ident.kind == 'node':
            token = self.node_token(ident.id)
        if token:
            if scope['type'] == 'websocket':
                qs = scope.get('query_string', b'')
                extra = b'token=' + token.encode()
                scope['query_string'] = qs + b'&' + extra if qs else extra
            headers.append((b'authorization', b'Bearer ' + token.encode()))
        else:
            headers.extend((n, v) for n, v in scope['headers'] if n == b'authorization')
        scope['headers'] = headers
        return scope

    def on_user_event(self, event):
        """A core user event, put on AppState.events as the Python handlers did."""
        if self.app_state is None:
            return
        # The SDK freezes event data (mappingproxy, tuples); the event pump
        # json.dumps every item, and one it cannot encode ends the pump.
        data = _thaw(event.data)
        if event.topic.endswith('.user.created'):
            item = {'type': 'user.created', 'user': data.get('user')}
        else:
            item = {'type': 'user.deleted', 'user_id': data.get('user_id')}
        self.app_state.events.put_nowait(item)


CORE_SHIM = None


class EdgeScope:
    """ASGI middleware: restore what the core's edge carried (see module docs)."""

    def __init__(self, app):
        self.app = app

    async def __call__(self, scope, receive, send):
        if scope['type'] == 'http' and scope['path'] in (CAPABILITY_CONTROL, CORE_BRIDGE):
            headers = dict(scope['headers'])
            control = headers.get(b'x-ozma-legacy-control')
            if headers.get(b'x-ozma-legacy-raw-path') is None:
                if control == b'capability' and scope['path'] == CAPABILITY_CONTROL:
                    await capability_control(receive, send)
                    return
                if control == b'core' and scope['path'] == CORE_BRIDGE:
                    await core_bridge(receive, send)
                    return
        token = None
        if scope['type'] in ('http', 'websocket'):
            meta = {n[len(CARRIER):]: v for n, v in scope['headers']
                    if n.startswith(CARRIER) and not n.startswith(CREDENTIAL)}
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
            if CORE_SHIM is not None:
                ident = CORE_SHIM.identity(scope, meta)
                scope = CORE_SHIM.apply(scope, ident)
                token = _CORE_IDENTITY.set(ident)
        try:
            await self.app(scope, receive, send)
        finally:
            if token is not None:
                _CORE_IDENTITY.reset(token)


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
    if CORE_SHIM is not None:
        for topic, major in capability.manifest.subscribes:
            capability.subscribe(topic, major)(CORE_SHIM.on_user_event)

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
    options = {'--manifest': None, '--controller-dir': None, '--asgi-app': None, '--split-services': None,
               '--core-auth': False}
    it = iter(own)
    for arg in it:
        if arg not in options:
            raise SystemExit(f'ozma_legacy_capability: unknown argument {arg}')
        options[arg] = True if arg == '--core-auth' else next(it, None)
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
    if options['--core-auth']:
        global CORE_SHIM
        CORE_SHIM = CoreIdentityShim()
        CORE_SHIM.install()
    if options['--asgi-app']:
        run_asgi_app(options['--asgi-app'], manifest_path)
        return
    sys.argv = [os.path.join(controller_dir, 'main.py'), *rest]
    import uvicorn
    controller_main = importlib.import_module('main')
    controller_main.uvicorn = uvicorn_shim(uvicorn, manifest_path)
    install_standins(controller_main, json.loads(options['--split-services'] or '{}'))
    record_state(controller_main)
    controller_main.main()


if __name__ == '__main__':
    main()
