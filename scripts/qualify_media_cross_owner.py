#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Kill the disposable Linux Rust owner before and after commit in separate handoffs."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing, contextmanager
import hashlib
import json
import os
from pathlib import Path
import re
import secrets
import select
import shutil
import signal
import sqlite3
import subprocess
import sys
import threading
from urllib.parse import parse_qs, urlsplit


DEFAULT_HELPER = (Path(__file__).resolve().parents[1] /
                  'ozma-media-parity/target/debug/cross_owner_fixture')
COMMITTED_AT = '2030-01-02T03:04:05+00:00'
DENIAL_GROUPS = ('control', 'foreign', 'compat', 'keys', 'ticket', 'hls', 'registry')
PLAYBACK = '/api/v1/media/playback'


class RehearsalError(RuntimeError):
    """Fixed diagnostics only; never include credentials or child output."""


def check(ok, message):
    if not ok:
        raise RehearsalError(message)


@contextmanager
def disposable():
    nonce = secrets.token_hex(16)
    root = Path('/tmp') / f'ozma-cross-owner-{nonce}'
    root.mkdir(mode=0o700)
    try:
        yield root, nonce
    finally:
        shutil.rmtree(root)


def progress(item, *, committed=False, timestamp=None):
    edition = f'ozma-local:{item}'
    return dict(principal_scope='local/media', work_id=f'asset:{edition}', edition_id=edition,
                position_ms=1750 if committed else 500, duration_ms=3000, watched=False,
                updated_at=COMMITTED_AT if committed else timestamp)


def exact(actual, expected):
    check(json.dumps(actual, sort_keys=True) == json.dumps(expected, sort_keys=True),
          'Native progress mismatch')


def logical_digest(db, *, exclude=()):
    digest = hashlib.sha256()
    for statement in db.iterdump():
        if not statement.startswith(exclude):
            digest.update(statement.encode() + b'\0')
    return digest.digest()

def inspect(index, expected, *, clean_seed=False, package=None, stopped=False):
    # Only the stopped, checkpointed seed may be read without creating WAL
    # sidecars. Recovery must always consult any journals left by SIGKILL.
    uri = index.as_uri() + '?mode=ro'
    if clean_seed:
        check(not any(index.parent.glob(index.name + '-*')), 'Unexpected seed sidecars')
        uri += '&immutable=1'
    with closing(sqlite3.connect(uri, uri=True, timeout=1)) as db:
        check(db.execute('PRAGMA integrity_check').fetchall() == [('ok',)] and
              not db.execute('PRAGMA foreign_key_check').fetchall(), 'Index integrity failure')
        rows = db.execute('''SELECT principal_scope,work_id,edition_id,position_ms,duration_ms,
                            watched,updated_at FROM media_playback_progress''').fetchall()
        check(rows == [tuple(expected.values())], 'Unexpected stored progress')
        if package is None:
            return logical_digest(db)
        hls = db.execute('SELECT session_id,package_root,state FROM media_hls_sessions').fetchall()
        check(hls == ([] if stopped else [(package.name, str(package), 'ready')]), 'HLS index drift')
        # Compare the entire remaining index even on the committed path.
        return (logical_digest(db, exclude=('INSERT INTO "media_playback_progress" ',)),
                logical_digest(db, exclude=('INSERT INTO "media_hls_sessions" ',)))

def compat_json(response):
    check(response.status_code == 200, f'Compatibility HTTP {response.status_code}')
    return response.json()

