import hashlib
from concurrent.futures import ThreadPoolExecutor
import json
import time
import socket
import ssl
import struct
import subprocess
from contextlib import contextmanager
from threading import Thread
from unittest.mock import Mock

import pytest
from fastapi import FastAPI, HTTPException
from fastapi.testclient import TestClient

try:
    from controller import pair_transport as transport
    from controller import pair_delivery as delivery
except ModuleNotFoundError:
    import pair_transport as transport
    import pair_delivery as delivery


@pytest.fixture(scope='module')
def identities(tmp_path_factory):
    root = tmp_path_factory.mktemp('pair-tls')

    def openssl(*args):
        subprocess.run(['openssl', *args], cwd=root, capture_output=True, check=True)

    options = ['-newkey', 'ec', '-pkeyopt', 'ec_paramgen_curve:P-256', '-nodes']
    openssl('req', '-x509', *options, '-subj', '/CN=Pair CA', '-days', '1',
            '-addext', 'basicConstraints=critical,CA:TRUE', '-keyout', 'ca.key', '-out', 'ca.pem')
    pins = {}
    for name in ('alice', 'bob', 'carol', 'other'):
        openssl('req', '-new', *options, '-subj', f'/CN={name}', '-keyout', f'{name}.key',
                '-out', 'leaf.csr')
        openssl('x509', '-req', '-in', 'leaf.csr', '-CA', 'ca.pem', '-CAkey', 'ca.key',
                '-CAcreateserial', '-days', '1', '-out', f'{name}.pem')
        der = ssl.PEM_cert_to_DER_cert((root / f'{name}.pem').read_text())
        pins[name] = hashlib.sha256(der).hexdigest()

    def make(name, peer):
        return transport.Link(str(root / 'ca.pem'), str(root / f'{name}.pem'),
                              str(root / f'{name}.key'), pins[peer])

    make.root = root
    make.pins = pins
    return make


@contextmanager
def running(link, handler):
    with link.server(('127.0.0.1', 0), handler) as server:
        thread = Thread(target=server.serve_forever, args=(0.01,))
        thread.start()
        try:
            yield server.server_address
        finally:
            server.shutdown()
            thread.join()


@pytest.fixture
def peers(tmp_path, identities, monkeypatch):
    monkeypatch.delenv('OZMA_PAIR_PICKER_SOCKET', raising=False)
    tmp_path.chmod(0o700)
    origin = 'http://10.1.2.3:17385'
    cfg = dict(target='lab', client='viewer', origin=origin, sender='alice', recipient='bob',
               port=0, address='127.0.0.1', peer_sha256='a'*64)
    offer = dict(target='lab', client='viewer', origin=origin, recipient='bob',
                 window='window', camera='camera', expires_at=int(time.time())+300,
                 credentials=['first.testOnly', 'second.testOnly'])
    outbox, inbox = tmp_path/'out', tmp_path/'in'
    delivery.pair._save(outbox, offer)
    monkeypatch.setenv('OZMA_FEDERATION_PAIR_FILE',str(inbox))
    alice = delivery.Delivery(dict(cfg,role='send'), outbox, identities('alice','bob'))
    bob = delivery.Delivery(dict(cfg,role='receive'), inbox, identities('bob','alice'))
    return alice, bob


def test_delivery_lost_ack_restart_and_withdrawal(peers):
    alice, bob = peers
    review = alice.status()
    assert 'testOnly' not in json.dumps(review)
    rev = review['revision']
    alice.status('send', rev)
    with running(bob.link, bob.receive) as address:
        alice.address = address
        raw = alice.slot.read_text()
        msg = dict(alice._envelope('offer',rev,review['expires_at']),offer=raw)
        alice.link.send(address,msg)  # drop the acknowledgement
        assert alice.status()['state'] == 'queued'
        resumed = delivery.Delivery(alice.cfg,alice.slot,alice.link)
        resumed.address = address
        resumed.dispatch()
        assert resumed.status()['state'] == 'delivered'
        assert bob.slot.read_text() == raw
        app = FastAPI()
        app.include_router(delivery.pair.build_router(lambda _: None, inbox=bob))
        with TestClient(app) as client:
            assert client.get('/api/v1/federation/pair').json()['state'] == 'offered'
            resumed.status('withdraw',rev)
            resumed.dispatch()
            assert resumed.status()['state'] == 'withdrawn'
            assert not bob.slot.exists()
            assert alice.link.send(address,msg)['action'] == 'withdrawn'
            assert not client.get('/api/v1/federation/pair').json()['available']
        for path in (alice.state,bob.state):
            assert 'testOnly' not in path.read_text()
            assert path.stat().st_mode & 0o777 == 0o600


