"""Private compatibility assets, login and ticket fixtures; real Python GETs."""
import base64
import hashlib
import json
import os
import sqlite3
import uuid
from controller.media_index import MediaIndex
from shadow_controller_capture import SCOPE, ControllerHarness, IdentityKeyPair, SEED


def capture(root, private, accounts, open_client, db):
    alice, bob = accounts
    art = root / 'index/artwork'
    art.mkdir()
    os.environ.update(OZMA_MEDIA_HLS_ROOT=str(root / 'hls'), OZMA_MEDIA_ARTWORK_ROOT=str(art))
    (root / 'private/art-configured').write_text('fixture-user-1')
    (private / 'library-scope').write_text(SCOPE)
    (private / 'library-ids.json').write_text('{}')
    png = base64.b64decode('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=')
    native = sqlite3.connect(root / 'index/native.sqlite')
    hls = 'a'*32
    offer, grant, at = native.execute('SELECT offer_id,grant_id,expires_at FROM media_hls_sessions WHERE session_id=?', (hls,)).fetchone()
    with native:
        native.execute("INSERT INTO media_migration_runs VALUES('asset','jellyfin',?,?,1,0)", ('a'*64, at))
        for kind, number, file, data in [('Primary', 0, 'pixel', png), ('Backdrop', 2, 'large', png+bytes(8*1024**2-len(png))),
                                         ('Banner', 0, 'blocks', png+bytes(range(256))*257),
                                         ('Thumb', 0, 'bad', png), ('Logo', 0, 'link', png), ('Box', 0, 'short', png),
                                         ('Art', 0, '../outside', png), ('Disc', 0, 'missing', png)]:
            native.execute("""INSERT INTO media_migration_artwork VALUES('jellyfin',?,'item','fx-a',?,?,?,'image/png',?,?,'current','asset',?)""",
                           (SCOPE, kind, number, file, len(data), hashlib.sha256(data).hexdigest(), at))
            if file == 'link':
                (art / file).symlink_to('pixel')
            elif file != 'missing':
                (art / file).write_bytes(bytes(len(data)) if file == 'bad' else data[:3] if file == 'short' else data)
        native.execute("""INSERT INTO media_migration_artwork VALUES('jellyfin',?,'collection','box:1','Banner',0,'blocks','image/png',?,?,'current','asset',?)""",
                       (SCOPE, (art / 'blocks').stat().st_size, hashlib.sha256((art / 'blocks').read_bytes()).hexdigest(), at))
    ref = sqlite3.connect(private / 'native.sqlite')
    native.backup(ref)
    native.close()
    index = MediaIndex(private / 'native.sqlite')
    harness = ControllerHarness(private, private / 'native.sqlite', IdentityKeyPair.from_seed(SEED), 'artwork')
    samples = []
    for key in ['item/fx-a/Banner/0', 'item/fx-a/Backdrop/2', 'collection/box%3A1/Banner/0']:
        path = '/api/v1/media/catalog/artwork/' + key
        r = harness.client.get(path, headers=harness.auth(user_id='fixture-user-1', scopes=('read',))['headers'])
        assert r.status_code == 200
        samples.append(dict(path=path, length=len(r.content), digest=hashlib.sha256(r.content).hexdigest(),
                            headers={k: r.headers[k] for k in ['content-type', 'content-length', 'cache-control', 'etag']}))
    (private / 'native-art.json').write_text(json.dumps(samples))
    client = open_client()
    runtime = client.app.state.jellyfin_compat_runtime
    item = runtime.compat_item_id(alice, SCOPE, 'jellyfin', 'fx-a')
    foreign = runtime.compat_item_id(bob, SCOPE, 'jellyfin', 'fx-a')
    tokens = [client.post('/Users/AuthenticateByName', json={'Username': n, 'Pw': 'synthetic-'+n}).json()['AccessToken']
              for n in ['one', 'two', 'one']]
    play = runtime.create_playback_session(tokens[0], alice, item, offer, grant)
    runtime.bind_hls_session(play, hls)
    tickets = [runtime.issue_stream_ticket(tokens[i], accounts[i % 2], item, offer, grant, ttl_seconds=3600) for i in range(3)]
    tickets.append(runtime.issue_stream_ticket(tokens[0], alice, item, offer, 'wrong'))
    other_play = runtime.create_playback_session(tokens[1], bob, item, offer, grant)
    with sqlite3.connect(root / 'compat/compat.sqlite') as target:
        db.backup(target)
    (private / 'assets.json').write_text(json.dumps(dict(tokens=tokens, tickets=tickets, item=item, play=play, grant=grant)))
    cases = []

    def get(path, status=200, *, user=None, ticket=None, restart=False, sql='', compat='', abi=False):
        nonlocal client
        if restart:
            client.close()
            client = open_client()
        client.app.state.media_catalog_runtime = (index, None, SCOPE, alice)
        if sql:
            ref.executescript(sql)
        if compat:
            db.executescript(compat)
        headers = {} if user is None else {'X-Emby-Token': tokens[user]}
        target = path if ticket is None else path+'?api_key='+tickets[ticket]+'&PlaySessionId='+play
        if abi == 'duplicate':
            target = target.replace('?api_key=', '?api_key=invalid&api_key=')
        if abi == 'reverse':
            target += '&api_key=invalid'
        r = client.get(target, headers=headers)
        assert r.status_code == status, (path, r.status_code, status)
        if status == 200 and path.endswith('.m3u8'):
            assert r.text.count(tickets[ticket]) == 1 and '\n/Videos/' in r.text
        keys = ['content-type', 'cache-control', 'etag', 'x-content-type-options']
        cases.append(dict(path=path, user=user, ticket=ticket, restart=restart, status=status, sql=sql, compat=compat,
                          abi=abi, headers={k:r.headers[k] for k in keys if k in r.headers}, length=len(r.content),
                          digest=hashlib.sha256(r.content).hexdigest(), error=r.json() if status != 200 else None))

    image = f'/Items/{item}/Images/'
    base = f'/Videos/{item}/hls/{play}/{hls}/'
    master = base+'master.m3u8'
    segment = base+'240p/segment_00000.ts'
    for prefix in ['', '/emby']:
        get(prefix+image+'Primary', user=0, restart=bool(prefix))
        get(prefix+image+'Primary/0', user=2)
        get(prefix+image+'Banner/0', user=2)
        get(prefix+image+'Backdrop/2', user=0)
        get(prefix+image+'Backdrop?image_index=2', user=0)
        get(prefix+image+'Primary', 401)
        get(prefix+image+'Primary/0', 403, user=1)
        get(prefix+image.replace(item, foreign)+'Primary', 404, user=0)
        get(prefix+image+'Primary/3', 404, user=0)
        for kind in ['Thumb', 'Logo', 'Box', 'Art', 'Disc']:
            get(prefix+image+kind, 503, user=0)
        for path in [master, base+'240p/index.m3u8', segment]:
            get(prefix+path, ticket=0)
            get(prefix+path, 401)
        get(prefix+master, 401, user=0, abi=True)
        get(prefix+master, ticket=0, abi='duplicate')
        get(prefix+master, 401, ticket=0, abi='reverse')
        get(prefix+master, ticket=0, user=1)
        get(prefix+base+'240p/segment_00001.ts', 404, ticket=0)
        get(prefix+master.replace(item, foreign), 401, ticket=0)
        get(prefix+master.replace(play, str(uuid.uuid4())), 404, ticket=0)
        get(prefix+master.replace(hls, 'b'*32), 404, ticket=0)
        for other in [1, 2, 3]:
            get(prefix+segment, 404, ticket=other)
    get(master.replace(play, other_play), 403, ticket=1,
        compat=f"UPDATE compat_session_hls SET play_session_id='{other_play}'")
    get(master, 404, ticket=0)
    get(master, 404, ticket=0, compat=f"UPDATE compat_session_hls SET play_session_id='{play}'; UPDATE compat_sessions SET state='stopped' WHERE session_id='{play}'")
    get(master, ticket=0, compat=f"UPDATE compat_sessions SET state='playing' WHERE session_id='{play}'")
    get(segment, 404, ticket=0, sql=f"UPDATE media_offer_grants SET revoked_at=valid_from WHERE principal_scope='{SCOPE}' AND grant_id='{grant}'")
    get(master, 404, ticket=0, restart=True)
    get(image+'Primary', user=0)
    get(image+'Primary', 404, user=0, sql=f"UPDATE media_migration_artwork SET state='stale' WHERE principal_scope='{SCOPE}' AND image_type='Primary'")
    get(master, ticket=0, sql=f"UPDATE media_offer_grants SET revoked_at=NULL WHERE principal_scope='{SCOPE}' AND grant_id='{grant}'")
    get(master, 401, ticket=0, compat='UPDATE compat_stream_tickets SET revoked_at=unixepoch()')
    get(segment, 401, ticket=0, compat='UPDATE compat_stream_tickets SET revoked_at=NULL,expires_at=0')
    get(segment, 401, ticket=0, compat='UPDATE compat_stream_tickets SET expires_at=unixepoch()+3600; UPDATE compat_tokens SET revoked_at=unixepoch()')
    get(image+'Backdrop/2', 401, user=0, restart=True)
    return cases
