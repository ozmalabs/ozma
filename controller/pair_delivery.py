"""Opt-in delivery with an independent private inbox for each pinned sender."""

import asyncio
import http.client
import ipaddress
import json
import os
from pathlib import Path
import re
import threading
import time

from fastapi import APIRouter, HTTPException, Request
from fastapi.responses import JSONResponse
from starlette.concurrency import run_in_threadpool

if __package__:
    from . import federation_pair as pair
    from .pair_transport import Link
else:
    import federation_pair as pair
    from pair_transport import Link


def _state(path, default):
    try:
        return json.loads(pair._private_bytes(path, 1 << 20), object_pairs_hook=pair._unique)
    except FileNotFoundError:
        return default


def _check(condition):
    if not condition:
        raise ValueError('Invalid delivery configuration or message')


def _revoke_target(offer):
    """Only the configured receiving mesh peer can reach this target operation."""
    first, second = offer['credentials']
    conn = http.client.HTTPConnection(offer['origin'].removeprefix('http://'), timeout=3)
    try:
        conn.request('POST', '/api/v1/required-pair/revoke', headers={
            'Authorization': f'Bearer {first}', 'X-Ozma-Required-Grant': second,
        })
        response = conn.getresponse()
        _check(response.status == 200)
        body = response.read(8193)
        _check(len(body) <= 8192)
        receipt = json.loads(body, object_pairs_hook=pair._unique)
        _check(receipt == {'state': 'revoked', 'target': offer['target'],
                           'grants': [c.split('.')[0] for c in (first, second)],
                           'sessions_terminal': True} and receipt['sessions_terminal'] is True)
    finally:
        conn.close()


