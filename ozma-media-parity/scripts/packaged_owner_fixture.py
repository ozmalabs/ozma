# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Private setup, HTTP client and offline audit for the packaged Unix handoff."""
from contextlib import closing
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import sqlite3
import sys
import time

import httpx

root = Path.cwd()
assert not sys.flags.optimize and re.fullmatch(r'ozma-post-\d+-\d+', root.name)
assert root.stat().st_uid == os.getuid() and root.stat().st_mode & 0o077 == 0
phase = (root / 'private/owner').read_text()
fault_path = root / 'private/front-fault'
front_fault = fault_path.read_text() if fault_path.exists() else None
combined = front_fault in ('both-before', 'both-after', 'both-missing')
assert front_fault is None or (phase == 'drain' and (combined or front_fault in ('rollback', 'commit', 'after')))
supervised = phase in ('supervised', 'unproven')
orphan = (root / 'private/orphan').is_file()
assert not orphan or phase == 'supervised'
orphan_point = (root / 'private/orphan').read_text() if orphan else None
stall = orphan_point in ('stall-before', 'stall-after', 'stall-missing')
inflight = stall or orphan_point in ('before', 'after', 'missing')
unresolved = orphan_point in ('missing', 'stall-missing')
assert supervised or phase in ('packaged', 'before', 'after', 'python-before', 'python-after', 'drain')
python_crash = phase.startswith('python-')
os.umask(0o077)
sys.path.insert(0, str(Path(__file__).resolve().parents[2] / 'scripts'))
from qualify_media_handoff import _free_loopback_port, read_private_env, run_service_command

mode, *options = sys.argv[1:]
assert not options or (mode == 'session' and (supervised or phase in ('packaged', 'drain')) and len(options) == 1)
index = root / 'index/native.sqlite'
registry = root / 'registry/native.sqlite'
compat = root / 'compat/compat.sqlite'
config = root / 'media.env'
user = 'fixture-user-1'
scope = 'viewer:' + user
session = 'a' * 32
assets = ['master.m3u8', '240p/index.m3u8', '240p/segment_00000.ts']


def database(path):
    return closing(sqlite3.connect(f'file:{path}?mode=rw', uri=True))


def identities():
    result = []
    for path in [index, registry, compat, root / 'state/controller-jwt.key',
                 root / 'state/controller-master.key', *(root / 'hls' / session / p for p in assets)]:
        info = path.lstat()
        assert path.is_file() and not path.is_symlink() and info.st_nlink == 1
        assert info.st_mode & 0o077 == 0
        result.append([info.st_dev, info.st_ino])
    return result


def setup():
    # Keep the generated password/hash and keys; bind the account to the seeded viewer.
    path = root / 'state/users.json'
    users = json.loads(path.read_text())
    owner, = users['users']
    owner['id'] = user
    path.write_text(json.dumps(users))
    overrides = dict(OZMA_MEDIA_INDEX_PATH=index, OZMA_MEDIA_PLAYBACK_DB=registry,
                     OZMA_JELLYFIN_COMPAT_DB=compat, OZMA_MEDIA_PRINCIPAL_USER_ID=user,
                     OZMA_MEDIA_ROUTER_PRINCIPAL_USER_ID=user)
    lines = []
    for line in config.read_text().splitlines():
        key = line.partition('=')[0]
        lines.append(f'{key}={overrides.pop(key)}' if key in overrides else line)
    assert not overrides
    config.write_text('\n'.join(lines) + '\n')
    with database(index) as db:
        assert db.execute('PRAGMA journal_mode=WAL').fetchone() == ('wal',)
        db.execute('CREATE TABLE owner_audit(operation TEXT, position INTEGER)')
        for op in ('INSERT', 'UPDATE', 'DELETE'):
            row = 'old' if op == 'DELETE' else 'new'
            db.execute(f'''CREATE TRIGGER handoff_{op} AFTER {op} ON media_playback_progress
                        BEGIN INSERT INTO owner_audit VALUES('{op}', {row}.position_ms); END''')