def test_withdrawal_before_delivery_is_terminal(peers):
    alice,bob = peers
    info = alice.status()
    msg = alice._envelope('withdraw',info['revision'],info['expires_at'])
    assert bob.receive(msg)['action'] == 'withdrawn'
    restarted = delivery.Delivery(bob.cfg,bob.slot,bob.link)
    assert restarted.receive(dict(msg,action='offer',offer=alice.slot.read_text()))['action'] == 'withdrawn'
    assert not bob.slot.exists()


def test_withdraw_active_session_cleans_handoff_even_if_target_unreachable(peers, monkeypatch):
    alice, bob = peers
    path = bob.slot.parent / 'handoff'
    monkeypatch.setenv('OZMA_FEDERATION_HANDOFF_FILE', str(path))
    rev = alice.status()['revision']
    alice.status('send', rev)
    app = FastAPI()
    app.include_router(delivery.pair.build_router(lambda _: None, inbox=bob))
    admit = Mock(side_effect=[('s1', 'pending', {}), ('s1', 'approved', {}),
                              ('s1', 'active', {'offer': {'session_id':'s1', 'token':'private'},
                                                'transport': {'type':'fixture'}}), TimeoutError()])
    monkeypatch.setattr(delivery.pair, '_admit', admit)
    base = '/api/v1/federation/pair'
    with running(bob.link, bob.receive) as address, TestClient(app) as client:
        alice.address = address
        alice.dispatch()
        assert client.get(base).json()['state'] == 'offered'
        assert not admit.called
        assert client.post(base+'/request', json={'revision':rev}).json()['state'] == 'pending'
        assert client.get(base).json()['state'] == 'approved'
        assert client.post(base+'/start', json={'revision':rev}).json()['state'] == 'active'
        assert path.exists()
        alice.status('withdraw', rev)
        alice.dispatch()
        assert admit.call_args.args[1:] == ('stop','s1')
        assert not path.exists() and not bob.slot.exists()
        assert alice.status()['state'] == 'withdrawn'
        assert not client.get(base).json()['available']


def test_target_binding_and_outbox_rotation(peers):
    alice, bob = peers
    info = alice.status()
    alice.status('send', info['revision'])
    raw = alice.slot.read_bytes()
    delivery.pair._save(alice.slot,{**json.loads(raw), 'recipient':'carol'})
    assert not alice.status()['available']
    delivery.pair._save_bytes(alice.slot, raw + b'\n')
    with pytest.raises(ValueError):
        alice.dispatch()
    assert not bob.slot.exists()


@pytest.mark.parametrize('bad', [{'sender':'unknown'}, {'recipient':'other'}, {'version':2},
                                 {'expires_at':1}, {'revision':'f'*64}, {'extra':'field'}])
def test_reject_misbound_envelope(peers,bad):
    alice,bob = peers
    info = alice.status()
    msg = alice._envelope('offer',info['revision'],info['expires_at'])
    with pytest.raises(ValueError):
        bob.receive({**msg,'offer':alice.slot.read_text(),**bad})
    assert not bob.slot.exists()