class Delivery:
    def __init__(self, config, slot, link):
        self.cfg = config
        self.slot = Path(slot)
        _check(self.slot.is_absolute() and pair._private_parent(self.slot))
        self.lock = threading.Lock()
        self.link = link
        self.address = (config['address'], config['port'])
        self.incoming = config['role'] == 'receive'
        self.picker = not self.incoming and bool(os.getenv('OZMA_PAIR_PICKER_SOCKET'))
        self.registered = False
        self.handoff = None
        self.inbox_identity = config['peer_sha256']
        self.state = Path(str(self.slot) + ('.inbox' if self.incoming else '.delivery'))

    @classmethod
    def configured(cls):
        path = os.getenv('OZMA_PAIR_DELIVERY_CONFIG')
        if not path:
            return None
        cfg = json.loads(pair._private_bytes(path, 16384), object_pairs_hook=pair._unique)
        registry = os.getenv('OZMA_PAIR_RECIPIENTS')
        if registry:
            return SenderRegistry.load(cfg, Path(registry))
        return cls._from_config(cfg)

    @classmethod
    def _from_config(cls, cfg, *, slot=None):
        _check(set(cfg) == {'role', 'sender', 'recipient', 'target', 'origin', 'client',
                           'address', 'port', 'ca', 'cert', 'key', 'peer_sha256'})
        _check(cfg['role'] in ('send', 'receive') and cfg['sender'] != cfg['recipient'])
        _check(all(isinstance(cfg[k], str) and Path(cfg[k]).is_absolute() for k in ('key', 'cert', 'ca')))
        for name in ('sender', 'recipient', 'target', 'client'):
            _check(isinstance(cfg[name], str) and 0 < len(cfg[name]) <= 256 and cfg[name].isprintable())
        _check(pair._mesh_origin(cfg['origin']) and isinstance(cfg['address'], str)
               and ipaddress.IPv4Address(cfg['address']) in ipaddress.IPv4Network('10.0.0.0/8'))
        _check(type(cfg['port']) is int and 1024 <= cfg['port'] <= 65535)
        if slot is None:
            slot = os.environ['OZMA_FEDERATION_PAIR_FILE' if cfg['role'] == 'receive' else 'OZMA_PAIR_OUTBOX']
        with pair._open_private(cfg['key']):
            pass
        return cls(cfg, slot, Link(cfg['ca'], cfg['cert'], cfg['key'], cfg['peer_sha256']))

    def _valid(self, offer):
        if not offer or not all(offer.get(k) == self.cfg[k] for k in ('target', 'origin', 'client', 'recipient')):
            return False
        pin = offer.get('recipient_sha256')
        if self.incoming:
            return pin is None or pin == self.link.local_sha256
        return pin == (self.cfg['peer_sha256'] if self.registered else None)

    def _envelope(self, action, revision, expiry):
        return dict(version=1, action=action, revision=revision, expires_at=expiry,
                    sender=self.cfg['sender'], recipient=self.cfg['recipient'])

    def _queue(self, offer):
        # Bind queued work to the reviewed peer as well as to the precise file.
        identity = [self.cfg[k] for k in ('sender', 'recipient', 'peer_sha256', 'target', 'origin', 'client')]
        if self.registered:
            # Keep one ledger across registry edits. A removed recipient cannot
            # have its pending work silently reassigned to a different link.
            identity.extend([self.cfg['address'], self.cfg['port'], self.link.local_sha256])
            record = _state(self.state, {'version': 2, 'items': {}})
            if set(record) == {'peer', 'items'}:
                # Upgrade the existing single-peer ledger only after retirement.
                # Preserve every old revision and never resume old work on a new route.
                _check(isinstance(record['peer'], list) and len(record['peer']) == 6
                       and isinstance(record['items'], dict))
                for previous in record['items'].values():
                    _check(previous['state'] == 'revoked' or previous['expiry'] <= time.time())
                    previous['peer'] = record['peer']
                record.pop('peer')
                record['version'] = 2
            _check(record.get('version') == 2 and isinstance(record['items'], dict))
            for key, item in record['items'].items():
                if key == offer['revision']:
                    _check(item['peer'] == identity and item['expiry'] == offer['expires_at'])
                elif item['state'] != 'revoked':
                    _check(item['expiry'] <= time.time())
            record['items'].setdefault(offer['revision'], {
                'peer': identity, 'expiry': offer['expires_at'], 'state': 'ready',
            })
            return record
        record = _state(self.state, {'peer': identity, 'items': {}})
        _check(record['peer'] == identity and isinstance(record['items'], dict))
        for key, item in record['items'].items():
            if key != offer['revision'] and item['state'] in ('queued', 'delivered', 'withdrawing', 'revoking'):
                _check(item['expiry'] <= time.time())
        return record

    @staticmethod
    def _clear(slot, offer):
        # Called under the sender lock. Keep the checked file open through unlink.
        _check(pair._private_parent(slot))
        directory = os.open(slot.parent, os.O_DIRECTORY | os.O_NOFOLLOW)
        try:
            with pair._open_private(slot) as source:
                _check(pair.parse_offer(source.read(65537), pair._mesh_origin, expired=True) == offer)
                current = os.stat(slot.name, dir_fd=directory, follow_symlinks=False)
                _check(os.path.samestat(current, os.fstat(source.fileno())))
                os.unlink(slot.name, dir_fd=directory)
                os.fsync(directory)
        finally:
            os.close(directory)

    def status(self, action=None, expected=None):
        with self.lock:
            offer = pair._load(pair._mesh_origin, self.slot, expired=True)
            if self.incoming or not self._valid(offer):
                if action == 'clear':
                    raise HTTPException(409, 'Refresh sharing status')
                return {'available': False, 'picker': True} if self.picker else {'available': False}
            revision = offer['revision']
            record = self._queue(offer)
            item = record['items'].setdefault(revision, {'expiry': offer['expires_at'], 'state': 'ready'})
            state = item['state']
            can_clear = self.picker and (state == 'revoked' or offer['expires_at'] <= time.time())
            if action == 'clear':
                if expected != revision or not can_clear:
                    raise HTTPException(409, 'Refresh sharing status')
                self._clear(self.slot, offer)
                return {'available': False, 'picker': True}
            if item['expiry'] <= time.time() and state not in ('revoked', 'withdrawn'):
                state = 'unconfirmed' if state == 'revoking' else 'expired'
            if action:
                allowed = {'send': ('ready',), 'withdraw': ('queued', 'delivered'), 'revoke': ('delivered',)}
                if expected != revision or state not in allowed[action]:
                    raise HTTPException(409, 'Refresh sharing status')
                state = item['state'] = {'send':'queued', 'withdraw':'withdrawing', 'revoke':'revoking'}[action]
                pair._save(self.state, record)
            return dict(available=True, recipient=self.cfg['recipient'], state=state,
                        **({'peer_sha256': self.cfg['peer_sha256'], 'client': self.cfg['client']}
                           if self.registered else {}),
                        **({'can_clear': True} if can_clear else {}),
                        **{k: offer[k] for k in ('target', 'window', 'camera', 'expires_at', 'revision')})

    def dispatch(self):
        with self.lock:
            raw = pair._private_bytes(self.slot, 65536)
            offer = pair.parse_offer(raw, pair._mesh_origin)
            if not self._valid(offer):
                return
            record = self._queue(offer)
            revision = offer['revision']
            item = record['items'].get(revision)
            if not item or item['state'] not in ('queued', 'withdrawing', 'revoking'):
                return
            sending = item['state'] == 'queued'
            revoking = item['state'] == 'revoking'
            message = self._envelope('revoke' if revoking else 'offer' if sending else 'withdraw', revision, item['expiry'])
            if sending:
                message['offer'] = raw.decode()
            ack = self.link.send(self.address, message)
            if revoking:
                if ack != self._envelope('revoked', revision, item['expiry']):
                    return
                item['state'] = 'revoked'
            elif ack == self._envelope('withdrawn', revision, item['expiry']):
                item['state'] = 'withdrawn'
            elif sending and ack == self._envelope('delivered', revision, item['expiry']):
                item['state'] = 'delivered'
            else:
                return
            pair._save(self.state, record)

    def accepted(self, offer):
        state = _state(self.state, {})
        return (self._valid(offer) and state.get('current') == offer['revision']
                and state.get('revoking') != offer['revision']
                and state.get('peer') == self.inbox_identity)

    def receive(self, msg):
        with self.lock:
            rev, expiry, action = msg['revision'], msg['expires_at'], msg['action']
            _check(self.incoming and type(msg['version']) is int and type(expiry) is int
                   and time.time() < expiry <= time.time() + 1800 and re.fullmatch('[0-9a-f]{64}', rev))
            expected = self._envelope(action, rev, expiry)
            if action == 'offer':
                raw = msg['offer'].encode()
                expected['offer'] = msg['offer']
                offer = pair.parse_offer(raw, pair._mesh_origin)
                _check(self._valid(offer) and offer['revision'] == rev and offer['expires_at'] == expiry)
            _check(action in ('offer', 'withdraw', 'revoke') and msg == expected)
            state = _state(self.state, {'peer': self.inbox_identity, 'current': None, 'retired': []})
            _check(state['peer'] == self.inbox_identity)
            if action == 'revoke':
                if rev not in state.get('confirmed', []):
                    current = pair._load(pair._mesh_origin, self.slot)
                    _check(self._valid(current) and current['revision'] == rev and current['expires_at'] == expiry)
                    _check(state['current'] == rev)
                    # Fence local admission before network I/O. Retain this exact
                    # private offer for idempotent retry if the reply is lost.
                    state['revoking'] = rev
                    pair._save(self.state, state)
                    journal = Path(str(self.slot) + '.journal')
                    record = pair._read_journal(journal)
                    if record['revision'] == rev:
                        pair._cleanup(record, handoff=self.handoff)
                        pair._save(journal, record)
                    _revoke_target(current)
                    state.setdefault('confirmed', []).append(rev)
                    state['retired'].append(rev)
                    state['current'] = None
                    state.pop('revoking', None)
                    pair._save(self.state, state)
                self._retire(rev, stop=False)
                return self._envelope('revoked', rev, expiry)
            _check(state.get('revoking') != rev)
            if action == 'withdraw' or rev in state['retired']:
                if rev not in state['retired']:
                    state['retired'].append(rev)
                if state['current'] == rev:
                    state['current'] = None
                pair._save(self.state, state)
                self._retire(rev)
                return self._envelope('withdrawn', rev, expiry)
            current = pair._load(pair._mesh_origin, self.slot, expired=True)
            # A crash can leave a retired file between committing the inbox
            # tombstone and unlinking the matching private slot.
            if current and current['revision'] in state['retired']:
                self._retire(current['revision'], stop=current['revision'] not in state.get('confirmed', []))
                current = None
            if os.path.lexists(self.slot):
                _check(current and current['revision'] in (state['current'], rev))
                _check(current['revision'] == rev or current['expires_at'] <= time.time())
            if state['current'] and state['current'] != rev:
                _check(current and current['expires_at'] <= time.time())
                state['retired'].append(state['current'])
                old = state['current']
                state['current'] = None
                state.pop('revoking', None)
                pair._save(self.state, state)
                self._retire(old)
            if not current or current['revision'] != rev:
                # Preserve the exact reviewed bytes; normalize nothing on receipt.
                pair._save_bytes(self.slot, raw)
            state['current'] = rev
            pair._save(self.state, state)
            return self._envelope('delivered', rev, expiry)

    def _retire(self, revision, *, stop=True):
        journal = Path(str(self.slot) + '.journal')
        record = pair._read_journal(journal)
        current = pair._load(pair._mesh_origin, self.slot, expired=True)
        if record['revision'] == revision:
            pair._cleanup(record, handoff=self.handoff)
            if stop and current and current['revision'] == revision and record['session_id'] and not record['ended']:
                try:
                    pair._admit(current, 'stop', record['session_id'])
                except (OSError, ValueError, TypeError, KeyError, http.client.HTTPException):
                    pass  # Withdrawal acknowledges inbox removal only.
            record.update(revision=None, session_id=None, ended=False)
            record['retired'].append(revision)
            pair._save(journal, record)
        if current and current['revision'] == revision:
            self.slot.unlink()