def audit():
    assert identities() == state['files']
    for path in [index, registry, compat]:
        with database(path) as db:
            assert db.execute('PRAGMA integrity_check').fetchall() == [('ok',)]
            assert not db.execute('PRAGMA foreign_key_check').fetchall()
    with database(index) as db:
        writes = [('INSERT', 899)]
        if phase == 'drain' or (inflight and orphan_point != 'stall-before'):
            writes.append(('UPDATE', 875))
        if not unresolved and phase not in ('before', 'python-before') and front_fault not in ('rollback', 'both-before'):
            writes.append(('UPDATE', 1000))
        assert db.execute('SELECT * FROM owner_audit ORDER BY rowid').fetchall() == writes
    with database(registry) as db:
        lease = state['lease']
        paused = phase == 'unproven' or front_fault == 'both-missing'
        final = (1, 0, 2, 725) if paused else (0, 0, 4, 900)
        if unresolved:
            final = (1, 0, 1, 650)
        assert db.execute('''SELECT session_id, generation, token_digest, active, expired,
            last_sequence, position_ms FROM playback_owner_sessions WHERE owner_id='handoff' ''').fetchall() == [
                (lease['session_id'], lease['generation'], hashlib.sha256(lease['lease_token'].encode()).digest(),
                 *final)]


def exercise(client, turn):
    base = '/api/v1/media/playback'
    progress = '/api/v1/media/progress'
    first = turn == 'first'

    def post(path, body, status=200):
        response = client.post(path, json=body)
        assert response.status_code == status, (path, response.status_code)
        return response.json()

    if first:
        username = env['OZMA_MEDIA_SERVICE_LOGIN_USERNAME']
        password = env['OZMA_MEDIA_SERVICE_LOGIN_PASSWORD']
        state['jwt'] = post('/api/v1/auth/token', dict(username=username, password=password))['token']
        state['login'] = post('/Users/AuthenticateByName', dict(Username=username, Pw=password))['AccessToken']
        state['files'] = identities()
    assert state['files'] == identities()
    client.headers.pop('Authorization', None)
    assert client.get('/Users/Me', headers={'X-Emby-Token': state['login']}).json()['Id'] == user
    client.headers['Authorization'] = 'Bearer ' + state['jwt']
    if first:
        opening = state['opening'] = dict(offer_id='offer:fixture:fx-a', owner_id='handoff',
                                          encoder_id='enc', destination_id='dest')
        state['seed'] = post(progress, dict(offer_id=opening['offer_id'], position_ms=899, duration_ms=1000))['progress']
        state['expected'] = state['seed']
        state['lease'] = post(base + '/open', opening)
    lease = state['lease']

    def check_progress():
        saved = client.get(progress, params=dict(work_id='movie:tmdb:1001', edition_id='jellyfin:fx-a'))
        assert saved.status_code == 200, (turn, saved.status_code)
        assert saved.json()['progress'] == state['expected'], turn

    if turn == 'worker':
        check_progress()

    def event(seq, kind, pos, status=200):
        post(base + '/event', dict(lease, sequence=seq, event=kind, position_ms=pos), status)

    def observe():
        response = client.get(base, params={'session_id': lease['session_id']})
        assert response.status_code == 200 and 'lease_token' not in response.json()
        return response.json()

    if first:
        event(1, 'playing', 650)
        state['observed'] = observe()
        assert state['observed']['position_ms'] == 650 and state['observed']['active']
    elif turn == 'worker':
        assert observe() == state['observed']
    else:
        if turn == 'paused' and options:
            post(base + '/open', state['opening'], 409)
            event(2, 'paused', 725)
            event(2, 'closed', 900, 409)
        paused = dict(state['observed'], sequence=2, state='paused', position_ms=725)
        assert observe() == paused
        assert paused['active'] and not paused['expired']
    if turn == 'last':
        post(base + '/open', state['opening'], 409)
        event(2, 'closed', 900, 409)
        assert observe() == paused
        event(3, 'playing', 800)
        assert observe() == dict(paused, sequence=3, state='playing', position_ms=800)
        event(4, 'closed', 900)
        assert not observe()['active']
    check_progress()
    digests = {}
    for name in assets:
        response = client.get(f'/api/v1/media/hls/{session}/{name}')
        assert response.status_code == 200, (name, response.status_code)
        assert response.content == (root / 'hls' / session / name).read_bytes()
        digests[name] = hashlib.sha256(response.content).hexdigest()
    if first:
        state['assets'] = digests
        (root / 'playback-clock').write_text(str(time.monotonic()))
    else:
        assert state['assets'] == digests