def test_sender_api_requires_review_and_admin(peers,monkeypatch):
    alice,_ = peers
    monkeypatch.setattr(delivery.Delivery,'configured',lambda: alice)
    def admin(req):
        if 'authorization' not in req.headers:
            raise HTTPException(403)
    app = FastAPI()
    delivery.install(app,admin)
    base = '/api/v1/federation/share'
    with TestClient(app) as client:
        assert client.get(base).status_code == 403
        client.headers['authorization'] = 'test'
        info = client.get(base).json()
        assert 'credentials' not in info
        assert 'can_clear' not in info
        assert client.post(base+'/clear',json={'revision':info['revision']}).status_code == 404
        assert client.post(base+'/send',json={'revision':'old'}).status_code == 409
        assert client.post(base+'/send',json={'revision':info['revision']}).json()['state'] == 'queued'
        assert client.post(base+'/withdraw',json={'revision':info['revision']}).json()['state'] == 'withdrawing'


def test_picker_clear_withdrawn_only_after_expiry(peers, monkeypatch):
    sender, bob = peers
    monkeypatch.setenv('OZMA_PAIR_PICKER_SOCKET', '/picker.sock')
    alice = delivery.Delivery(sender.cfg, sender.slot, sender.link)
    monkeypatch.setattr(delivery.Delivery, 'configured', lambda: alice)
    def admin(req):
        if 'authorization' not in req.headers:
            raise HTTPException(403)
    app = FastAPI()
    delivery.install(app, admin)
    base = '/api/v1/federation/share'
    info = alice.status()
    body = {'revision': info['revision']}
    with TestClient(app) as client, running(bob.link, bob.receive) as address:
        alice.address = address
        assert client.post(base+'/clear', json=body).status_code == 403
        client.headers['authorization'] = 'test'
        assert client.post(base+'/clear', json=body).status_code == 409
        alice.status('send', info['revision'])
        alice.status('withdraw', info['revision'])
        alice.dispatch()
        assert alice.status()['state'] == 'withdrawn'
        history = alice.state.read_bytes()
        assert not client.get(base).json().get('can_clear')
        assert client.post(base+'/clear', json=body).status_code == 409
        monkeypatch.setattr(time, 'time', lambda: info['expires_at'])
        assert client.get(base).json()['can_clear'] is True
        assert client.post(base+'/clear', json={'revision': 'old'}).status_code == 409
        assert client.post(base+'/clear', json=dict(body, extra=True)).status_code == 409
        alice.slot.chmod(0o644)
        assert client.post(base+'/clear', json=body).status_code == 409
        alice.slot.chmod(0o600)
        sync = Mock(wraps=delivery.os.fsync)
        monkeypatch.setattr(delivery.os, 'fsync', sync)
        empty = {'available': False, 'picker': True}
        assert client.post(base+'/clear', json=body).json() == empty
        sync.assert_called_once()
        assert not alice.slot.exists() and alice.state.read_bytes() == history
        assert client.get(base).json() == empty
        assert client.post(base+'/clear', json=body).status_code == 409
        assert sender.status() == {'available': False}


def test_picker_rechecks_current_file_before_clear(peers, monkeypatch):
    sender, _ = peers
    monkeypatch.setenv('OZMA_PAIR_PICKER_SOCKET', '/picker.sock')
    alice = delivery.Delivery(sender.cfg, sender.slot, sender.link)
    info = alice.status()
    monkeypatch.setattr(time, 'time', lambda: info['expires_at'])
    replacement = alice.slot.read_bytes() + b'\n'
    queue = alice._queue
    def rotate(offer):
        assert alice.lock.locked()
        delivery.pair._save_bytes(alice.slot, replacement)
        return queue(offer)
    monkeypatch.setattr(alice, '_queue', rotate)
    with pytest.raises(ValueError):
        alice.status('clear', info['revision'])
    assert alice.slot.read_bytes() == replacement


def test_receiver_lifespan_handles_pinned_tls(peers,monkeypatch):
    alice, bob = peers
    monkeypatch.setattr(delivery.Delivery, 'configured', lambda: bob)
    app = FastAPI()
    inbox = delivery.install(app, lambda _: None)
    app.include_router(delivery.pair.build_router(lambda _: None, inbox=inbox))
    with TestClient(app) as client:
        alice.address = bob.server.server_address
        rev = alice.status()['revision']
        alice.status('send', rev)
        alice.dispatch()
        assert client.get('/api/v1/federation/pair').json()['revision'] == rev
    assert not bob.thread.is_alive()


