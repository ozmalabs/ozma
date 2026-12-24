"""Build the ControllerEdge stream corpus in a private, empty test directory."""

import json
import hashlib
import logging
import os
from pathlib import Path
import sys
from dataclasses import replace


def mutations(root, pipe):
    """Only compatibility state, without building a controller or loading JWT keys."""
    import secrets
    import sqlite3
    from jellyfin_compat import JellyfinCompatibilityRuntime
    from users import UserManager

    def send(**fields):
        print(json.dumps(fields), file=pipe, flush=True)

    users = UserManager(root / 'users.json')
    password = secrets.token_urlsafe(32)
    for name in ('viewer', 'other'):
        users.create_user(name, name.title(), password=password)
    db = root / 'compat.sqlite'
    runtime = JellyfinCompatibilityRuntime(user_manager=users, database_path=db)
    login, viewer = runtime.authenticate('viewer', password)
    foreign, other = runtime.authenticate('other', password)
    run = secrets.token_hex(32)
    with sqlite3.connect(db) as conn:
        conn.execute('CREATE TABLE ozma_parity_authenticated_fixture(run_id TEXT PRIMARY KEY,viewer TEXT NOT NULL)')
        conn.execute('INSERT INTO ozma_parity_authenticated_fixture VALUES(?,?)', (run, viewer.id))
    item = runtime.compat_item_id(viewer.id, 'viewer:edge', 'jellyfin', 'movie')
    binding = (viewer.id, item, 'offer', 'grant')
    ticket = runtime.issue_stream_ticket(login, *binding)
    session = runtime.create_playback_session(login, *binding)
    if sys.argv[1:] == ['sessions']:
        sibling, _ = runtime.authenticate('viewer', password)
        other_session = runtime.create_playback_session(foreign, other.id, item, 'offer', 'grant')
        reference = runtime.create_playback_session(login, *binding, duration_ticks=100,
                                                    device_id='é' * 140, device_name='screen')
        send(run=run, viewer=viewer.id, item=item, login=login, foreign=foreign,
             sibling=sibling, other_session=other_session, session=session)
        return session_checks(runtime, login, binding, reference, session, ticket,
                              foreign, other.id, other_session, send)
    if sys.argv[1:] == ['crash-seed']:
        second = runtime.issue_stream_ticket(login, *binding)
        another = runtime.create_playback_session(login, *binding)
        stale = runtime.issue_stream_ticket(login, *binding)
        unrelated = runtime.issue_stream_ticket(foreign, other.id, item, 'offer', 'grant')
        assert runtime.revoke_stream_ticket(stale)
        send(run=run, viewer=viewer.id, other=other.id, item=item, login=login,
             tickets=[ticket, second], foreign=foreign, unrelated=unrelated,
             sessions=[session, another], stale=stale)
        return
    send(run=run, viewer=viewer.id, other=other.id, item=item, login=login,
         ticket=ticket, foreign=foreign, session=session)

    rust = json.loads(sys.stdin.readline())
    token = rust['login']
    assert runtime.authorize(token).id == viewer.id
    for parent, child in ((login, rust['cross']), (token, rust['ticket'])):
        result = runtime.authorize_stream_ticket(child, item)
        assert result['token_hash'] == hashlib.sha256(parent.encode()).hexdigest()
        assert (result['user_id'], result['offer_id'], result['grant_id']) == (viewer.id, 'offer', 'grant')
        assert runtime.stream_ticket_is_active(result, item)
        assert runtime.authorize_stream_ticket(child, 'wrong') is None
    assert runtime.revoke_stream_ticket(rust['ticket'])
    assert not runtime.revoke_stream_ticket(rust['ticket'])
    assert runtime.authorize(token).id == viewer.id
    send(cross=runtime.issue_stream_ticket(token, *binding))

    assert sys.stdin.readline() == 'rollback\n'
    assert runtime.authorize(login).id == viewer.id
    assert runtime.authorize_stream_ticket(ticket, item) is None
    assert runtime.authorize_stream_ticket(rust['cross'], item) is not None
    assert runtime.playback_session(session, viewer.id, login)['state'] == 'created'
    send(rolled_back=True)

    assert sys.stdin.readline() == 'revoked\n'
    assert runtime.authorize(login) is None
    assert runtime.authorize_stream_ticket(rust['cross'], item) is None
    with sqlite3.connect(db) as conn:
        assert conn.execute("SELECT state,stopped_at=updated_at FROM compat_sessions WHERE session_id=?",
                            (session,)).fetchone() == ('stopped', 1)
    assert runtime.authorize(foreign).id == other.id
    assert runtime.revoke(token)
    assert not runtime.revoke(token)
    send(revoked=True)