def port():
    assert env['OZMA_API_HOST'] == '127.0.0.1'
    return int(env['OZMA_API_PORT'])


def session_client():
    origin = f'http://127.0.0.1:{int(options[0]) if options else port()}'
    keep = os.environ.get('FIXTURE_KEEP_ALIVE') == '1'
    stream = None
    previous = None
    peer = None
    requests = 0
    posts = []
    admitted = []

    def record(request):
        nonlocal requests
        requests += 1
        assert str(request.url).startswith(origin + '/')
        if request.method == 'POST':
            posts.append(request.url.path)

    def received(response):
        nonlocal stream, peer
        if keep:
            assert response.http_version == 'HTTP/1.1'
            current = response.extensions['network_stream']
            if stream is None:
                stream = current
                peer = stream.get_extra_info('client_addr')
            assert current is stream and current.get_extra_info('client_addr') == peer

    limits = httpx.Limits(max_connections=1, max_keepalive_connections=1, keepalive_expiry=120)
    with httpx.Client(base_url=origin, trust_env=False, follow_redirects=False,
                      transport=httpx.HTTPTransport(retries=0, trust_env=False, limits=limits),
                      headers={} if keep else {'Connection': 'close'},
                      event_hooks={'request': [record], 'response': [received]},
                      timeout=15) as client:
        turns = (['first', 'interrupt', 'worker', 'paused'] if python_crash else
                 ['first', 'worker', 'paused', 'progress'])
        if phase in ('before', 'after'):
            turns.append('recover')
        if options:
            turns = ['first', 'gap', 'gap', 'worker', 'paused', 'progress', 'gap', 'gap']
        if phase == 'drain':
            turns = ['first', 'save', 'gap', 'worker', 'paused', 'progress', 'gap']
        if front_fault:
            turns = ['first', 'save', 'gap', 'worker', 'paused', 'ambiguous', 'gap', 'recover', 'gap']
        turns.append('last')
        if combined:
            turns = ['first', 'save', 'gap', 'worker', 'paused', 'ambiguous', 'gap', 'gap',
                     'summary' if front_fault == 'both-missing' else 'last']
        if supervised:
            turns = ['first', 'worker', 'paused', 'progress']
            if orphan:
                turns.insert(1, 'gap')
            if inflight:
                turns.insert(1, 'save')
            if phase == 'supervised':
                turns.append('last')
            if unresolved:
                turns = ['first', 'save', 'gap']
            turns.extend(['gap', 'gap', 'summary'])
        for turn in turns:
            command = json.loads(sys.stdin.readline())
            assert command['turn'] == turn
            before = requests
            if turn == 'summary':
                progress = '/api/v1/media/progress'
                assert posts.count(progress) == (6 if combined else 4 + int(orphan) + int(inflight and not unresolved))
                assert posts.count('/api/v1/auth/token') == posts.count('/Users/AuthenticateByName') == 1
                print(json.dumps(dict(requests=requests, admitted=admitted, peer=peer)), flush=True)
                continue
            if turn == 'gap':
                # Valid, distinct updates would leave an audit row if replayed.
                for response in [client.get('/api/v1/media/playback', params={
                        'session_id': state['lease']['session_id']}, timeout=2),
                        client.post('/api/v1/media/progress', json=dict(session_id=session,
                                    position_ms=411, duration_ms=1000), timeout=2)]:
                    assert response.status_code == 503 and response.content == b'draining'
                    assert response.headers['cache-control'] == 'no-store'
                    assert 'retry-after' not in response.headers
                if combined and previous is not None:
                    assert stream is not None and stream is not previous
                result = None
            elif turn == 'save':
                response = client.post('/api/v1/media/progress', json=dict(session_id=session, position_ms=875,
                                                                          duration_ms=1000))
                if stall:
                    assert response.status_code == 504 and response.content == b'outcome unknown'
                    assert response.headers['cache-control'] == 'no-store' and 'retry-after' not in response.headers
                    result = 'uncertain'
                else:
                    assert response.status_code == 200
                    result = response.json()['progress']
                    assert result == dict(state['seed'], position_ms=875, updated_at=result['updated_at'])
            elif turn == 'ambiguous':
                previous = stream
                assert previous is not None
                try:
                    client.post('/api/v1/media/progress', content=command['raw'].encode(),
                                headers={'Content-Type': 'application/json'})
                except (httpx.RemoteProtocolError, httpx.ReadError):
                    result = dict(disconnected=True, peer=peer, requests=requests)
                    stream = None
                else:
                    raise AssertionError('unexpected frontend reply')
            elif turn == 'interrupt':
                try:
                    client.post('/api/v1/media/progress', json=dict(session_id=session, position_ms=900,
                                                                  duration_ms=1000))
                except (httpx.RemoteProtocolError, httpx.ReadError):
                    result = 'disconnected'
                else:
                    raise AssertionError('unexpected Python progress reply')
            elif turn == 'progress':
                response = client.post('/api/v1/media/progress', content=command['raw'].encode(), headers={
                    'Content-Type': 'application/json',
                    'X-Ozma-Legacy-Credential-Authorization': 'Bearer forged-carrier',
                })
                result = dict(status=response.status_code, body=response.json())
                state['expected'] = state['seed'] if phase == 'before' else command['expected']
            else:
                if turn == 'worker':
                    state['expected'] = command['expected']
                if front_fault and (turn == 'recover' or (combined and turn == 'last')):
                    assert stream is not None and stream is not previous
                    state['expected'] = command['expected']
                exercise(client, turn)
                result = state if turn == 'first' else None
            if options and turn != 'gap':
                if turn in ('first', 'worker', 'last') or (front_fault and turn == 'recover'):
                    admitted.append(0)
                admitted[-1] += requests - before
            if turn == 'last' and not supervised:
                base = '/api/v1/media/playback'
                progress = '/api/v1/media/progress'
                gap = [progress] * 2 if options else []
                if phase == 'drain':
                    gap = [progress]
                save = [progress] if phase == 'drain' else []
                pause = [base + '/open', base + '/event', base + '/event'] if options else []
                assert posts == ['/api/v1/auth/token', '/Users/AuthenticateByName', progress,
                                 base + '/open', base + '/event', *save, *gap, *pause, progress, *gap,
                                 *([progress] if front_fault else []), base + '/open',
                                 base + '/event', base + '/event', base + '/event']
                result = dict(requests=requests, admitted=admitted, peer=peer)
            print(json.dumps(result), flush=True)