def test_revoke_requires_target_receipt_and_survives_lost_ack(peers, monkeypatch):
    alice, bob = peers
    rev = alice.status()['revision']
    alice.status('send', rev)
    conn = Mock()
    monkeypatch.setattr(delivery.http.client, 'HTTPConnection', Mock(return_value=conn))
    receipt = dict(state='revoked', target='lab', grants=['first', 'second'], sessions_terminal=True)

    def reply(body):
        response = Mock(status=200)
        response.read.return_value = json.dumps(body).encode()
        return response

    conn.getresponse.side_effect = [TimeoutError(), reply(dict(receipt, target='other')),
                                    reply(dict(receipt, grants=['second','first'])),
                                    reply(dict(receipt, sessions_terminal=False)), reply(receipt)]
    with running(bob.link, bob.receive) as address:
        alice.address = address
        alice.dispatch()
        alice.status('revoke', rev)
        for _ in range(4):
            with pytest.raises(OSError):
                alice.dispatch()
            assert alice.status()['state'] == 'revoking'
            assert not bob.accepted(delivery.pair._load(delivery.pair._mesh_origin, bob.slot))
        msg = alice._envelope('revoke', rev, alice.status()['expires_at'])
        alice.link.send(address, msg)  # receipt lost before sender recorded it
        assert not bob.slot.exists()
    receiver = delivery.Delivery(bob.cfg, bob.slot, bob.link)
    with running(receiver.link, receiver.receive) as address:
        alice.address = address
        alice.dispatch()
        assert alice.status()['state'] == 'revoked'
        assert conn.getresponse.call_count == 5
        assert conn.request.call_args.args == ('POST', '/api/v1/required-pair/revoke')
        assert 'testOnly' not in bob.state.read_text()
        assert 'can_clear' not in alice.status()
        monkeypatch.setenv('OZMA_PAIR_PICKER_SOCKET', '/picker.sock')
        picker = delivery.Delivery(alice.cfg, alice.slot, alice.link)
        assert picker.status()['can_clear'] is True
        history = alice.state.read_bytes()
        picker.status('clear', rev)
        assert not alice.slot.exists() and alice.state.read_bytes() == history


def test_pending_revoke_expires_without_false_confirmation(peers, monkeypatch):
    alice, bob = peers
    info = alice.status()
    with running(bob.link, bob.receive) as address:
        alice.address = address
        alice.status('send', info['revision'])
        alice.dispatch()
        alice.status('revoke', info['revision'])
        monkeypatch.setattr(time, 'time', lambda: info['expires_at'])
        alice.dispatch()
        assert alice.status()['state'] == 'unconfirmed'


def test_retired_slot_cleanup_after_crash(peers):
    alice, bob = peers
    info = alice.status()
    def deliver():
        review = alice.status()
        msg = alice._envelope('offer', review['revision'], review['expires_at'])
        return bob.receive(dict(msg, offer=alice.slot.read_text()))
    deliver()
    old = bob.slot.read_bytes()
    bob.receive(alice._envelope('withdraw', info['revision'], info['expires_at']))
    delivery.pair._save_bytes(bob.slot, old)
    delivery.pair._save(alice.slot, dict(json.loads(old), camera='replacement'))
    assert deliver()['action'] == 'delivered'
    assert bob.slot.read_bytes() == alice.slot.read_bytes()