def session_checks(runtime, login, binding, reference, session, ticket,
                   foreign, other, other_session, send):
    import sqlite3
    import uuid

    viewer, item, _, _ = binding
    rust = json.loads(sys.stdin.readline())['id']
    assert uuid.UUID(rust).version == 4
    authorized = runtime.authorize_stream_ticket(ticket, item)

    def compare():
        actual = runtime.playback_session(rust, viewer, login)
        expected = runtime.playback_session(reference, viewer, login)
        for key in ('token_hash', 'user_id', 'item_id', 'offer_id', 'grant_id', 'device_id',
                    'device_name', 'duration_ticks', 'position_ticks', 'is_paused', 'state'):
            assert actual[key] == expected[key]
        assert actual['started_at'] <= actual['updated_at']
        assert actual['stopped_at'] == (actual['updated_at'] if actual['state'] == 'stopped' else None)
        assert runtime.playback_session_is_active_for_ticket(rust, item, authorized) == (actual['state'] != 'stopped')
        assert runtime.playback_session(rust, other, foreign) is None
        with sqlite3.connect(runtime.database_path) as conn:
            assert conn.execute('SELECT count(*) FROM compat_sessions').fetchone() == (4,)

    compare()
    send(created=True)
    for position, paused in ((10, False), (10, False), (140, True), (None, False), (4, None)):
        assert sys.stdin.readline() == 'event\n'
        assert runtime.update_playback_session(reference, viewer, login, position_ticks=position,
                                               is_paused=paused, start=True)
        compare()
        assert {s['session_id'] for s in runtime.active_playback_sessions(viewer, login)} == {rust, reference}
        send(matched=True)

    # Mutate Rust's row in Python. Rust must retain both fields on an empty event.
    assert runtime.update_playback_session(rust, viewer, login, position_ticks=42, is_paused=True)
    assert runtime.update_playback_session(reference, viewer, login, position_ticks=42, is_paused=True)
    send(updated=True)
    assert sys.stdin.readline() == 'stop\n'
    assert runtime.stop_playback_session(reference, viewer, login)
    compare()
    assert not runtime.update_playback_session(rust, viewer, login, position_ticks=90, is_paused=False, start=True)
    assert not runtime.stop_playback_session(rust, viewer, login)
    assert runtime.playback_session(session, viewer, login)['position_ticks'] == 123
    idle = runtime.create_playback_session(login, *binding)
    with sqlite3.connect(runtime.database_path) as conn:
        conn.execute('UPDATE compat_sessions SET updated_at=1 WHERE session_id=?', (idle,))
    send(idle=idle)
    assert sys.stdin.readline() == 'idle\n'
    # Check before runtime.playback_session can itself expire an idle row.
    with sqlite3.connect(runtime.database_path) as conn:
        assert conn.execute('SELECT state,position_ticks,stopped_at=updated_at FROM compat_sessions '
                            'WHERE session_id=?', (idle,)).fetchone() == ('stopped', 0, 1)
    assert runtime.revoke(login)
    send(revoked=True)
    assert sys.stdin.readline() == 'done\n'
    assert runtime.playback_session(session, viewer, login)['state'] == 'stopped'
    assert runtime.playback_session(other_session, other, foreign)['state'] == 'created'
    assert not runtime.active_playback_sessions(viewer, login)
    send(done=True)