if mode == 'readback':
    assert orphan or (combined and front_fault != 'both-missing')
    env = read_private_env(config)
    state = json.load(sys.stdin)
    with httpx.Client(base_url=f'http://127.0.0.1:{port()}', trust_env=False) as probe:
        saved = probe.get('/api/v1/media/progress', params=dict(work_id='movie:tmdb:1001', edition_id='jellyfin:fx-a'),
                          headers={'Authorization': 'Bearer ' + state['jwt']})
        assert saved.status_code == 200 and saved.json()['progress'] == state['expected']
        if orphan:
            response = probe.get('/api/v1/media/playback', params={'session_id': state['lease']['session_id']},
                                 headers={'Authorization': 'Bearer ' + state['jwt']})
            assert response.status_code == 200 and response.json() == state['observed']
    print('null')
elif mode in ('setup', 'audit'):
    state = json.load(sys.stdin)
    if mode == 'setup':
        assert not config.exists()
        run_service_command(sys.executable, ['setup', '--port', str(_free_loopback_port()),
                            '--shared-playback', '--jellyfin-compat', '--scope', scope], root)
    lock = os.open('.', os.O_DIRECTORY | os.O_RDONLY)
    fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    if mode == 'setup':
        setup()
        env = read_private_env(config)
        print(json.dumps(port()))
    else:
        audit()
        print('null')
else:
    assert mode == 'session'
    env = read_private_env(config)
    state = {}
    session_client()