@pytest.fixture
def directory(tmp_path, identities, monkeypatch):
    tmp_path.chmod(0o700)
    root = identities.root
    config = dict(role='send', sender='alice', target='lab', origin='http://10.0.0.1:17385',
                  ca=str(root/'ca.pem'), cert=str(root/'alice.pem'), key=str(root/'alice.key'))
    entries = [dict(recipient=name, client=name+'-client', peer_sha256=identities.pins[name],
                    address=f'10.0.0.{i}', port=17400) for i, name in enumerate(('bob', 'carol'), 2)]
    delivery.pair._save(tmp_path/'config', config)
    delivery.pair._save(tmp_path/'registry', entries)
    for key, filename in [('OZMA_PAIR_DELIVERY_CONFIG', 'config'), ('OZMA_PAIR_RECIPIENTS', 'registry'),
                          ('OZMA_PAIR_PICKER_SOCKET', 'picker.sock'), ('OZMA_PAIR_OUTBOX', 'out')]:
        monkeypatch.setenv(key, str(tmp_path/filename))
    return entries


def registry_offer(entry):
    return dict(target='lab', origin='http://10.0.0.1:17385', client=entry['client'],
                recipient=entry['recipient'], recipient_sha256=entry['peer_sha256'],
                window='selected-window', camera='isolated:/dev/video5',
                expires_at=int(time.time())+300, credentials=['first.testOnly', 'second.testOnly'])


def test_three_installations_retry_and_switch(directory, tmp_path, identities, monkeypatch):
    alice = delivery.Delivery.configured()
    receivers = {}
    for name, route in alice.routes.items():
        cfg = dict(route.cfg, role='receive', peer_sha256=identities.pins['alice'])
        receivers[name] = delivery.Delivery(cfg, tmp_path/name, identities(name, 'alice'))
    bob, carol = receivers.values()
    with running(bob.link, bob.receive) as b, running(carol.link, carol.receive) as c:
        delivery.pair._save(alice.slot, registry_offer(directory[0]))
        review = alice.status()
        assert review['peer_sha256'] == identities.pins['bob']
        assert review['client'] == 'bob-client' and 'testOnly' not in json.dumps(review)
        rev = review['revision']
        alice.status('send', rev)
        alice.routes['bob'].address = c  # incorrect routing must fail before offer upload
        with pytest.raises(ssl.SSLError):
            alice.dispatch()
        assert not bob.slot.exists() and not carol.slot.exists()
        # Reload after reordering the registry. No positional fallback.
        delivery.pair._save(tmp_path/'registry', directory[::-1])
        alice = delivery.Delivery.configured()
        alice.routes['bob'].address = b
        alice.routes['carol'].address = c
        alice.dispatch()
        assert alice.status()['state'] == 'delivered'
        assert bob.slot.exists() and not carol.slot.exists()
        monkeypatch.setattr(delivery, '_revoke_target', Mock())
        alice.status('revoke', rev)
        alice.dispatch()
        assert alice.status()['state'] == 'revoked'
        alice.status('clear', rev)
        delivery.pair._save(alice.slot, registry_offer(directory[1]))
        with pytest.raises(HTTPException):
            alice.status('send', rev)
        alice.status('send', alice.status()['revision'])
        alice.dispatch()
        assert carol.slot.exists() and not bob.slot.exists()
        ledger = alice.routes['bob'].state.read_text()
        assert 'testOnly' not in ledger and len(json.loads(ledger)['items']) == 2


@pytest.mark.parametrize('change', ['removed', 'address', 'client', 'pin', 'port'])
def test_registry_edit_never_reassigns_pending_work(directory, tmp_path, identities, change, monkeypatch):
    alice = delivery.Delivery.configured()
    delivery.pair._save(alice.slot, registry_offer(directory[0]))
    alice.status('send', alice.status()['revision'])
    if change == 'removed':
        directory.pop(0)
    else:
        key, value = {'address': ('address', '10.0.0.9'), 'client': ('client', 'new-client'),
                      'pin': ('peer_sha256', identities.pins['other']), 'port': ('port', 17401)}[change]
        directory[0][key] = value
    delivery.pair._save(tmp_path/'registry', directory)
    resumed = delivery.Delivery.configured()
    for route in resumed.routes.values():
        route.link.send = Mock()
    with pytest.raises(ValueError):
        resumed.dispatch()
    assert all(not route.link.send.called for route in resumed.routes.values())
    assert resumed.status() == {'available': False, 'blocked': True, 'picker': True}
    raw = resumed.slot.read_bytes()
    revision = hashlib.sha256(raw).hexdigest()
    with pytest.raises(HTTPException):
        resumed.status('clear', revision)
    monkeypatch.setattr(time, 'time', lambda: json.loads(raw)['expires_at'])
    assert resumed.status()['expired_revision'] == revision
    with pytest.raises(HTTPException):
        resumed.status('clear', 'stale')
    resumed.status('clear', revision)
    assert not resumed.slot.exists()