def prepare(client, credentials, user, hls_root):
    login = compat_json(client.post('/Users/AuthenticateByName',
                        json={'Username': credentials[0], 'Pw': credentials[1]}))
    check(login['User']['Id'] == user and login['AccessToken'], 'Compatibility login mismatch')
    headers = {'X-Emby-Token': login['AccessToken']}
    item, = compat_json(client.get('/Items', headers=headers))['Items']
    profile = {'DirectPlayProfiles': [{'Type': 'Video', 'Container': 'mp4', 'VideoCodec': 'hevc'}],
               'TranscodingProfiles': [{'Type': 'Video', 'Protocol': 'hls',
                                        'VideoCodec': 'h264', 'AudioCodec': 'aac'}]}
    info = compat_json(client.post(f"/Items/{item['Id']}/PlaybackInfo", headers=headers, timeout=30,
                                  json={'UserId': user, 'DeviceProfile': profile}))
    source, = info['MediaSources']
    master = source['DirectStreamUrl']
    check(source['StreamUrl'] == str(client.base_url).rstrip('/') + master, 'Unexpected HLS origin')
    event = {'ItemId': item['Id'], 'PlaySessionId': info['PlaySessionId']}
    prefix = f"/Videos/{item['Id']}/hls/{info['PlaySessionId']}/"
    match = re.fullmatch(re.escape(prefix) + r'([a-f0-9]{32})/master\.m3u8', urlsplit(master).path)
    check(match and master.startswith(prefix), 'Unsafe master URL')
    ticket, = parse_qs(urlsplit(master).query)['api_key']
    check(ticket != login['AccessToken'], 'Unscoped stream credential')
    package = hls_root / match[1]
    check(package.resolve(strict=True) == package and package.is_dir() and not package.stat().st_mode & 0o077,
          'Unsafe package')
    check(client.post('/Sessions/Playing', headers=headers, json={**event, 'PositionTicks': 1234}).status_code
          == 204, 'Compatibility start failed')
    return headers, event, master, package, ticket

def playback(client, headers, event, master, package, ticket, user):
    check(compat_json(client.get('/Users/Me', headers=headers))['Id'] == user, 'Compatibility user drift')
    session, = compat_json(client.get('/Sessions', headers=headers))
    item = session['NowPlayingItem']
    check(session['PlaySessionId'] == event['PlaySessionId'] and session['UserId'] == user
          and item['Id'] == event['ItemId'] and session['PlayState']['PositionTicks'] == 1234
          and item['UserData'] == {},
          'Stale compatibility playback')
    url = master
    prefix = f"/Videos/{event['ItemId']}/hls/{event['PlaySessionId']}/{package.name}/"
    hashes = []
    for pattern in (r'master\.m3u8', r'\d{2,4}p/index\.m3u8', r'\d{2,4}p/segment_\d{5}\.ts'):
        parts = urlsplit(url)
        check(url.startswith(prefix) and re.fullmatch(re.escape(prefix) + pattern, parts.path)
              and parse_qs(parts.query) == {'api_key': [ticket], 'PlaySessionId': [event['PlaySessionId']]},
              'Unexpected HLS reference')
        response = client.get(url)
        check(response.status_code == 200 and response.content, 'HLS fetch failed')
        hashes.append(hashlib.sha256(response.content).digest())
        if parts.path.endswith('.ts'):
            check(response.content.startswith(b'G') and len(response.content) % 188 == 0
                  and response.content == (package / parts.path[len(prefix):]).read_bytes(), 'Invalid segment')
        else:
            check(response.text.startswith('#EXTM3U'), 'Invalid playlist')
            url = next(line for line in response.text.splitlines() if line and not line.startswith('#'))
    return hashes

def invalid_access(client, event, master):
    bad = secrets.token_urlsafe(32)
    headers = {'X-Emby-Token': bad}
    check(client.get('/Users/Me', headers=headers).status_code == 401
          and client.get('/Sessions', headers=headers).status_code == 401
          and client.post('/Sessions/Playing/Stopped', headers=headers, json=event).status_code == 401
          and client.get(urlsplit(master).path, params={'api_key': bad,
                     'PlaySessionId': event['PlaySessionId']}).status_code == 401,
          'Invalid compatibility credential accepted')

def audit_compat(path):
    # Only Python uses SQLite on the disposable compatibility store.
    with closing(sqlite3.connect(path.as_uri() + '?mode=rw', uri=True)) as db:
        db.execute('CREATE TABLE rehearsal_events(action TEXT)')
        for table in ('compat_sessions', 'compat_session_hls', 'compat_tokens', 'compat_stream_tickets'):
            for action in ('INSERT', 'UPDATE', 'DELETE'):
                db.execute(f'''CREATE TRIGGER record_{table}_{action} AFTER {action} ON {table}
                               BEGIN INSERT INTO rehearsal_events VALUES ('{table}:{action}'); END''')

