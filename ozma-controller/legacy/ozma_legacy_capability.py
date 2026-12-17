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

Before the app sees a request, :class:`EdgeScope` restores what the core's
edge carried: ``scope["client"]`` and ``scope["server"]`` from the TCP
addresses the edge saw, the raw path of requests the edge forwarded on a
tunnel path, and on the capability-credential routes only the
``authorization`` header the handler checks itself, from
``context.credential`` (ABI 1.2 route ``credential``; INT-1's
``x-ozma-legacy-credential-authorization`` carrier is retired). The edge removes any
client-sent ``x-ozma-legacy-*`` header, so only the core sets them. B3's
transitional credential pass-through is gone (INT-1): the core authenticates
every request.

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

Event bridge (B6): ``/_ozma/legacy/core`` puts events the core forwards onto
``state.events``. The core owns the node registry since INT-1, so B6's
``nodes.*`` bridge to main.py's ``AppState`` is gone; :class:`CoreRegistryShim`
makes main.py's registry a client of the core instead.

The edge refuses client requests under ``/_ozma/legacy/`` and strips client
``x-ozma-legacy-*`` headers, so only the core reaches either path.

``--core-auth`` (plan node C1; always passed since INT-1): the core
authenticates every request and forwards ``context.principal``, ``scopes``
and ``auth_method``; no user or node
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
* ``auth.is_wireguard_source`` is true only for a user principal with
  ``auth_method`` ``wireguard``, so the middleware's WireGuard branch follows
  the core (auth-disabled and WireGuard callers are user principals with
  ``auth_method`` ``none`` / ``wireguard`` and get no marker);
* a node principal is available through the SDK request context; the core's
  node bearer is never reconstructed or copied into an HTTP header in Python;
* ``IdentityProvider.validate_session_from_request`` returns the user the
  core resolved from the ``ozma_session`` cookie (``x-ozma-legacy-session-user``);
* ``users.UserManager`` reads the core-owned users file (``OZMA_CORE_USERS_FILE``)
  and re-reads it when the core replaces it, since the core serves user routes;
* the core's ``user.created`` / ``user.deleted`` events are put on
  ``AppState.events`` as the Python handlers did.