@pytest.mark.parametrize('key', ['address', 'recipient', 'peer_sha256'])
def test_registry_duplicate(directory, tmp_path, key):
    directory[1][key] = directory[0][key]
    delivery.pair._save(tmp_path/'registry', directory)
    with pytest.raises(ValueError):
        delivery.Delivery.configured()


def test_registry_migrates_only_retired_history(directory, tmp_path):
    sender = delivery.Delivery.configured()
    delivery.pair._save(sender.slot, registry_offer(directory[1]))
    path = tmp_path/'out.delivery'
    history = dict(peer=['alice', 'bob', 'a'*64, 'lab', 'http://10.0.0.1:17385', 'viewer'],
                   items={'old': dict(state='delivered', expiry=int(time.time())+60)})
    delivery.pair._save(path, history)
    assert sender.status()['blocked']
    history['items']['old']['state'] = 'revoked'
    delivery.pair._save(path, history)
    sender.status('send', sender.status()['revision'])
    saved = json.loads(path.read_bytes())
    assert saved['version'] == 2 and saved['items']['old']['peer'] == history['peer']


def test_receiver_checks_own_pin(directory, identities, tmp_path):
    alice = delivery.Delivery.configured()
    bob = delivery.Delivery(dict(alice.routes['bob'].cfg, role='receive', peer_sha256=identities.pins['alice']),
                            tmp_path/'bob', identities('bob', 'alice'))
    offer = dict(registry_offer(directory[0]), recipient_sha256=identities.pins['carol'])
    raw = json.dumps(offer)
    revision = hashlib.sha256(raw.encode()).hexdigest()
    message = dict(bob._envelope('offer', revision, offer['expires_at']), offer=raw)
    with pytest.raises(ValueError):
        bob.receive(message)
    assert not bob.slot.exists()


@pytest.fixture
def inbox_config(tmp_path, identities, monkeypatch):
    tmp_path.chmod(0o700)
    root = identities.root
    senders = [dict(sender=name, target=name+'-lab', origin=f'http://10.0.0.{i}:17385',
                    client='bob-desk', port=17400+i, peer_sha256=identities.pins[name])
               for i, name in enumerate(('alice', 'carol'), 2)]
    config = dict(recipient='bob', address='10.0.0.1', ca=str(root/'ca.pem'),
                  cert=str(root/'bob.pem'), key=str(root/'bob.key'), directory=str(tmp_path), senders=senders)
    monkeypatch.setenv('OZMA_PAIR_INBOX_CONFIG', str(tmp_path/'config'))
    delivery.pair._save(tmp_path/'config', config)
    return config


@pytest.mark.parametrize('field', ['sender', 'port', 'peer_sha256', 'origin', 'path', 'legacy', 'outbox'])
def test_reject_ambiguous_inboxes(inbox_config, field, tmp_path, monkeypatch):
    a, c = inbox_config['senders']
    if field == 'path':
        c['sender'] = '../alice'
    elif field == 'legacy':
        monkeypatch.setenv('OZMA_FEDERATION_PAIR_FILE', str(tmp_path/'legacy'))
    elif field == 'outbox':
        monkeypatch.setenv('OZMA_PAIR_OUTBOX', str(tmp_path/'alice.offer'))
    else:
        c[field] = a[field]
    delivery.pair._save(tmp_path/'config', inbox_config)
    with pytest.raises(ValueError):
        delivery.configured_inboxes()