class SenderRegistry:
    """One reviewed slot, routed by the target's pinned recipient, never by the browser."""

    incoming = False
    picker = True

    def __init__(self, routes):
        self.routes = routes
        self.slot = next(iter(routes.values())).slot
        self.lock = threading.Lock()

    @classmethod
    def load(cls, common, path):
        _check(path.is_absolute() and os.getenv('OZMA_PAIR_PICKER_SOCKET'))
        _check(set(common) == {'role', 'sender', 'target', 'origin', 'ca', 'cert', 'key'}
               and common['role'] == 'send')
        entries = json.loads(pair._private_bytes(path, 32768), object_pairs_hook=pair._unique)
        _check(isinstance(entries, list) and 1 <= len(entries) <= 32)
        routes, pins, addresses = {}, set(), set()
        for entry in entries:
            _check(isinstance(entry, dict) and set(entry) == {
                'recipient', 'client', 'address', 'port', 'peer_sha256'})
            for key in ('recipient', 'client'):
                _check(isinstance(entry[key], str) and re.fullmatch(r'[A-Za-z0-9_-][A-Za-z0-9_.-]{0,127}', entry[key]))
            name, pin, address = entry['recipient'], entry['peer_sha256'], entry['address']
            _check(isinstance(pin, str) and re.fullmatch('[0-9a-f]{64}', pin))
            _check(name not in routes and pin not in pins and address not in addresses)
            route = Delivery._from_config({**common, **entry})
            _check(pin != route.link.local_sha256)
            route.registered = True
            routes[name] = route
            pins.add(pin)
            addresses.add(address)
        return cls(routes)

    def _route(self):
        offer = pair._load(pair._mesh_origin, self.slot, expired=True)
        if not offer:
            _check(not os.path.lexists(self.slot))
            return None
        route = self.routes.get(offer.get('recipient'))
        _check(route and route._valid(offer))
        return route

    def status(self, action=None, expected=None):
        with self.lock:
            try:
                route = self._route()
                if route:
                    return route.status(action, expected)
            except (ValueError, OSError, TypeError, KeyError):
                # Never choose another peer. An expired orphan can still be
                # cleared by exact revision without contacting any endpoint.
                offer = pair._load(pair._mesh_origin, self.slot, expired=True)
                expired = offer and offer['expires_at'] <= time.time()
                if action == 'clear' and expired and expected == offer['revision']:
                    Delivery._clear(self.slot, offer)
                    return {'available': False, 'picker': True}
                if action:
                    raise HTTPException(409, 'Delivery blocked') from None
                return {'available': False, 'picker': True, 'blocked': True,
                        **({'expired_revision': offer['revision']} if expired else {})}
            if action:
                raise HTTPException(409, 'Refresh sharing status')
            return {'available': False, 'picker': True}

    def dispatch(self):
        with self.lock:
            route = self._route()
            if route:
                route.dispatch()


