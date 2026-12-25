"""Authenticated client helpers and session maintenance on disposable stores."""
import hashlib
from shadow_controller_capture import SCOPE


def compare(open_client, client, db, index, reference, accounts, tokens, ids, foreign, shows):
    alice, bob = accounts
    tokens.append(client.post('/Users/AuthenticateByName', json={'Username': 'one', 'Pw': 'synthetic-one'}).json()['AccessToken'])
    hashes = [hashlib.sha256(t.encode()).hexdigest() for t in tokens]
    item = ids[SCOPE]['items']['fx-a']
    view = ids[SCOPE]['views']['movie']
    cases = []

    def check(path, status=200, *, who=0, size=None, scope=SCOPE, restart=False, sql='', seed=None,
              lost=False, logout=False):
        nonlocal client
        if restart:
            client.close()
            client = open_client()
        client.app.state.media_catalog_runtime = (index, None, scope, alice) if scope else None
        if sql:
            reference.executescript(sql)
        if seed:
            with db:
                for row in seed:
                    db.execute('''INSERT INTO compat_sessions(session_id,token_hash,user_id,item_id,offer_id,grant_id,
                               device_id,device_name,started_at,updated_at,position_ticks,is_paused,state,stopped_at)
                               VALUES(?,?,?,?,?,?,?,?,unixepoch()+?,unixepoch()+?,?,?,?,unixepoch()+?)''',
                               (row[0], hashes[row[1]], *row[2:]))
        headers = {} if who is None else {'X-Emby-Token': tokens[who]}
        if logout:
            assert client.post('/Sessions/Logout', headers=headers).status_code == 204
        before = db.execute('PRAGMA data_version').fetchone()
        if size is None:
            r = client.get(path, headers=headers)
        else:
            r = client.post(path, content=b'x'*size, headers=headers)
            assert before == db.execute('PRAGMA data_version').fetchone()
        assert r.status_code == status, (path, r.status_code, status)
        binary = r.headers.get('content-type') == 'application/octet-stream'
        if binary:
            assert r.headers['cache-control'] == 'no-store' and 1 <= len(r.content) <= 5000000
            assert not any(r.content)
        doc = hashlib.sha256(r.content).hexdigest() if binary else r.json() if r.content else None
        rows = db.execute('''SELECT session_id,state,position_ticks,is_paused,stopped_at IS NOT NULL
                             FROM compat_sessions ORDER BY session_id''').fetchall()
        cases.append(dict(path=path, status=status, who=who, size=size, scope=scope, restart=restart, sql=sql,
                          seed=seed, lost=lost, logout=logout, body=doc, rows=rows, binary=binary, length=len(r.content)))
        return doc

    def session(key, i, *, owner=0, state='playing', age=0, mapped=item, grant='grant:fixture:fx-a', login=0):
        return [key, login, accounts[owner], mapped, 'offer:fixture:fx-a', grant, 'device-'+key, 'TV-'+key,
                i, age, 12345+abs(i), i % 2, state, -3000000 if state == 'stopped' else None]

    sessions = [session('first', -2), session('second', -1), session('alternate', -3, login=2),
                session('hidden-mismatch', -4, mapped=ids[SCOPE]['items']['fx-b']),
                session('hidden-grant', -5, grant='wrong'), session('hidden-unmapped', -6, mapped=foreign),
                session('created', -7, state='created'), session('idle', -50000, age=-50000),
                session('old', -4000000, state='stopped'), session('foreign', -60000, owner=1, login=1, age=-60000)]
    uid = '?userId='+alice
    prefs = '/DisplayPreferences/usersettings'+uid
    cap = '/Sessions/Capabilities/Full'
    bitrate = '/Playback/BitrateTest'
    related = [f'/Items/{item}/{p}' for p in ('Ancestors', 'Collections', 'Similar', 'ThemeMedia')]
    intros = f'/Users/{alice}/Items/{item}/Intros'
    check(related[0], 404)
    check('/Items')
    check('/Items', scope=shows)
    check('/Sessions', 403, who=1, seed=sessions)
    for prefix in ['', '/emby']:
        paths = [prefs+'&client=tv', *related, bitrate, '/Sessions', '/Shows/NextUp'+uid,
                 '/Studios'+uid+'&ParentId='+view, '/SyncPlay/List', intros]
        for path in paths:
            check(prefix+path, 401, who=None)
        check(prefix+cap, 401, who=None, size=1)
        for path in paths:
            result = check(prefix+path, restart=bool(prefix) and path == paths[0])
            if path == '/Sessions':
                assert [s['Id'] for s in result] == ['second', 'first']
        assert [s['Id'] for s in check(prefix+'/Sessions', who=2)] == ['alternate']
        for path in related:
            check(prefix+path+'?UserId='+bob, 404)
            check(prefix+path.replace(item, foreign), 404)
            check(prefix+path, 403, who=1)
        check(prefix+intros.replace(alice, bob), 404)
        check(prefix+intros.replace(item, foreign), 404)
        check(prefix+'/Studios'+uid+'&ParentId=missing', 404)
        check(prefix+'/Studios?USERID='+alice)
        check(prefix+'/Studios?userId='+bob, 404)
        check(prefix+'/Studios?userId='+bob, 403, who=1)
        check(prefix+'/Shows/NextUp?userId='+bob, who=1, scope='')
        check(prefix+'/Shows/NextUp?userId='+bob, 404)
        check(prefix+'/SyncPlay/List', who=1, scope='')
        check(prefix+prefs+'&client='+'a'*64)
        check(prefix+prefs+'&client='+'a'*65, 404)
        check(prefix+prefs.replace(alice, bob)+'&client=tv', 404)
        check(prefix+prefs, 404)
        check(prefix+prefs.replace('usersettings', 'UserSettings')+'&client=tv', 404)
        check(prefix+cap, 204, size=12, who=1, scope='')
        for n in [0, 65536, 65537]:
            check(prefix+cap, 413 if n > 65536 else 204, size=n)
        for size in ['1', '65537', '5000000', '0&Size=17']:
            check(prefix+bitrate+'?Size='+size)
        for size in ['bad', '-1', '0', '5000001']:
            check(prefix+bitrate+'?Size='+size, 400)
    for key in ['tv', 'ep']:
        check(related[0].replace(item, ids[shows]['items'][key]), scope=shows)
    check('/Sessions', 503, scope='')
    check('/Sessions', scope=shows)
    for prefix in ['', '/emby']:
        check(prefix+cap, 204, size=17, lost=True)
        check(prefix+'/Sessions', restart=True)
    # Seed an overfull table to distinguish LIMIT-before-authorization from filtering first.
    blocked = [session(f'hidden-{i}', i, grant='wrong') for i in range(32)]
    assert check('/Sessions', seed=blocked) == []
    assert check('/Sessions', who=2, sql=f"UPDATE media_offer_grants SET revoked_at=valid_from WHERE principal_scope='{SCOPE}' AND grant_id='grant:fixture:fx-a'") == []
    check(related[0])
    check(related[0], 404, sql=f"UPDATE provider_media_items SET freshness='stale' WHERE principal_scope='{SCOPE}' AND provider_item_id='fx-a'")
    check('/Sessions', 401, logout=True)
    check('/emby'+bitrate, 401, restart=True)
    check(cap, 401, size=1)
    check('/Sessions', who=2)
    return cases