def test_inbox_identity_change_requires_reprovisioning(inbox_config, tmp_path, identities):
    service = delivery.configured_inboxes()['alice']
    delivery.pair._save(service.state, {'peer':service.inbox_identity, 'current':None, 'retired':[]})
    inbox_config['senders'][0]['peer_sha256'] = identities.pins['other']
    delivery.pair._save(tmp_path/'config', inbox_config)
    with pytest.raises(ValueError):
        delivery.configured_inboxes()


def test_partial_inbox_bind_failure_releases_listener(inbox_config, monkeypatch):
    services = delivery.configured_inboxes()
    alice, carol = services.values()
    alice.address = ('127.0.0.1', 0)
    monkeypatch.setattr(carol.link, 'server', Mock(side_effect=OSError('unavailable')))
    monkeypatch.setattr(delivery, 'configured_inboxes', lambda: services)
    app = FastAPI()
    delivery.install_receiving(app, lambda _: None)
    with pytest.raises(OSError, match='unavailable'), TestClient(app):
        pytest.fail('Listener startup should fail')
    assert alice.server.socket.fileno() == -1 and not hasattr(alice, 'thread')


def test_simultaneous_pinned_inboxes(inbox_config, tmp_path, identities, monkeypatch):
    from fastapi import Request

    def admin(request: Request):
        if request.headers.get('authorization') != 'Bearer admin':
            raise HTTPException(403)

    senders = {}
    for entry in inbox_config['senders']:
        name = entry['sender']
        cfg = dict(entry, role='send', recipient='bob', address='127.0.0.1', peer_sha256=identities.pins['bob'])
        sender = delivery.Delivery(cfg, tmp_path/(name+'.out'), identities(name, 'bob'))
        delivery.pair._save(sender.slot, dict(registry_offer(cfg), origin=entry['origin'], target=entry['target']))
        sender.registered = True
        sender.status('send', sender.status()['revision'])
        senders[name] = sender

    load = delivery.configured_inboxes
    base = '/api/v1/federation/pair'
    urls = {n: f'{base}/inbox/{n}' for n in senders}
    revisions = {n: {'revision': s.status()['revision']} for n, s in senders.items()}
    active = set()

    def admit(offer, action, sid):
        target = offer['target']
        if action == 'request':
            return target, 'pending', {}
        if action == 'start':
            active.add(target)
            return target, 'active', {'offer': {'session_id':target, 'token':'private'}, 'transport':{'type':'fixture'}}
        if action == 'stop':
            active.remove(target)
            return target, 'ended', {}
        return target, 'active' if target in active else 'approved', {}

    monkeypatch.setattr(delivery.pair, '_admit', admit)
    for restart in (False, True):
        services = load()
        for service in services.values():
            service.address = ('127.0.0.1', 0)
        monkeypatch.setattr(delivery, 'configured_inboxes', lambda: services)
        app = FastAPI()
        delivery.install_receiving(app, admin)
        with TestClient(app) as client:
            assert client.get(base).status_code == client.get(urls['alice']).status_code == 403
            client.headers['authorization'] = 'Bearer admin'
            assert client.get(base).json() == {'available':False, 'inboxes':[{'sender':n} for n in senders]}
            assert client.post(base+'/request', json=revisions['alice']).status_code == 404
            for name, sender in senders.items():
                sender.address = services[name].server.server_address
            if not restart:
                # Alice's client certificate is not trusted on Carol's port.
                with pytest.raises(OSError):
                    senders['alice'].link.send(senders['carol'].address, {'action':'offer'})
                with ThreadPoolExecutor(2) as pool:
                    list(pool.map(lambda sender: sender.dispatch(), senders.values()))
                assert client.post(urls['alice']+'/request', json=revisions['carol']).status_code == 409
                for name, url in urls.items():
                    assert client.get(url).json()['state'] == 'offered'
                    assert client.post(url+'/request', json=revisions[name]).json()['state'] == 'pending'
                    assert client.get(url).json()['state'] == 'approved'
                    assert client.post(url+'/start', json=revisions[name]).json()['state'] == 'active'
                assert all(s.handoff.exists() for s in services.values())
            else:
                for name, url in urls.items():
                    assert client.get(url).json()['session_id'] == name+'-lab'
                senders['alice'].status('withdraw', revisions['alice']['revision'])
                senders['alice'].dispatch()
                assert active == {'carol-lab'} and not services['alice'].handoff.exists()
                assert not client.get(urls['alice']).json()['available']
                assert services['carol'].handoff.exists()
                assert client.get(urls['carol']).json()['state'] == 'active'
                assert client.post(urls['carol']+'/stop', json=revisions['carol']).json()['state'] == 'ended'
                assert not active and not services['carol'].handoff.exists()
        assert all(not s.thread.is_alive() for s in services.values())