def inspect_compat(path, state, user, *, stopped=False):
    headers, event, _, package, ticket = state
    token_hash, ticket_hash = [hashlib.sha256(s.encode()).hexdigest() for s in (headers['X-Emby-Token'], ticket)]
    with closing(sqlite3.connect(path.as_uri() + '?mode=ro', uri=True)) as db:
        check(db.execute('PRAGMA integrity_check').fetchall() == [('ok',)] and
              not db.execute('PRAGMA foreign_key_check').fetchall(), 'Compatibility integrity failure')
        def rows(sql):
            return db.execute(sql).fetchall()
        identity = (token_hash, user, event['ItemId'])
        check(rows('SELECT token_hash,user_id,revoked_at FROM compat_tokens') == [(token_hash, user, None)]
              and rows('SELECT ticket_hash,token_hash,user_id,item_id,revoked_at FROM compat_stream_tickets')
              == [(ticket_hash, *identity, None)], 'Credential drift')
        check(rows('SELECT session_id,token_hash,user_id,item_id,position_ticks,state FROM compat_sessions')
              == [(event['PlaySessionId'], *identity, 1234, 'stopped' if stopped else 'playing')]
              and rows('SELECT play_session_id,hls_session_id FROM compat_session_hls')
              == ([] if stopped else [(event['PlaySessionId'], package.name)]), 'Session drift')
        check(rows('SELECT action FROM rehearsal_events ORDER BY rowid') ==
              ([('compat_sessions:UPDATE',), ('compat_session_hls:DELETE',)] if stopped else []),
              'Unexpected compatibility mutation history')
        return logical_digest(db)


def refusal(command, env, *, rust):
    result = subprocess.run(command, env=env, stdin=subprocess.DEVNULL, capture_output=True, timeout=6)
    if rust:
        check(result.returncode == 75, 'Rust did not report lock contention')
    else:
        check(result.returncode > 0 and b'single-owner lock is held' in result.stdout + result.stderr,
              'Python did not report lock contention')


def fixture_refusal(command, env):
    result = subprocess.run(command, env=env, stdin=subprocess.DEVNULL, capture_output=True, timeout=6)
    check(result.returncode == 1 and result.stderr == b'fixture refused\n',
          'Expected Rust fixture rejection')

def reject_stale_bindings(marker_path, marker, rust, env, index, original, package, before):
    try:
        for change in ({'viewer': 'another-viewer'}, {'grant_id': 'replaced'},
                       {'generation': marker['generation'] + 1}, {'session_id': 'stale'}):
            marker_path.write_text(json.dumps(marker | change))
            fixture_refusal(rust, env)
            check(inspect(index, original, clean_seed=True, package=package) == before,
                  'Refused binding changed the media index')
    finally:
        marker_path.write_text(json.dumps(marker))


@contextmanager
def canaries(root, command, env, base):
    foreign = root / 'foreign'
    foreign.mkdir(mode=0o700)
    snapshots = {}
    for directory in (root, foreign):
        target = directory / 'sentinel'
        data = secrets.token_bytes(32)
        base._write_private_new_file(target, data)
        stat = base._require_private_file(target, 'sentinel')
        snapshots[target] = (stat.st_dev, stat.st_ino, stat.st_ctime_ns, data)
    # Prove a leaked writable descriptor causes refusal, then exercise close_fds
    # with the same descriptor intentionally inheritable during the real launch.
    with (foreign / 'sentinel').open('r+b') as canary:
        fd = canary.fileno()
        result = subprocess.run(command, env=env, stdin=subprocess.DEVNULL, capture_output=True,
                                pass_fds=(fd,), timeout=6)
        check(result.returncode == 76 and not result.stdout and not result.stderr,
              'Rust inherited descriptor check failed')
        os.set_inheritable(fd, True)
        yield
    for target, snapshot in snapshots.items():
        stat = base._require_private_file(target, 'sentinel')
        check((stat.st_dev, stat.st_ino, stat.st_ctime_ns, target.read_bytes()) == snapshot
              and not os.path.lexists(target.parent / 'forbidden'), 'Outside-state mutation')


def verify_content_cookie(client, url, cookie, digest):
    check(cookie and client.get(url).status_code == 401, 'Missing cookie or unprotected content')
    response = client.get(url, headers={'Cookie': f'ozma_media_content={cookie}'})
    check(response.status_code == 200 and hashlib.sha256(response.content).hexdigest() == digest,
          'Original media cookie failed')