def crash_readback(root, pipe):
    """First SQLite opener after SIGKILL. Never issue or retry a credential."""
    import sqlite3
    import time
    from jellyfin_compat import JellyfinCompatibilityRuntime
    from users import UserManager

    seed = json.loads(sys.stdin.readline())
    login, viewer, item = seed['login'], seed['viewer'], seed['item']
    committed = seed['after']
    revoked = committed and seed['operation'] == 'revoke'
    issued = committed and seed['operation'] in ('issue', 'playback_info')
    allocated = committed and seed['operation'] == 'playback_info'
    db = root / 'compat.sqlite'

    def digest(value):
        return hashlib.sha256(value.encode()).hexdigest()

    def snapshot():
        with sqlite3.connect(db) as conn:
            assert conn.execute('PRAGMA integrity_check').fetchall() == [('ok',)]
            assert conn.execute('SELECT * FROM ozma_parity_authenticated_fixture').fetchall() == [
                (seed['run'], viewer)]
            return tuple(conn.execute(f'SELECT * FROM {table} ORDER BY 1').fetchall()
                         for table in ('compat_tokens', 'compat_stream_tickets', 'compat_sessions'))

    before = snapshot()
    tokens, tickets, sessions = before
    assert len(tokens) == 2
    parent = digest(login)
    [stamp] = [row[3] for row in tokens if row[:2] == (parent, viewer)]
    assert (stamp is not None) == revoked
    ids = {row[0] for row in sessions}
    assert set(seed['sessions']) <= ids and len(ids) == len(seed['sessions']) + int(allocated)
    with sqlite3.connect(db) as conn:
        if allocated:
            [new] = ids - set(seed['sessions'])
            assert conn.execute('SELECT item_id,offer_id,grant_id,device_id,device_name FROM compat_sessions '
                                'WHERE session_id=?', (new,)).fetchone() == (item, 'offer', 'grant', 'synthetic', 'fixture')
        states = conn.execute('SELECT session_id,token_hash,user_id,state,updated_at,stopped_at,'
                              'position_ticks,is_paused FROM compat_sessions').fetchall()
    for sid, token_hash, user_id, state, updated, stopped, position, paused in states:
        assert (token_hash, user_id) == (parent, viewer)
        target = committed and sid == seed['sessions'][0]
        progressed = target and seed['operation'] == 'progress'
        assert (position, paused) == ((12345678, 1) if progressed else (0, 0))
        if revoked:
            assert state == 'stopped' and stopped == updated == stamp
        elif target and seed['operation'] == 'stop':
            assert state == 'stopped' and stopped == updated
        elif progressed:
            assert state == 'playing' and stopped is None
        else:
            assert state == 'created' and stopped is None

    # A successful issue clears a revoked row and inserts exactly one fresh
    # hash. A precommit death must preserve the stale row and insert nothing.
    rows = {row[0]: row for row in tickets if row[1] == parent}
    assert len(tickets) == len(rows) + 1
    known = {digest(value) for value in seed['tickets']}
    if revoked:
        assert not rows
    elif issued:
        assert known <= rows.keys() and digest(seed['stale']) not in rows
        [fresh] = rows.keys() - known
        assert len(fresh) == 64 and bytes.fromhex(fresh).hex() == fresh
        assert rows[fresh][1:6] == (parent, viewer, item, 'offer', 'grant')
        assert rows[fresh][6] > int(time.time()) and rows[fresh][7] is None
    else:
        assert rows.keys() == known | {digest(seed['stale'])}
        assert rows[digest(seed['stale'])][7] is not None

    runtime = JellyfinCompatibilityRuntime(user_manager=UserManager(root / 'users.json'), database_path=db)
    user = runtime.authorize(login)
    assert (user is None) if revoked else (user.id == viewer)
    for value in seed['tickets']:
        binding = runtime.authorize_stream_ticket(value, item)
        assert (binding is None) if revoked else runtime.stream_ticket_is_active(binding, item)
    assert runtime.authorize(seed['foreign']).id == seed['other']
    assert runtime.authorize_stream_ticket(seed['unrelated'], item)['user_id'] == seed['other']
    assert snapshot() == before
    # Only an opaque state fingerprint crosses the private pipe. A second
    # restart must give the same fingerprint, including the lost ticket hash.
    print(digest(repr(before)), file=pipe, flush=True)