def test_round_trip(identities):
    alice = identities('alice', 'bob')
    bob = identities('bob', 'alice')
    for client, server in ((alice, bob), (bob, alice)):
        with running(server, lambda msg: {'received': msg}) as address:
            offer = {'offer': ['ä', 42, True, None], 'payload': 'x' * 65536}
            assert client.send(address, offer) == {'received': offer}
            with pytest.raises(ValueError):
                client.send(address, {'payload': 'x' * transport.MAX_FRAME})


@pytest.mark.parametrize('client,peer', [('alice', 'other'), ('other', 'bob')])
def test_same_ca_wrong_pin(identities, client, peer):
    handler = Mock(return_value={})
    with running(identities('bob', 'alice'), handler) as address:
        with pytest.raises(OSError):
            identities(client, peer).send(address, {'secret': 'private'})
    handler.assert_not_called()


def test_requires_client_certificate_and_tls13(identities):
    handler = Mock(return_value={})
    anonymous = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    anonymous.check_hostname = False
    for ca in identities('alice', 'bob')._client.get_ca_certs(binary_form=True):
        anonymous.load_verify_locations(cadata=ca)
    legacy = identities('alice', 'bob')._client
    legacy.minimum_version = legacy.maximum_version = ssl.TLSVersion.TLSv1_2
    with running(identities('bob', 'alice'), handler) as address:
        for context in (anonymous, legacy):
            with socket.create_connection(address, timeout=2) as raw:
                with pytest.raises((ssl.SSLError, ConnectionResetError, BrokenPipeError)):
                    with context.wrap_socket(raw) as tls:
                        # TLS 1.3 may deliver the certificate alert on first read.
                        tls.sendall(b'\x00\x00\x00\x02{}')
                        tls.recv(1)
    handler.assert_not_called()


def test_invalid_configuration():
    with pytest.raises(ValueError):
        transport.Link('', '', '', 'bad')
    with pytest.raises(OSError):
        transport.Link('missing.pem', '', '', '0' * 64)


def test_bad_frames(identities):
    client = identities('alice', 'bob')
    handler = Mock(return_value={})
    bodies = [b'', b'[]', b'{', b'\xff', b'{"x":{"k":1,"k":2}}', b'{"x":NaN}', b'{"x":1e999}']
    frames = [struct.pack('!I', len(body)) + body for body in bodies]
    frames.append(struct.pack('!I', transport.MAX_FRAME + 1))
    with running(identities('bob', 'alice'), handler) as address:
        for frame in frames:
            with socket.create_connection(address, timeout=2) as raw:
                with client._client.wrap_socket(raw) as tls:
                    assert tls.version() == 'TLSv1.3'
                    tls.sendall(frame)
                    assert tls.recv(1) == b''
    handler.assert_not_called()


def test_handler_failure_is_private_and_recoverable(identities, capsys, caplog):
    handler = Mock(side_effect=[RuntimeError('private-secret'), {'ok': True}])
    client = identities('alice', 'bob')
    with running(identities('bob', 'alice'), handler) as address:
        with pytest.raises(OSError) as error:
            client.send(address, {'offer': 'private-secret'})
        assert client.send(address, {}) == {'ok': True}
    captured = capsys.readouterr()
    assert 'private-secret' not in captured.out + captured.err + caplog.text + str(error.value)