def configured_inboxes():
    path = os.getenv('OZMA_PAIR_INBOX_CONFIG')
    if not path:
        return {}
    _check(Path(path).is_absolute() and not os.getenv('OZMA_FEDERATION_PAIR_FILE')
           and not os.getenv('OZMA_FEDERATION_HANDOFF_FILE'))
    cfg = json.loads(pair._private_bytes(path, 32768), object_pairs_hook=pair._unique)
    _check(isinstance(cfg, dict) and set(cfg) == {
        'recipient', 'address', 'ca', 'cert', 'key', 'directory', 'senders'})
    entries = cfg.pop('senders')
    root = Path(cfg.pop('directory'))
    _check(root.is_absolute() and pair._private_parent(root / 'slot'))
    if os.getenv('OZMA_PAIR_OUTBOX'):
        _check(root.resolve() != Path(os.environ['OZMA_PAIR_OUTBOX']).parent.resolve())
    _check(isinstance(entries, list) and 1 <= len(entries) <= 8)
    services, pins, ports, origins = {}, set(), set(), set()
    for entry in entries:
        _check(isinstance(entry, dict) and set(entry) == {
            'sender', 'target', 'origin', 'client', 'port', 'peer_sha256'})
        name, pin, port = entry['sender'], entry['peer_sha256'], entry['port']
        _check(isinstance(name, str) and re.fullmatch(r'[A-Za-z0-9_-][A-Za-z0-9_.-]{0,127}', name))
        _check(isinstance(pin, str) and re.fullmatch('[0-9a-f]{64}', pin))
        _check(name not in services and pin not in pins and port not in ports
               and entry['origin'] not in origins)
        # Derive every path from the validated name, never the request URL.
        settings = dict(cfg, **entry, role='receive')
        service = Delivery._from_config(settings, slot=root / f'{name}.offer')
        _check(pin != service.link.local_sha256)
        service.handoff = root / f'{name}.handoff'
        service.inbox_identity = [name, pin, cfg['recipient'], service.link.local_sha256,
                                  entry['target'], entry['origin'], entry['client']]
        saved = _state(service.state, None)
        if saved is not None:
            _check(isinstance(saved, dict) and saved.get('peer') == service.inbox_identity)
        services[name] = service
        pins.add(pin)
        ports.add(port)
        origins.add(entry['origin'])
    return services