def hls_fixture(root, pipe, app, item, session, cases):
    import secrets
    import sqlite3
    from datetime import datetime, timedelta, timezone
    from delivery_offers import OfferGrant
    from fastapi.testclient import TestClient

    runtime = app.state.jellyfin_compat_runtime
    index, _, scope, viewer = app.state.media_catalog_runtime
    named = {case[0]: case for case in cases}
    login = named['fallback-emby'][2]
    foreign = named['wrong-user'][2]
    password = secrets.token_urlsafe(32)
    runtime.user_manager.update_user(viewer, password=password)
    sibling, _ = runtime.authenticate('viewer', password)
    reference, _ = runtime.authenticate('viewer', password)
    run = secrets.token_hex(32)
    base = root / 'hls'
    base.mkdir(mode=0o700)
    os.environ['OZMA_MEDIA_HLS_ROOT'] = str(base)
    catalog = root / 'catalog.sqlite'
    catalog.chmod(0o600)
    real = sys.argv[1:] == ['hls-expiry']
    with sqlite3.connect(runtime.database_path) as auth, sqlite3.connect(catalog) as db:
        for conn in (auth, db):
            conn.execute('CREATE TABLE ozma_parity_authenticated_fixture(run_id TEXT PRIMARY KEY,viewer TEXT NOT NULL)')
            conn.execute('INSERT INTO ozma_parity_authenticated_fixture VALUES(?,?)', (run, viewer))
        auth.execute('CREATE TABLE ozma_parity_pending_hls(play TEXT PRIMARY KEY,hls TEXT UNIQUE NOT NULL)')
        db.execute('CREATE TABLE ozma_parity_packages(play TEXT PRIMARY KEY,hls TEXT UNIQUE NOT NULL, '
                   'dev INTEGER,ino INTEGER,retired INTEGER DEFAULT 0, manifest TEXT)')
        db.execute('CREATE TABLE ozma_parity_schedule(singleton INTEGER PRIMARY KEY,next_tick INTEGER NOT NULL)')
        db.execute('INSERT INTO ozma_parity_schedule VALUES(1,0)')

    if real:
        import shutil
        from media_hls import (cleanup_expired_hls_packages, inspect_published_hls_vod,
                               package_hls_vod)
        offer = index.get_delivery_offer(scope, 'offer')
        template = root / 'template'
        template.mkdir(mode=0o700)
        package = package_hls_vod(root / 'source/sample.mp4',
                                  expected_source_sha256=offer.verified_readiness_evidence.content_sha256,
                                  source_revision=offer.source_revision, staging_root=template,
                                  segment_seconds=1, maximum_variants=1,
                                  maximum_output_bytes=4 * 1024**2, minimum_free_bytes=0,
                                  timeout_seconds=30)
        assert len(package.variants) == 1 and package.variants[0].segment_count >= 2
    deadline = datetime.now(timezone.utc).replace(microsecond=0) + timedelta(hours=1)

    def attach(token, play=None, offset=0):
        play = play or runtime.create_playback_session(token, viewer, item, 'offer', 'grant')
        hls = secrets.token_hex(16)
        path = base / hls
        index.reserve_hls_session(hls, scope, 'offer', 'grant', path, reserved_bytes=4 * 1024**2,
                                  expires_at=deadline + timedelta(seconds=offset),
                                  maximum_scope_sessions=4)
        manifest = None
        if real:
            shutil.copytree(package.root, path)
            size = package.total_bytes
            inspect_published_hls_vod(path, expected_total_bytes=size)
            manifest = json.dumps({str(p.relative_to(path)): [p.stat().st_dev, p.stat().st_ino,
                hashlib.sha256(p.read_bytes()).hexdigest() if p.is_file() else None]
                for p in path.rglob('*')})
        else:
            path.mkdir(mode=0o700)
            master = path / 'master.m3u8'
            master.write_text(f'#EXTM3U\n#synthetic:{run}:{hls}\n')
            master.chmod(0o600)
            size = master.stat().st_size
        index.publish_hls_session(hls, total_bytes=size)
        runtime.bind_hls_session(play, hls)
        with sqlite3.connect(catalog) as db:
            db.execute('INSERT INTO ozma_parity_packages(play,hls,dev,ino,manifest) VALUES(?,?,?,?,?)',
                       (play, hls, path.stat().st_dev, path.stat().st_ino, manifest))
        return play, hls

    if real:
        py_play, py_id = attach(reference, offset=-60)
        target, hls = attach(login, session)
        keep, retained = attach(login)
        other, future = attach(sibling, offset=600)
        with TestClient(app) as client:
            assert client.post('/Sessions/Logout', headers={'X-Emby-Token': reference}).status_code == 204
        at = deadline - timedelta(seconds=60)
        assert cleanup_expired_hls_packages(index, base, at=at - timedelta(seconds=1)) == 0
        assert (base / py_id / 'master.m3u8').is_file()
        assert cleanup_expired_hls_packages(index, base, at=at) == 1
        assert not (base / py_id).exists() and runtime.hls_session_for_playback(py_play) == py_id
        json.dump(dict(viewer=viewer, run=run, login=login, sibling=sibling, item=item, play=target, hls=hls,
                       keep=keep, retained=retained, other=other, future=future,
                       deadline=int(deadline.timestamp())), pipe)
        return

    py_stop, py_id = attach(reference)
    py_logout, py_keep = attach(reference)
    target, hls = attach(login, session)
    keep, retained = attach(login)
    with TestClient(app) as client:
        headers = {'X-Emby-Token': reference}
        body = {'PlaySessionId': py_stop, 'ItemId': item}
        assert index.revoke_offer_grant(scope, 'grant')
        index.put_offer_grant(OfferGrant(grant_id='replacement', offer_id='offer',
                                         principal_scope=scope, permissions=frozenset({'playback.read'})))
        assert client.post('/Sessions/Playing/Progress', json=body, headers=headers).status_code == 403
        assert client.post('/emby/Sessions/Playing/Stopped', json=body, headers=headers).status_code == 204
        assert runtime.hls_session_for_playback(py_stop) is None and not (base / py_id).exists()
        assert client.post('/Sessions/Logout', headers=headers).status_code == 204
        assert runtime.hls_session_for_playback(py_logout) == py_keep
        assert runtime.playback_session(py_logout, viewer, reference)['state'] == 'stopped'
        assert (base / py_keep / 'master.m3u8').is_file()
    # A different, active login must also survive the Rust stop and logout.
    other = runtime.create_playback_session(sibling, viewer, item, 'offer', 'replacement')
    json.dump(dict(viewer=viewer, run=run, login=login, foreign=foreign, sibling=sibling,
                   item=item, play=target, hls=hls, keep=keep, retained=retained,
                   py_keep=py_keep, other=other), pipe)