def registry_snapshot(path, *sessions, stopped=False):
    uri = path.as_uri() + '?mode=ro'
    if stopped:
        # A read-only observer can leave WAL files behind. Recover them with
        # SQLite while the Python owner is stopped; never discard sidecars.
        with closing(sqlite3.connect(path.as_uri() + '?mode=rw', uri=True, timeout=1)) as seed:
            check(seed.execute('PRAGMA wal_checkpoint(TRUNCATE)').fetchone() == (0, 0, 0),
                  'Playback registry checkpoint failed')
        check(not any(path.parent.glob(path.name + '-*')), 'Unexpected playback seed sidecars')
        uri += '&immutable=1'
    with closing(sqlite3.connect(uri, uri=True, timeout=1)) as db:
        check(db.execute('PRAGMA integrity_check').fetchall() == [('ok',)] and
              not db.execute('PRAGMA foreign_key_check').fetchall(), 'Registry integrity failure')
        rows = db.execute('''SELECT session_id,generation,token_digest,state,last_sequence,position_ms,
                            active,expired,invalidated FROM playback_owner_sessions ORDER BY generation''').fetchall()
        expected = [(lease['session_id'], lease['generation'], hashlib.sha256(lease['lease_token'].encode()).digest(),
                     state, sequence, position, state != 'closed', 0, invalidated)
                    for lease, state, sequence, position, invalidated in sessions]
        check(rows == expected, 'Registry lease drift')
        return logical_digest(db)


def lease_event(client, lease, sequence, event, position, *, stale=False):
    command = {key: lease[key] for key in ('session_id', 'generation', 'lease_token')}
    response = client.post(PLAYBACK + '/event', json=dict(command, sequence=sequence, event=event,
                                                         position_ms=position))
    check(response.status_code == (409 if stale else 200) and lease['lease_token'] not in response.text,
          'Unexpected playback event response')
    if not stale:
        check(response.json() == dict(state=event, generation=lease['generation'], sequence=sequence),
              'Unexpected playback acknowledgement')


def observe(client, request, lease, state, sequence, position):
    response = client.get(PLAYBACK, params={'session_id': lease['session_id']})
    expected = dict(request, session_id=lease['session_id'], generation=lease['generation'], state=state,
                    sequence=sequence, position_ms=position, active=state != 'closed', expired=False)
    check(response.status_code == 200 and response.json() == expected, 'Playback observation drift')


def takeover(client, request, lease, registry, snapshot):
    observe(client, request, lease, 'playing', 1, 650)
    check(client.post(PLAYBACK + '/open', json=request).status_code == 409, 'Live lease displaced')
    lease_event(client, lease, 1, 'closed', 0, stale=True)
    check(registry_snapshot(registry, (lease, 'playing', 1, 650, False)) == snapshot,
          'Restart or stale command mutated registry')
    lease_event(client, lease, 2, 'paused', 800)
    observe(client, request, lease, 'paused', 2, 800)
    lease_event(client, lease, 3, 'closed', 900)
    observe(client, request, lease, 'closed', 3, 900)
    opened = client.post(PLAYBACK + '/open', json=request)
    check(opened.status_code == 200, 'Replacement refused')
    replacement = opened.json()
    check(replacement['generation'] == lease['generation'] + 1 and
          all(replacement[k] != lease[k] for k in ('session_id', 'lease_token')), 'Lease not rotated')
    lease_event(client, replacement, 1, 'playing', 1000)
    old = (lease, 'closed', 3, 900, True)
    active = (replacement, 'playing', 1, 1000, False)
    current = registry_snapshot(registry, old, active)
    lease_event(client, lease, 4, 'playing', 0, stale=True)
    lease_event(client, dict(replacement, generation=lease['generation']), 2, 'closed', 0, stale=True)
    check(client.get(PLAYBACK, params={'session_id': lease['session_id']}).status_code == 409,
          'Stale lease readable')
    observe(client, request, replacement, 'playing', 1, 1000)
    check(registry_snapshot(registry, old, active) == current, 'Stale command mutated replacement')
    lease_event(client, replacement, 2, 'closed', 1100)
    return old, (replacement, 'closed', 2, 1100, False)