``--core-mdns`` (plan node C8, DISC-MDNS-CORE; passed when the core runs
the host's mDNS): :class:`CoreMdnsShim` makes main.py's
``discovery.DiscoveryService`` open no zeroconf socket. The core feeds the
registry from ``_ozma._udp`` and announces this controller (signed with the
controller identity); main.py's peer browser and ``discover_controllers``
(``GET /api/v1/peers/discover``) run on the core's ``mdns.browse`` and
``mdns.service_changed``, so the peer glue in main.py is unchanged.
"""
import asyncio
import contextvars
import copy
import hmac
import importlib
import json
import logging
import os
import secrets
import signal
from pathlib import Path
import sys
import time
import types
from urllib.parse import unquote

# The launch secret leaves the environment before any controller code runs:
# main.py starts child processes (ozma-drivers) that must not inherit it.
from ozma_capability import Capability, read_launch_environment
from ozma_capability import wire
from ozma_capability.asgi import AsgiAdapter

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


def disable_node_fallback(controller_main):
    """Keep the controller-wide node token inside the Rust core."""
    original = controller_main.build_app

    def build_app(*args, **kwargs):
        kwargs['node_api_token'] = ''
        return original(*args, **kwargs)

    controller_main.build_app = build_app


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


async def core_bridge(receive, send):
    """Core-only control path: ``legacy.events.put`` puts an event the core
    forwards (a split-out capability's topic the legacy event bus carried)
    onto main.py's ``state.events``. B6's ``nodes.*`` bridge is gone: the
    core owns the node registry (INT-1, :class:`CoreRegistryShim`)."""
    request = await _read_json(receive)
    method, args = request.get('method'), request.get('args') or {}
    state = LEGACY['state']
    try:
        if state is None:
            raise LookupError('unavailable', 'the legacy AppState is not built')
        if method == 'legacy.events.put':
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


def _route_credential(scope):
    """The ``authorization`` value of a credential route (ABI 1.2), from
    ``context.credential``; None elsewhere. Never logged."""
    try:
        from ozma_capability.asgi import capability_context
        credential = capability_context(scope).credential
    except (KeyError, AttributeError, TypeError):
        return None
    if credential is None or credential.source != 'header' or credential.name != 'authorization':
        return None
    return credential.value.encode('latin-1', 'replace')


def restore_scope(scope):
    """The ASGI scope as uvicorn would have built it for the original request."""
    headers, meta = [], {}
    for name, value in scope['headers']:
        if name.startswith(CARRIER):
            meta[name[len(CARRIER):]] = value
        else:
            headers.append((name, value))
    credential = _route_credential(scope)
    if credential is not None:
        headers.append((b'authorization', credential))
    scope = dict(scope)
    scope['headers'] = headers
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

    __slots__ = ('kind', 'id', 'scopes', 'marker', 'session_user', 'auth_method')

    def __init__(self, kind, principal_id, scopes, marker, session_user, auth_method=None):
        self.kind, self.id, self.scopes = kind, principal_id, scopes
        self.marker, self.session_user = marker, session_user
        self.auth_method = auth_method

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
            # A user principal with auth_method wireguard (ABI 1.1; the core
            # never sends service principals on http routes).
            return ident is not None and ident.kind == 'user' and ident.auth_method == 'wireguard'

        auth.verify_jwt = verify_jwt
        auth.is_wireguard_source = is_wireguard_source

        shim = self
        original_init = state_module.AppState.__init__

        def app_state_init(self_, *args, **kwargs):
            original_init(self_, *args, **kwargs)
            shim.app_state = self_

        state_module.AppState.__init__ = app_state_init
        self._fresh_user_manager(users.UserManager)
        import pairing
        registry_path = Path(os.environ['OZMA_CORE_MESH_REGISTRY'])
        original_mesh_init = pairing.MeshCA.__init__
        def mesh_init(self_, registry_path_arg=pairing.REGISTRY_PATH, **kwargs):
            original_mesh_init(self_, registry_path=registry_path, **kwargs)
        pairing.MeshCA.__init__ = mesh_init
        import key_store
        key_data_dir = Path(os.environ['OZMA_CORE_KEY_DATA_DIR'])
        original_key_store_init = key_store.KeyStore.__init__
        def key_store_init(self_, controller_id='', *, auth_key=None, allow_legacy=False, data_dir=None):
            original_key_store_init(self_, data_dir=Path(data_dir) if data_dir is not None else key_data_dir,
                                    controller_id=controller_id, auth_key=auth_key, allow_legacy=allow_legacy)
        key_store.KeyStore.__init__ = key_store_init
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

        original_init = cls.__init__
        original_load = cls._load

        def load_public_snapshot(self_):
            original_load(self_)
            for user in self_._users.values():
                user.password_hash = ''

        def init(self_, path):
            original_init(self_, Path(os.environ.get('OZMA_CORE_USERS_FILE', path)))
        cls._load = load_public_snapshot
        cls.__init__ = init

        for name in ('get_user', 'get_by_username', 'list_users'):
            original = getattr(cls, name)

            def read_snapshot(self_, *args, _original=original, _name=name, **kwargs):
                refresh(self_)
                result = _original(self_, *args, **kwargs)
                self_._ozma_stamp = stamp(self_._path)
                if _name == 'list_users':
                    return [copy.copy(user) for user in result]
                return copy.copy(result) if result is not None else None

            setattr(cls, name, read_snapshot)
        for name in ('has_users',):
            wrap(name)

        def core_owned(*_args, **_kwargs):
            raise PermissionError('users are owned by the Rust core')

        # The legacy worker reads the core-owned file for Python consumers;
        # it must not mutate it or make a second password-auth decision.
        for name in ('create_user', 'create_user_with_hash', 'update_user',
                     'delete_user', 'authenticate', 'set_zone', '_save'):
            setattr(cls, name, core_owned)
        original_zone = cls.zone.fget

        @property
        def zone(self_):
            refresh(self_)
            result = original_zone(self_)
            self_._ozma_stamp = stamp(self_._path)
            return copy.copy(result) if result is not None else None

        cls.zone = zone
        count = cls.user_count.fget

        def user_count(self_):
            refresh(self_)
            return count(self_)
        cls.user_count = property(user_count)


    def identity(self, scope, headers_meta):
        """The CoreIdentity for a request, or None on an auth: none route."""
        try:
            from ozma_capability.asgi import capability_context
            request = capability_context(scope)
            principal, scopes = request.principal, request.scopes
            auth_method = getattr(request, 'auth_method', None)
        except (KeyError, AttributeError):
            principal, scopes, auth_method = None, (), None
        session_user = headers_meta.get(b'session-user')
        session_user = session_user.decode('latin-1') if session_user else None
        if not principal:
            return CoreIdentity('none', '', (), None, session_user)
        kind, pid = principal.get('kind'), principal.get('id', '')
        # Auth-disabled and WireGuard callers are user principals too; only
        # a logged-in user (jwt, browser session, password) gets a marker.
        marker = secrets.token_urlsafe(32) if kind == 'user' and auth_method not in ('none', 'wireguard') else None
        return CoreIdentity(kind, pid, _expand(scopes), marker, session_user, auth_method)

    def apply(self, scope, ident):
        """Expose user markers while keeping core node credentials in the core."""
        headers = [(n, v) for n, v in scope['headers'] if n not in (b'authorization',)]
        token = None
        if ident.kind == 'user':
            token = ident.marker
        if token:
            if scope['type'] == 'websocket':
                qs = scope.get('query_string', b'')
                extra = b'token=' + token.encode()
                scope['query_string'] = qs + b'&' + extra if qs else extra
            headers.append((b'authorization', b'Bearer ' + token.encode()))
        elif ident.kind != 'node':
            # Keep route-declared capability credentials (for example the
            # component-update bearer) intact. Core node credentials are
            # represented only by the authenticated principal.
            headers.extend((n, v) for n, v in scope['headers'] if n == b'authorization')
        scope['headers'] = headers
        return scope

    async def on_user_event(self, event):
        """Route core user events to direct subscribers and legacy consumers."""
        if self.app_state is None:
            return
        # The SDK freezes event data (mappingproxy, tuples) and, from ABI 1.2
        # (sdk-b2 70e89c6), hands non-integer numbers over as Decimal; the
        # event pump json.dumps every item, and one it cannot encode ends the
        # pump. So: plain dicts and lists, Decimal as float.
        data = _plain(event.data)
        if event.topic.endswith('.user.created'):
            item = {'type': 'user.created', 'user': data.get('user')}
        else:
            item = {'type': 'user.deleted', 'user_id': data.get('user_id')}
        dispatch = getattr(self.app_state, 'core_event_dispatch', None)
        if dispatch is not None and await dispatch(item):
            from gql.subscriptions import CoreDispatchedEvent
            queued = CoreDispatchedEvent(item)
        else:
            queued = item
        self.app_state.events.put_nowait(queued)


CORE_SHIM = None

CORE_CONTRACT = 'org.ozma.controller.core'
# Fields of the core contract's nodeRegistration (nodes.upsert).
REGISTRATION_FIELDS = (
    'id', 'host', 'port', 'role', 'hw', 'fw_version', 'proto_version', 'proto_major', 'proto_minor',
    'capabilities', 'machine_class', 'display_outputs', 'vnc_host', 'vnc_port', 'stream_port', 'stream_path',
    'api_port', 'audio_type', 'audio_sink', 'audio_vban_port', 'mic_vban_port', 'capture_device',
    'camera_streams', 'frigate_host', 'frigate_port', 'seat_id', 'mesh_transports', 'mesh_quic_port',
    'mesh_quic_fingerprint', 'sunshine_port', 'vm_guest_ip', 'pci_devices',
)
# Set while ScenarioManager._activate runs after the core switched focus
# itself (focus.activate with the scenario), so set_active_node does not
# switch again.
_FOCUS_DONE = contextvars.ContextVar('ozma_core_focus_done', default=False)
# The scenario that was active before the switch, for the events
# ScenarioManager publishes (previous_id); None outside a switch.
_UNSET = object()
_PREV_SCENARIO = contextvars.ContextVar('ozma_core_prev_scenario', default=_UNSET)


def _plain(value):
    """JSON-encodable plain values from the SDK's frozen data (Decimal -> float)."""
    from decimal import Decimal
    value = _thaw(value)
    if isinstance(value, dict):
        return {k: _plain(v) for k, v in value.items()}
    if isinstance(value, list):
        return [_plain(v) for v in value]
    if isinstance(value, Decimal):
        exact_int = value == value.to_integral_value() and value.as_tuple().exponent >= 0
        return int(value) if exact_int else float(value)
    return value


class CoreRegistryShim:
    """main.py's node registry as a client of the core (INT-1/C6).

    The core's registry (C2) and focus owner (C3) are authoritative. Without
    editing ``controller/``, this patches:

    * ``state.AppState``: ``nodes`` and ``active_node_id`` are a mirror of the
      core, refreshed before every request the core forwards (so a read after
      a core write sees it) and after every core node or focus event (for
      main.py's background loops); ``add_node`` is core ``nodes.upsert``
      (source ``mdns``, or ``auto-configure`` for a directly registered
      node), ``remove_node`` is ``nodes.remove``, ``set_active_node`` is
      ``focus.activate``; ``NodeInfo.api_token`` stays empty and the token
      setters do nothing (the core owns node tokens and serves token routes);
    * ``node_tokens.NodeTokenStore``: an empty compatibility facade; this
      capability process neither loads nor writes the core-owned token file;
    * ``scenarios.ScenarioManager``: activation calls ``focus.activate
      {node_id, scenario_id}`` (or ``focus.set_scenario`` for a scenario
      with no bound node) first; ``not_found`` answers 409
      ``scenario_node_offline`` and changes nothing (D5); ``active_id`` is
      the core's ``focus.active.scenario_id``;
    * core events (``node.*``, ``seat.*``, ``focus.changed``) go on
      ``AppState.events`` as ``{"type": <core topic>, ...}`` frames (A1 topic
      names).
    """

    def __init__(self):
        self.session = None
        self.app_state = None
        self.scenario_id = None
        self._lock = None
        self._requested = 0
        self._synced = 0
        self._pending = []
        self._boot_scenario = None

    # ── Core calls ──────────────────────────────────────────────────────────

    async def call(self, method, args=None):
        if self.session is None:
            from ozma_capability.faults import Fault
            raise Fault('unavailable', 'the legacy capability is not connected to the core')
        result = await self.session.call(CORE_CONTRACT, 1, method, args or {})
        return _plain(result)

    async def node_http(self, node_id, method, path, *, port='api', headers=None,
                        body=None, timeout=5.0):
        """Call a registered node through the core-owned node gateway.

        This is intentionally an inline, bounded request API. Media and other
        large or long-lived responses must use a scoped credential handle or
        the core edge-forward path instead of being buffered here.
        """
        from core_node_http import request
        return await request(self.call, node_id, method, path, port=port,
                             headers=headers, body=body, timeout=timeout)

    async def node_gateway_request(self, node_id, method, path, *, path_prefix,
                                   purpose, timeout=5.0, body=None, headers=None):
        """Fetch a large response through a one-use core-scoped node handle."""
        from core_node_http import gateway_request
        return await gateway_request(
            self.call, node_id, method, path, path_prefix=path_prefix,
            purpose=purpose, timeout=timeout, body=body, headers=headers,
        )

    async def attach(self, session):
        """Connected: replay what main.py did before, then mirror the core."""
        self.session = session
        if self.app_state is not None:
            self.app_state.core_node_http = self.node_http
            self.app_state.core_node_gateway_request = self.node_gateway_request
        pending, self._pending = self._pending, []
        for method, args in pending:
            try:
                await self.call(method, args)
            except Exception:  # noqa: BLE001 - logged, the mirror shows the outcome
                log.exception('core %s from before the connection failed', method)
        await self.fresh()
        boot, self._boot_scenario = self._boot_scenario, None
        if boot is not None and self.scenario_id is None:
            scenario_id, node_id = boot
            try:
                if node_id:
                    await self.call('focus.activate', {'node_id': node_id, 'scenario_id': scenario_id})
                else:
                    await self.call('focus.set_scenario', {'scenario_id': scenario_id})
            except Exception as error:  # noqa: BLE001 - the default scenario's node may be offline
                log.warning("default scenario '%s' not recorded in the core: %s", scenario_id, error)
            await self.fresh()

    async def write(self, method, args):
        """A registry write: to the core, or queued until it is connected."""
        if self.session is None:
            self._pending.append((method, args))
            return None
        result = await self.call(method, args)
        await self.fresh()
        return result

    async def fresh(self):
        """Mirror core node and focus views after this call started."""
        if self.session is None or self.app_state is None:
            return
        if self._lock is None:
            self._lock = asyncio.Lock()
        self._requested += 1
        mine = self._requested
        async with self._lock:
            if self._synced >= mine:
                return
            target = self._requested
            # Public node views retain the legacy presentation host, so use
            # registered_host to reconstruct NodeInfo's routing host.
            snap = await self.call('nodes.list')
            focus = await self.call('focus.active')
            snap['scenario_id'] = focus.get('scenario_id')
            self._apply(snap)
            self._synced = target

    def _apply(self, snap):
        import dataclasses
        import state as state_module
        st = self.app_state
        st.core_node_http = self.node_http
        st.core_node_gateway_request = self.node_gateway_request
        # Direct-Python rollback owns the controller fallback token. The
        # capability must never reconstruct node bearer headers, even if a
        # caller accidentally reaches its rollback HTTP branch.
        st.node_api_token = ''
        fields = {f.name for f in dataclasses.fields(state_module.NodeInfo)}
        mirror = {}
        for record in snap.get('nodes') or []:
            normalized = dict(record)
            normalized['host'] = record.get('registered_host', record.get('host', ''))
            kwargs = {k: v for k, v in normalized.items() if k in fields}
            # The core snapshot has no credential fields. Never rehydrate a
            # node token from Python's read-only compatibility store into the
            # general NodeInfo object graph; all capability-mode node HTTP
            # goes through the core adapters installed above.
            kwargs['api_token'] = ''
            node = st.nodes.get(record['id'])
            if node is None:
                node = state_module.NodeInfo(**kwargs)
            else:
                for k, v in kwargs.items():
                    setattr(node, k, v)
            mirror[node.id] = node
        added = [n for i, n in mirror.items() if i not in st.nodes]
        removed = [i for i in st.nodes if i not in mirror]
        previous = st.active_node_id
        st.nodes.clear()
        st.nodes.update(mirror)
        st.active_node_id = snap.get('active_node_id')
        self.scenario_id = snap.get('scenario_id')
        if not (added or removed or previous != st.active_node_id):
            return
        # What AppState's own mutators did after a change (routing graph).
        try:
            for node in added:
                st._graph_builder.apply_node_added(node, st)
            for node_id in removed:
                st._graph_builder.apply_node_removed(node_id)
            if previous != st.active_node_id:
                st._graph_builder.rebuild(st)
            st._graph_builder.seed_measurements(st.measurement_store)
            st.pipeline_cache.invalidate()
        except Exception:  # noqa: BLE001 - observational graph only
            log.exception('routing graph update after a core registry change failed')

    async def on_core_event(self, event):
        """Forward core lifecycle frames and route node/focus events to GraphQL."""
        st = self.app_state
        if st is None:
            return
        frame = {'type': event.topic}
        frame.update(_plain(event.data))
        dispatch = getattr(st, 'core_event_dispatch', None)
        if dispatch is not None and await dispatch(frame):
            from gql.subscriptions import CoreDispatchedEvent
            queued = CoreDispatchedEvent(frame)
        else:
            queued = frame
        st.events.put_nowait(queued)
        if (
            event.topic.startswith('org.ozma.controller.core.node.')
            or '.seat.' in event.topic
            or event.topic.endswith('.focus.changed')
        ) and not event.topic.endswith('.node.heartbeat'):
            asyncio.ensure_future(self._fresh_logged())

    async def _fresh_logged(self):
        try:
            await self.fresh()
        except Exception:  # noqa: BLE001 - the next request retries
            log.exception('mirroring the core node registry failed')

    # ── Patches ─────────────────────────────────────────────────────────────

    def install(self):
        """Patch the controller modules; a no-op without them (edge tests)."""
        try:
            import node_tokens
            import scenarios
            import state as state_module
        except ImportError:
            log.warning('core registry shim: controller modules not importable; not installed')
            return
        shim = self
        cls = state_module.AppState
        original_init = cls.__init__

        def app_state_init(self_, *args, **kwargs):
            original_init(self_, *args, **kwargs)
            shim.app_state = self_
            LEGACY['state'] = self_

        async def add_node(self_, node):
            fields = {}
            for k in REGISTRATION_FIELDS:
                v = getattr(node, k, None)
                if v is None:
                    continue
                fields[k] = list(v) if isinstance(v, (list, tuple, set)) else v
            source = 'auto-configure' if getattr(node, 'direct_registered', False) else 'mdns'
            await shim.write('nodes.upsert', {'node': fields, 'source': source})

        async def remove_node(self_, node_id, *, forget_token=False):
            await shim.write('nodes.remove', {'node_id': node_id, 'forget_token': bool(forget_token)})

        async def set_active_node(self_, node_id):
            if _FOCUS_DONE.get():
                return
            from ozma_capability.faults import Fault
            try:
                await shim.call('focus.activate', {'node_id': node_id})
            except Fault as error:
                if error.fault == 'not_found':
                    raise KeyError(f'Unknown node: {node_id}') from None
                raise
            await shim.fresh()

        def token_setter(name):
            def setter(self_, node_id, *args, **kwargs):
                log.warning('AppState.%s(%s) ignored: the core owns node tokens', name, node_id)
                return False
            setter.__name__ = name
            return setter

        cls.__init__ = app_state_init
        cls.add_node = add_node
        cls.remove_node = remove_node
        cls.set_active_node = set_active_node
        for name in ('set_node_token', 'clear_node_token', 'forget_node_token'):
            setattr(cls, name, token_setter(name))
        self._disable_node_tokens(node_tokens.NodeTokenStore)
        self._scenarios(scenarios.ScenarioManager)

    @staticmethod
    def _disable_node_tokens(store_cls):
        """Keep the Python token facade empty; credentials stay in Rust."""

        def load(self_):
            # AppState still constructs NodeTokenStore for whole-product Python
            # mode. In this worker, prevent even transient loading of the
            # core's compatibility file into the capability process.
            self_._nodes = {}
            self_._revoked = set()

        def save(self_):
            log.warning('node token store write ignored: the Rust core owns node tokens')

        def mutate(self_, *args, **kwargs):
            log.warning('node token store mutation ignored: the Rust core owns node tokens')
            return False

        store_cls._load = load
        store_cls._save = save
        store_cls.set = mutate
        store_cls.clear = mutate
        store_cls.forget = mutate

    def _scenarios(self, manager_cls):
        shim = self
        original = manager_cls._activate

        async def _activate(self_, scenario_id, announce):
            from ozma_capability.faults import Fault
            s = self_._scenarios[scenario_id]
            previous = shim.scenario_id
            if shim.session is None:
                # Before the capability connected (main.py's default scenario
                # at startup): recorded in the core once connected, unless the
                # core kept a scenario across the restart (D4).
                shim._boot_scenario = (scenario_id, s.node_id)
            else:
                try:
                    if s.node_id:
                        await shim.call('focus.activate', {'node_id': s.node_id, 'scenario_id': scenario_id})
                    else:
                        await shim.call('focus.set_scenario', {'scenario_id': scenario_id})
                except Fault as error:
                    if error.fault != 'not_found' or not s.node_id:
                        raise
                    # D5: the bound node is not registered; nothing changes and
                    # nothing is announced.
                    log.warning("Scenario '%s' bound to node '%s' which is not online", scenario_id, s.node_id)
                    if not announce:
                        return s
                    from fastapi import HTTPException
                    raise HTTPException(status_code=409, detail={
                        'code': 'scenario_node_offline',
                        'message': f"scenario '{scenario_id}' is bound to node '{s.node_id}', which is not online",
                        'scenario_id': scenario_id,
                        'node_id': s.node_id,
                    }) from None
                await shim.fresh()
            done, prev = _FOCUS_DONE.set(True), _PREV_SCENARIO.set(previous)
            try:
                return await original(self_, scenario_id, announce)
            finally:
                _FOCUS_DONE.reset(done)
                _PREV_SCENARIO.reset(prev)

        def get_active(self_):
            prev = _PREV_SCENARIO.get()
            if prev is not _UNSET:
                return prev
            if shim.session is None:
                return self_.__dict__.get('_ozma_boot_active')
            return shim.scenario_id

        def set_active(self_, value):
            # ScenarioManager writes its own copy; the core's focus is the
            # truth once connected.
            self_.__dict__['_ozma_boot_active'] = value

        manager_cls._activate = _activate
        manager_cls._active_id = property(get_active, set_active)


REGISTRY_SHIM = None


class CoreMdnsShim:
    """``discovery.DiscoveryService`` on the core's mDNS (C8, ``--core-mdns``).

    One mDNS responder per host: the core's. Without editing ``controller/``:

    * ``start``/``stop``: no ``AsyncZeroconf``, no ``_ozma._udp`` browser, no
      requery loop (the core feeds the registry, source ``mdns``, and the
      registry evicts stale nodes, NODE-LIVENESS);
    * ``announce_controller``/``withdraw_controller``: nothing (the core
      announces this controller with the legacy ID and the identity
      signature, and withdraws it at shutdown);
    * ``start_peer_browser(on_found, on_lost)``: once connected,
      ``mdns.browse {service_type: "_ozma-ctrl._tcp.local.", watch: true}``;
      each service it answers and each later ``mdns.service_changed`` of that
      type calls ``on_found`` with ``_resolve_peer``'s dict (``id``,
      ``host`` = first IPv4 address, ``api_port``, ``base_url``) or
      ``on_lost`` with the instance's first label, as ``_peer_lost`` did;
    * ``discover_controllers(timeout)``: ``mdns.browse`` with
      ``timeout_ms``, the same dicts (the core leaves out its own
      announcement).
    """

    SERVICE_TYPE = '_ozma-ctrl._tcp.local.'

    def __init__(self, registry):
        self.registry = registry
        self.on_found = None
        self.on_lost = None
        self.watching = False

    def install(self):
        try:
            import discovery
        except ImportError:
            log.warning('core mDNS shim: controller/discovery.py not importable; not installed')
            return
        shim = self
        cls = discovery.DiscoveryService

        async def start(self_):
            self_._loop = asyncio.get_running_loop()
            log.info('mDNS is served by the core (--core-mdns): DiscoveryService opens no zeroconf socket')

        async def stop(self_):
            return None

        async def announce_controller(self_, controller_id, api_port):
            log.info('controller announcement is the core\'s (signed with the controller identity); not announcing %s',
                     controller_id)

        async def withdraw_controller(self_):
            return None

        async def start_peer_browser(self_, on_found, on_lost):
            shim.on_found, shim.on_lost = on_found, on_lost
            if shim.registry.session is not None:
                await shim.watch()

        async def discover_controllers(self_, timeout=5.0):
            return await shim.discover(timeout)

        cls.start = start
        cls.stop = stop
        cls.announce_controller = announce_controller
        cls.withdraw_controller = withdraw_controller
        cls.start_peer_browser = start_peer_browser
        cls.discover_controllers = discover_controllers

    async def _browse(self, timeout_ms, watch=False):
        session = self.registry.session
        if session is None:
            from ozma_capability.faults import Fault
            raise Fault('unavailable', 'the legacy capability is not connected to the core')
        args = {'service_type': self.SERVICE_TYPE, 'timeout_ms': timeout_ms}
        if watch:
            args['watch'] = True
        result = await session.call(CORE_CONTRACT, 1, 'mdns.browse', args, timeout_ms=timeout_ms + 10000)
        return _plain(result).get('services') or []

    @staticmethod
    def peer(service):
        """``_resolve_peer``'s dict for a resolved service, or None."""
        name = service.get('instance') or ''
        ipv4 = [a for a in service.get('addresses') or [] if ':' not in a]
        if not ipv4:
            log.warning('Could not resolve address for peer %s', name)
            return None
        props = {k: (v or '') for k, v in (service.get('txt') or {}).items()}
        try:
            api_port = int(props.get('api_port', '7380'))
        except ValueError:
            log.warning('Ignoring controller %s with invalid api_port', name)
            return None
        ctrl_id = props.get('controller_id', name.split('.')[0])
        try:
            from api_origin import discovered_controller_origin

            base_url = discovered_controller_origin(props, ipv4[0], api_port)
        except ValueError as error:
            log.warning('Ignoring controller %s with invalid API origin: %s', ctrl_id, error)
            return None
        return {'id': ctrl_id, 'host': ipv4[0], 'api_port': api_port, 'base_url': base_url}

    async def watch(self):
        """Connected (or the browser started later): follow the core's browse."""
        if self.on_found is None or self.watching:
            return
        self.watching = True
        try:
            services = await self._browse(3000, watch=True)
        except Exception:  # noqa: BLE001 - later changes still arrive as events
            log.exception('core mdns.browse for peer controllers failed')
            return
        for s in services:
            await self._found(s)

    async def attach(self):
        await self.watch()

    async def _found(self, service):
        info = self.peer(service)
        if info is None or self.on_found is None:
            return
        log.info('Peer controller seen: %s @ %s:%d', info['id'], info['host'], info['api_port'])
        await self.on_found(info)

    def on_event(self, event):
        data = _plain(event.data)
        if str(data.get('service_type', '')).lower() != self.SERVICE_TYPE or self.on_found is None:
            return
        asyncio.ensure_future(self._change(data))

    async def _change(self, data):
        try:
            if data.get('change') == 'removed':
                ctrl_id = str(data.get('instance', '')).split('.')[0]
                log.info('Peer controller lost: %s', ctrl_id)
                if self.on_lost is not None:
                    await self.on_lost(ctrl_id)
            elif data.get('service'):
                await self._found(data['service'])
            else:
                log.warning('Could not resolve address for peer %s', data.get('instance'))
        except Exception:  # noqa: BLE001 - one peer change; the next one retries
            log.exception('peer controller change failed')

    async def discover(self, timeout=5.0):
        timeout_ms = max(100, min(10000, int(float(timeout) * 1000)))
        found = []
        for s in await self._browse(timeout_ms):
            info = self.peer(s)
            if info is not None:
                found.append(info)
        return found


MDNS_SHIM = None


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
            meta = {n[len(CARRIER):]: v for n, v in scope['headers'] if n.startswith(CARRIER)}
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
            if REGISTRY_SHIM is not None:
                # Read-your-writes: the core answered every earlier node or
                # focus change before this request reached us.
                await REGISTRY_SHIM._fresh_logged()
        if scope['type'] == 'http' and scope.get('method') == 'HEAD':
            send = _head_without_length(send)
        try:
            await self.app(scope, receive, send)
        finally:
            if token is not None:
                _CORE_IDENTITY.reset(token)


def _head_without_length(send):
    """A HEAD answer without ``content-length``.

    The SDK (A4.5, sdk-b2 59016d6) answers HEAD with the app's headers,
    ``content-length`` included, and no body. The core's host (B1.1, A4.4)
    refuses a ``content-length`` without a body on every connection, so each
    legacy HEAD failed with 502. Until the host takes the A4.5 rule (B1.2),
    the launcher drops the header; the edge answers with no body either way.
    """

    async def wrapped(message):
        if message.get('type') == 'http.response.start':
            message = dict(message)
            message['headers'] = [(n, v) for n, v in message.get('headers', []) if bytes(n).lower() != b'content-length']
        await send(message)
    return wrapped


class LegacyAdapter(AsgiAdapter):
    """The SDK's ASGI adapter.

    It used to override ``_http`` with a copy that streamed a response from
    its first body message (the SDK then buffered small chunks until 32 KiB,
    holding back server-sent events). The ABI 1.1+ SDK (sdk-b2 59016d6)
    streams from the first ``more_body`` message itself and also applies the
    A4.4 rules the copy lacked: a HEAD answer carries no body (the copy sent
    main.py's body and the SDK refused it, a 500 on every legacy HEAD), and
    hop-by-hop response headers are removed. So the SDK's ``_http`` is used
    unchanged.
    """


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
    for topic, major in capability.manifest.subscribes:
        if '.user.' in topic and CORE_SHIM is not None:
            capability.subscribe(topic, major)(CORE_SHIM.on_user_event)
        elif REGISTRY_SHIM is not None and (
            '.node.' in topic
            or '.seat.' in topic
            or topic.endswith('.focus.changed')
            or topic.endswith('.capability.state_changed')
        ):
            capability.subscribe(topic, major)(REGISTRY_SHIM.on_core_event)
        elif MDNS_SHIM is not None and topic.endswith('.mdns.service_changed'):
            capability.subscribe(topic, major)(MDNS_SHIM.on_event)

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
    if REGISTRY_SHIM is not None:
        try:
            await REGISTRY_SHIM.attach(session)
        except Exception:  # noqa: BLE001 - every request retries the mirror
            log.exception('mirroring the core node registry failed')
    if MDNS_SHIM is not None:
        asyncio.ensure_future(MDNS_SHIM.attach())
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
               '--core-auth': False, '--core-mdns': False}
    flags = ('--core-auth', '--core-mdns')
    it = iter(own)
    for arg in it:
        if arg not in options:
            raise SystemExit(f'ozma_legacy_capability: unknown argument {arg}')
        options[arg] = True if arg in flags else next(it, None)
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
        global CORE_SHIM, REGISTRY_SHIM
        CORE_SHIM = CoreIdentityShim()
        CORE_SHIM.install()
        REGISTRY_SHIM = CoreRegistryShim()
        REGISTRY_SHIM.install()
        if options['--core-mdns']:
            global MDNS_SHIM
            MDNS_SHIM = CoreMdnsShim(REGISTRY_SHIM)
            MDNS_SHIM.install()
    if options['--asgi-app']:
        run_asgi_app(options['--asgi-app'], manifest_path)
        return
    sys.argv = [os.path.join(controller_dir, 'main.py'), *rest]
    import uvicorn
    controller_main = importlib.import_module('main')
    if options['--core-auth']:
        disable_node_fallback(controller_main)
    controller_main.uvicorn = uvicorn_shim(uvicorn, manifest_path)
    install_standins(controller_main, json.loads(options['--split-services'] or '{}'))
    record_state(controller_main)
    controller_main.main()


if __name__ == '__main__':
    main()