def hls_readback(root, pipe):
    import sqlite3
    from jellyfin_compat import JellyfinCompatibilityRuntime
    from users import UserManager

    seed = json.loads(sys.stdin.readline())
    runtime = JellyfinCompatibilityRuntime(user_manager=UserManager(root / 'users.json'),
                                          database_path=root / 'compat.sqlite')
    viewer, login = seed['viewer'], seed['login']
    assert runtime.playback_session(seed['play'], viewer, login)['state'] == 'stopped'
    assert runtime.hls_session_for_playback(seed['play']) is None
    assert runtime.hls_session_for_playback(seed['keep']) == seed['retained']
    assert runtime.playback_session(seed['keep'], viewer, login)['state'] == ('stopped' if seed['logout'] else 'created')
    assert (runtime.authorize(login) is None) == seed['logout']
    assert runtime.playback_session(seed['other'], viewer, seed['sibling'])['state'] == 'created'
    with sqlite3.connect(root / 'catalog.sqlite') as db:
        assert {r[0] for r in db.execute('SELECT session_id FROM media_hls_sessions')} == {seed['retained'], seed['py_keep']}
    for key in ('retained', 'py_keep'):
        assert (root / 'hls' / seed[key] / 'master.m3u8').is_file()
    assert (root / 'hls' / seed['hls']).exists() == seed['pending']
    print('ok', file=pipe)