def protected_snapshot(root):
    paths = [root / 'state' / name for name in (
        'jellyfin-compat.sqlite', 'controller-master.key', 'controller-jwt.key', 'media-ticket.key',
        'media-playback.sqlite')]
    paths.extend(path for path in (root / 'hls').rglob('*') if path.is_file())
    paths.extend((root / 'state').glob('media-playback.sqlite-*'))
    result = {}
    for path in paths:
        stat = path.lstat()
        check(path.resolve(strict=True) == path and stat.st_nlink == 1 and path.is_file(),
              'Unsafe protected file')
        result[path] = (stat.st_dev, stat.st_ino, stat.st_ctime_ns, hashlib.sha256(path.read_bytes()).digest())
    return result


def rust_turn(command, python, env, *, committed, confined=False):
    phase = b'committed\n' if committed else b'updated-uncommitted\n'
    if confined:
        phase = b'landlock-denied:' + '+'.join(DENIAL_GROUPS).encode() + b' ' + phase
    child = subprocess.Popen(command, env=env, stdin=subprocess.DEVNULL, close_fds=True,
                             stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    try:
        check(select.select([child.stdout], [], [], 6)[0] and
              child.stdout.read1(128) == phase, 'Missing Landlock denial proof or unexpected transaction phase'
              if confined else 'Unexpected Rust transaction phase')
        refusal(python, env, rust=False)
        check(child.poll() is None, 'Rust owner exited early')
        child.kill()
        check(child.wait(timeout=5) == -signal.SIGKILL, 'Rust kill failed')
    finally:
        if child.poll() is None:
            child.kill()
            child.wait(timeout=5)
        child.stdout.close()
        child.stderr.close()


def loaded_reads(fetch, expected):
    start = threading.Barrier(4, timeout=5)

    def worker():
        start.wait()
        for _ in range(5):
            exact(fetch(), expected)
        return 5

    with ThreadPoolExecutor(max_workers=4) as pool:
        workers = [pool.submit(worker) for _ in range(4)]
        return sum(f.result() for f in workers)


def run_case(helper, *, committed, confined=False):
    import httpx
    if __package__:
        from .qualify_media_loaded_rollback import base, body, owner
    else:
        from qualify_media_loaded_rollback import base, body, owner

    check(helper.is_file(), 'Build cross_owner_fixture first')
    with disposable() as (root, nonce), httpx.Client(trust_env=False, timeout=5) as survivor:
        base.validate_isolated_directory(root)
        port = base._free_loopback_port()
        origin = f'http://127.0.0.1:{port}'
        survivor.base_url = origin
        base._run_service(['setup', '--host', '127.0.0.1', '--port', str(port), '--jellyfin-compat', '--shared-playback'],
                          root=root, timeout=20)
        settings = base._read_private_env(root / 'media.env')
        index = root / 'state/media-index.sqlite'
        compat = root / 'state/jellyfin-compat.sqlite'
        registry = root / 'state/media-playback.sqlite'
        hls_root = root / 'hls'
        check(settings['OZMA_MEDIA_INDEX_PATH'] == str(index)
              and settings['OZMA_MEDIA_PLAYBACK_DB'] == str(registry)
              and json.loads(settings['OZMA_MEDIA_SOURCE_ROOTS']) == [str(root / 'media')]
              and settings['OZMA_API_HOST'] == '127.0.0.1' and int(settings['OZMA_API_PORT']) == port
              and settings['OZMA_MEDIA_HLS_ROOT'] == str(hls_root)
              and settings['OZMA_JELLYFIN_COMPAT_DB'] == str(compat)
              and settings['OZMA_JELLYFIN_COMPAT'] == '1'
              and {k for k in settings if k.startswith('OZMA_JELLYFIN_')} <= {
                  'OZMA_JELLYFIN_COMPAT', 'OZMA_JELLYFIN_COMPAT_DB', 'OZMA_JELLYFIN_COMPAT_SERVER_NAME'},
              'Unsafe setup')
        if confined:
            check(settings['OZMA_JWT_KEY_FILE'] == str(root / 'state/controller-jwt.key') and
                  settings['OZMA_CONTROLLER_MASTER_KEY_FILE'] == str(root / 'state/controller-master.key'),
                  'Unexpected key paths')
            index = root / 'index/media-index.sqlite'
            index.parent.mkdir(mode=0o700)
            base._write_private_env_rewrite(root / 'media.env', replace_key='OZMA_MEDIA_INDEX_PATH',
                                            replacement=str(index))
            ticket_key = root / 'state/media-ticket.key'
            with (root / 'media.env').open('a', encoding='utf-8') as output:
                output.write(f'OZMA_MEDIA_TICKET_KEY_FILE={ticket_key}\n')
            check(base._read_private_env(root / 'media.env') == dict(
                settings, OZMA_MEDIA_INDEX_PATH=str(index), OZMA_MEDIA_TICKET_KEY_FILE=str(ticket_key)),
                  'Unexpected isolated settings')
        credentials = (settings['OZMA_MEDIA_SERVICE_LOGIN_USERNAME'],
                       settings['OZMA_MEDIA_SERVICE_LOGIN_PASSWORD'])
        clip = root / 'media' / f'Synthetic {nonce}.mp4'
        digest, _ = base._generate_clip(clip)
        item = hashlib.sha256(f'0\0{clip.name}'.encode()).hexdigest()
        base._run_service(['scan'], root=root, timeout=20)
        env = dict(base._isolated_env(), HOME=str(root), TMPDIR=str(root))
        python = [sys.executable, str(base.SERVICE_SCRIPT), 'run', '--root', str(root)]
        rust = [str(helper.resolve(strict=True)), nonce]
        if confined:
            rust.append('--confined')
        fixture_refusal(rust, env)  # No disposable marker yet.
        expected = progress(item, committed=True)
        work, edition = expected['work_id'], expected['edition_id']
        with owner(python, env, origin) as (first, client):
            token, user = base._login(client, *credentials)
            offer = body(base._select_offer(client, token, work, edition))['offer']['offer_id']
            if confined:
                base._require_private_file(ticket_key, 'media ticket key')
                content_url = base._content_url(offer)
                issued = client.post(content_url + '-ticket', headers={'Authorization': f'Bearer {token}'})
                check(issued.status_code == 200, 'Media cookie issuance failed')
                cookie = issued.cookies.get('ozma_media_content')
                client.cookies.clear()
                verify_content_cookie(client, content_url, cookie, digest)
            seed = body(base._save_progress(client, token, offer, 500, 3000))['progress']
            original = progress(item, timestamp=seed['updated_at'])
            exact(seed, original)
            state = prepare(client, credentials, user, hls_root)
            headers, event, master, package, _ = state
            assets = playback(client, *state, user)
            survivor.headers['Authorization'] = f'Bearer {token}'
            request = dict(offer_id=offer, owner_id='survivor', encoder_id='libx264', destination_id='local')
            lease = body(survivor.post(PLAYBACK + '/open', json=request))
            lease_event(survivor, lease, 1, 'playing', 650)
            observe(survivor, request, lease, 'playing', 1, 650)
            stat = base._require_private_file(index, 'index')
            with closing(sqlite3.connect(registry.as_uri() + '?mode=ro', uri=True)) as db:
                binding, = db.execute('''SELECT principal_user_id, grant_id FROM playback_owner_sessions
                    WHERE session_id=? AND generation=? AND principal_scope='local/media'
                    AND offer_id=? AND active=1''', (lease['session_id'], lease['generation'], offer)).fetchall()
            check(binding[0] == user and binding[1], 'Playback grant binding mismatch')
            marker = dict(disposable_cross_owner_v1=nonce, device=stat.st_dev, inode=stat.st_ino,
                          viewer=user, grant_id=binding[1],
                          session_id=lease['session_id'], generation=lease['generation'],
                          digest=digest, item=item, updated_at=seed['updated_at'],
                          hold_before_commit=not committed, confined=confined)
            base._write_private_new_file(root / '.disposable-cross-owner', json.dumps(marker).encode())
            refusal(rust, env, rust=True)
            exact(body(base._get_progress(client, token, work, edition))['progress'], seed)
            check(first.poll() is None, 'Python owner exited early')
        marker_path = root / '.disposable-cross-owner'
        marker_path.chmod(0o400)
        try:
            fixture_refusal(rust, env)
        finally:
            marker_path.chmod(0o600)
        base._require_private_file(compat, 'compatibility database')
        base._require_private_file(registry, 'playback registry')
        initial = (lease, 'playing', 1, 650, False)
        registry_seed = registry_snapshot(registry, initial, stopped=True)
        audit_compat(compat)
        snapshot = inspect_compat(compat, state, user)
        before = inspect(index, original, clean_seed=True, package=package)
        if confined:
            protected = protected_snapshot(root)
            with canaries(root, rust, env, base):
                reject_stale_bindings(marker_path, marker, rust, env, index, original, package, before)
                rust_turn(rust, python, env, committed=committed, confined=True)
            check(protected_snapshot(root) == protected, 'Protected file drift')
        else:
            reject_stale_bindings(marker_path, marker, rust, env, index, original, package, before)
            rust_turn(rust, python, env, committed=committed)
        if not committed:
            expected = original
        after = inspect(index, expected, package=package)
        check(before[0] == after[0] and (before != after) == committed, 'Unexpected committed index changes')
        check(inspect_compat(compat, state, user) == snapshot, 'Compatibility transfer drift')
        check(registry_snapshot(registry, initial) == registry_seed, 'Registry transfer drift')
        with owner(python, env, origin) as (last, client):
            if confined:
                verify_content_cookie(client, content_url, cookie, digest)
                check(protected_snapshot(root)[ticket_key] == protected[ticket_key], 'Media ticket key drift')
            token, recovered = base._login(client, *credentials)
            check(user == recovered, 'Identity changed')

            def fetch():
                return body(base._get_progress(client, token, work, edition))['progress']

            reads = loaded_reads(fetch, expected)
            closed = takeover(survivor, request, lease, registry, registry_seed)
            exact(fetch(), expected)
            invalid_access(client, event, master)
            check(playback(client, *state, user) == assets, 'HLS content changed')
            check(inspect_compat(compat, state, user) == snapshot and
                  inspect(index, expected, package=package) == after, 'Successor read mutation')
            if committed:
                shutil.rmtree(package)
                check(client.get(master).status_code == 404, 'Missing package served')
            check(client.post('/Sessions/Playing/Stopped', headers=headers, json=event).status_code == 204,
                  'Session cleanup failed')
            check(not list(hls_root.iterdir()) and client.get(master).status_code in (401, 404)
                  and compat_json(client.get('/Sessions', headers=headers)) == []
                  and compat_json(client.get('/Users/Me', headers=headers))['Id'] == user,
                  'Stale playback after cleanup')
            exact(fetch(), expected)
            check(last.poll() is None, 'Successor exited early')
        inspect_compat(compat, state, user, stopped=True)
        registry_snapshot(registry, *closed)
        check(inspect(index, expected, package=package, stopped=True)[1] == after[1], 'Cleanup index drift')
    result = dict(rust_contender_refused=True, python_contender_refused=True,
                landlock_denials_verified=confined, inherited_fd_refused=confined,
                rust_commits=int(before != after), rust_sigkill=True,
                shared_lease_recovered=True, stale_commands_refused=True, replacement_closed=True,
                compat_user_recovered=True, existing_hls_recovered=True, invalid_credentials_denied=True,
                missing_package_checked=committed, hls_cleaned=True, duplicate_compat_mutations=False,
                successor_gets=reads, position_ms=expected['position_ms'], sqlite_integrity=True)
    if confined:
        result['landlock_denial_groups'] = list(DENIAL_GROUPS)
        result['original_media_cookie_recovered'] = True
    return result


def run_rehearsal(helper=DEFAULT_HELPER, *, confined=False):
    return dict(ok=True, scope='synthetic-linux-same-root', rust_writer_qualified=False,
                after_commit=run_case(helper, committed=True, confined=confined),
                before_commit=run_case(helper, committed=False, confined=confined))


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--helper', type=Path, default=DEFAULT_HELPER)
    parser.add_argument('--confined', action='store_true', help='require Linux Landlock ABI >= 3')
    try:
        args = parser.parse_args()
        print(json.dumps(run_rehearsal(args.helper, confined=args.confined), sort_keys=True))
    except Exception as exc:
        reason = str(exc) if isinstance(exc, RehearsalError) else type(exc).__name__
        print(json.dumps({'ok': False, 'error': reason}), file=sys.stderr)
        sys.exit(1)