def _install_listeners(app, services):
    @app.on_event('startup')
    async def listen():
        bound = []
        started = []
        try:
            for service in services:
                service.server = service.link.server(service.address, service.receive)
                bound.append(service)
            for service in bound:
                service.thread = threading.Thread(target=service.server.serve_forever,
                                                  name='pair-inbox', daemon=True)
                service.thread.start()
                started.append(service)
        except BaseException:
            for service in started:
                service.server.shutdown()
                service.thread.join()
            for service in bound:
                service.server.server_close()
            raise

    @app.on_event('shutdown')
    async def close():
        def stop(service):
            service.server.shutdown()
            service.server.server_close()
            service.thread.join()
        await asyncio.gather(*(asyncio.to_thread(stop, s) for s in services))


def install_receiving(app, require_admin, legacy=None, *, origin_allowed=pair._mesh_origin):
    services = configured_inboxes()
    if not services:
        app.include_router(pair.build_router(require_admin, inbox=legacy, origin_allowed=origin_allowed))
        return
    _check(legacy is None)
    prefix = '/api/v1/federation/pair'

    @app.get(prefix)
    async def list_inboxes(request: Request):
        require_admin(request)
        return JSONResponse({'available': False, 'inboxes': [{'sender': name} for name in services]},
                            headers={'Cache-Control': 'private, no-store'})

    for name, service in services.items():
        app.include_router(pair.build_router(require_admin, inbox=service, slot=service.slot,
                                            handoff=service.handoff, prefix=f'{prefix}/inbox/{name}',
                                            origin_allowed=origin_allowed))
    _install_listeners(app, list(services.values()))


def install(app, require_admin):
    service = Delivery.configured()
    if not service:
        return None
    if service.incoming:
        _install_listeners(app, [service])
        return service

    router = APIRouter(prefix='/api/v1/federation/share')

    async def handle(request, action=None):
        require_admin(request)
        try:
            revision = None
            if action:
                _check(request.headers.get('content-type','').split(';')[0] == 'application/json')
                data = json.loads(await request.body(), object_pairs_hook=pair._unique)
                _check(isinstance(data, dict) and set(data) == {'revision'})
                revision = data['revision']
            result = await run_in_threadpool(service.status, action, revision)
        except (ValueError, KeyError, TypeError, OSError, RecursionError):
            raise HTTPException(409, 'Share unavailable') from None
        return JSONResponse(result, headers={'Cache-Control':'private, no-store'})

    @router.get('')
    async def status(request: Request):
        return await handle(request)

    @router.post('/send')
    async def send(request: Request):
        return await handle(request, 'send')

    @router.post('/withdraw')
    async def withdraw(request: Request):
        return await handle(request, 'withdraw')

    @router.post('/revoke')
    async def revoke(request: Request):
        return await handle(request, 'revoke')

    if service.picker:
        @router.post('/clear')
        async def clear(request: Request):
            return await handle(request, 'clear')

    async def pump():
        while True:
            try:
                await asyncio.to_thread(service.dispatch)
            except (OSError, ValueError, KeyError, TypeError, RuntimeError, RecursionError):
                pass  # Leave queued until acknowledgement or absolute expiry.
            await asyncio.sleep(5)

    @app.on_event('startup')
    async def start():
        service.task = asyncio.create_task(pump(), name='pair-outbox')

    @app.on_event('shutdown')
    async def stop():
        service.task.cancel()
        await asyncio.gather(service.task, return_exceptions=True)

    app.include_router(router)
    return None