def expiry_readback(root, pipe):
    import sqlite3
    from media_hls import inspect_published_hls_vod
    from jellyfin_compat import JellyfinCompatibilityRuntime
    from users import UserManager

    seed = json.loads(sys.stdin.readline())
    runtime = JellyfinCompatibilityRuntime(user_manager=UserManager(root / 'users.json'),
                                          database_path=root / 'compat.sqlite')
    assert runtime.authorize(seed['login']) is None
    for play, package in [('play', 'hls'), ('keep', 'retained')]:
        assert runtime.hls_session_for_playback(seed[play]) == seed[package]
        assert runtime.playback_session(seed[play], seed['viewer'], seed['login'])['state'] == 'stopped'
        assert not (root / 'hls' / seed[package]).exists()
    assert runtime.hls_session_for_playback(seed['other']) == seed['future']
    with sqlite3.connect(root / 'catalog.sqlite') as db:
        [(remaining, size)] = db.execute('SELECT session_id,total_bytes FROM media_hls_sessions').fetchall()
    assert remaining == seed['future']
    inspect_published_hls_vod(root / 'hls' / remaining, expected_total_bytes=size)
    print('ok', file=pipe)


def capture(pipe):
    root = Path.cwd()
    repo = Path(__file__).resolve().parents[2]
    sys.path[:0] = [str(repo), str(repo / 'controller'),
                    str(repo / 'ozma-controller/tests/fixtures')]
    if sys.argv[1:] == ['crash-readback']:
        return crash_readback(root, pipe)
    if sys.argv[1:] == ['hls-readback']:
        return hls_readback(root, pipe)
    if sys.argv[1:] == ['expiry-readback']:
        return expiry_readback(root, pipe)
    assert not any(root.iterdir())
    if sys.argv[1:] in (['mutations'], ['crash-seed'], ['sessions']):
        return mutations(root, pipe)
    from fastapi.testclient import TestClient
    from media_credential_edge import setup
    from delivery_offers import OfferGrant
    from media_index import ProviderMediaItem

    app, item, session, cases = setup(root)
    runtime = app.state.jellyfin_compat_runtime
    index, _, scope, viewer = app.state.media_catalog_runtime
    # Use the shared reader's lowercase provider ID and explicit video facts.
    index.sync('jellyfin', scope, [ProviderMediaItem(
        'jellyfin', 'movie', scope, 'Sample', 'movie', 'rev', {}, provider_ids={'tmdb': '123'},
    )], completed=True, cursor='direct')
    offer = index.get_delivery_offer(scope, 'offer')
    evidence = replace(offer.verified_readiness_evidence, width=offer.width,
                       height=offer.height, video_codec=offer.video_codec)
    if sys.argv[1:] == ['hls-expiry']:
        import subprocess
        source = root / 'source/sample.mp4'
        subprocess.run(['ffmpeg', '-nostdin', '-loglevel', 'error', '-y', '-f', 'lavfi',
                        '-i', 'testsrc2=size=640x360:rate=24', '-f', 'lavfi',
                        '-i', 'sine=frequency=440:sample_rate=48000', '-t', '2.5',
                        '-c:v', 'libx264', '-threads', '2', '-c:a', 'aac', str(source)],
                       check=True, timeout=30)
        evidence = replace(evidence, content_sha256=hashlib.sha256(source.read_bytes()).hexdigest())
    if sys.argv[1:] == ['loopback']:
        digest = hashlib.sha256()
        with (root / 'source/sample.mp4').open('wb') as source:
            for i in range(128):
                block = bytes([i]) * 65536
                source.write(block)
                digest.update(block)
        evidence = replace(evidence, content_sha256=digest.hexdigest())
    assert index.put_delivery_offer(replace(offer, verified_readiness_evidence=evidence))
    if sys.argv[1:] in (['hls-seed'], ['hls-expiry']):
        return hls_fixture(root, pipe, app, item, session, cases)
    users = [user.id for user in runtime.user_manager.list_users()]
    if sys.argv[1:] == ['loopback']:
        named = {case[0]: case for case in cases}
        extra = runtime.issue_stream_ticket(named['fallback-emby'][2], viewer, item, 'offer', 'grant')
        json.dump(dict(users=users, scope=scope, viewer=viewer, item=item,
                       login=named['fallback-emby'][2], ticket=named['ticket-alone'][1],
                       extra=extra, digest=evidence.content_sha256), pipe)
        return
    def batch(corpus):
        rows = []
        for prefix in ('', '/emby'):
            path = f'{prefix}/Videos/{item}/stream'
            for label, ticket, emby, auth, expected, *extra in corpus:
                query = 'PlaySessionId=' + session + ('&api_key=' + ticket if ticket else '')
                headers = []
                if extra:
                    headers.extend(extra)
                elif expected != 200:
                    headers.append(('range', 'bytes=32-' if expected == 416 else 'bytes=5-10'))
                if auth:
                    headers.append(('authorization', f'MediaBrowser Client="Edge", Token="{auth}"'))
                if emby:
                    headers.append(('x-emby-token', emby))
                response = client.get(path + '?' + query, headers=headers)
                status = response.status_code
                assert status == expected, label
                binding = runtime.authorize_stream_ticket(ticket, item) if ticket else None
                rows.append(dict(label=label, path=path, ticket=ticket, headers=headers,
                                 status=status, via_ticket=binding is not None,
                                 response_headers=dict(response.headers), body=list(response.content)))
        print(json.dumps(dict(users=users, scope=scope, viewer=viewer, rows=rows)),
              file=pipe, flush=True)
        assert sys.stdin.readline() == 'next\n'

    with TestClient(app) as client:
        batch(cases)
        named = {case[0]: case for case in cases}
        ticket = named['ticket-alone'][1]
        login = named['fallback-emby'][2]
        assert index.revoke_offer_grant(scope, 'grant')
        pinned = ('old-ticket', ticket, login, None, 403)
        batch([pinned, ('no-grant', None, login, None, 404)])
        index.put_offer_grant(OfferGrant(grant_id='replacement', offer_id='offer',
                                         principal_scope=scope, permissions=frozenset({'playback.read'})))
        fresh = runtime.issue_stream_ticket(login, viewer, item, 'offer', 'replacement')
        etag = '"' + evidence.content_sha256 + '"'
        batch([pinned, ('new-login-grant', None, login, None, 206),
               ('new-ticket', fresh, None, None, 206),
               ('suffix', fresh, None, None, 206, ('range', 'bytes=-4')),
               ('open', fresh, None, None, 206, ('range', 'bytes=12-')),
               ('clamp', fresh, None, None, 206, ('range', 'bytes=8-40'), ('if-range', etag)),
               ('changed', fresh, None, None, 200, ('range', 'bytes=8-'), ('if-range', '"old"')),
               ('multiple', fresh, None, None, 416, ('range', 'bytes=0-1,3-4'))])
        (root / 'source/sample.mp4').write_bytes(b'x' * 16)
        batch([('changed-source', fresh, None, None, 404)])


if __name__ == '__main__':
    logging.disable(logging.CRITICAL)
    with os.fdopen(os.dup(1), 'w') as pipe:
        os.dup2(2, 1)
        capture(pipe)
