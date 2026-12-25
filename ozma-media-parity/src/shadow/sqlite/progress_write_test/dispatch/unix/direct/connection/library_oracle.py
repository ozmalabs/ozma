"""Capture library GETs and mapping effects from the controller on private copies."""
from datetime import datetime
import json
import sqlite3
import uuid

from controller.media_index import MediaIndex
from shadow_controller_capture import SCOPE


def capture(root, private, accounts, open_client, db, *, extras=False):
    alice, bob = accounts
    shows = 'viewer:shows'
    native = sqlite3.connect(root / 'index/native.sqlite')
    observed, = native.execute("SELECT observed_at FROM media_delivery_offers WHERE principal_scope=? AND offer_id='offer:fixture:fx-a'", (SCOPE,)).fetchone()
    with native:
        for key, played, ticks in [('fx-a', False, 12345678), ('fx-b', False, 300000000),
                                   ('fx-watched', True, 5), ('fx-zero', False, 0)]:
            raw = dict(Id=key, Path='hidden-path', MediaSources=['hidden-source'], ExternalUrls=['hidden-url'],
                       Overview='Safe overview', Genres=['Drama'], RunTimeTicks=100009999,
                       UserData=dict(Played=played, PlaybackPositionTicks=ticks, PlayCount=2, IsFavorite=True,
                                     PlayedPercentage=12.5, LastPlayedDate=observed, Key='hidden-key'))
            native.execute('UPDATE provider_media_items SET raw_reference=?,release_year=2025 WHERE principal_scope=? AND provider_item_id=?',
                           (json.dumps(raw), SCOPE, key))
        native.execute("INSERT INTO media_migration_runs VALUES('art','jellyfin',?,?,1,0)", ('a'*64, observed))
        native.execute("""INSERT INTO media_migration_artwork VALUES('jellyfin',?,'item','fx-a','Primary',0,
                       'hidden-path','image/png',10,?,'current','art',?)""", (SCOPE, 'b'*64, observed))
        for scope, key, title, kind in [(shows, 'tv', 'Series One', 'series'), (shows, 'ep', 'Pilot', 'episode'),
                                        ('viewer:foreign', 'fx-a', 'hidden-foreign', 'movie')]:
            native.execute('''INSERT INTO provider_media_items(provider,principal_scope,provider_item_id,title,title_key,
                           media_type,provider_ids,raw_reference,source_revision,observed_at,freshness)
                           VALUES('jellyfin',?,?,?,?,?,'{}',?,'r1',?,'fresh')''',
                           (scope, key, title, title.lower(), kind, json.dumps({'UserData': {'PlayCount': 1, 'Key': 'hidden-key'}}), observed))
    reference = sqlite3.connect(private / 'library.sqlite')
    native.backup(reference)
    index = MediaIndex(private / 'library.sqlite')
    authorize = index.authorize_delivery_offer
    index.authorize_delivery_offer = lambda *args: authorize(*args, at=datetime.fromisoformat(observed))
    client = open_client()
    runtime = client.app.state.jellyfin_compat_runtime
    tokens = [client.post('/Users/AuthenticateByName', json={'Username': name, 'Pw': 'synthetic-'+name}).json()['AccessToken']
              for name in ['one', 'two']]
    # Supply deterministic UUID inputs separately from the live mapping table.
    ids = {}
    for scope in [SCOPE, shows]:
        views = {kind: runtime.view_id(alice, scope, kind) for kind in ['movie', 'series', 'episode']}
        items = {key: str(uuid.uuid5(uuid.NAMESPACE_URL, f'ozma-media-item:{alice}:{scope}:jellyfin:{key}'))
                 for key, in native.execute('SELECT provider_item_id FROM provider_media_items WHERE principal_scope=?', (scope,))}
        ids[scope] = dict(items=items, views=views)
    (private / 'library-ids.json').write_text(json.dumps(ids))
    native.close()
    foreign = runtime.compat_item_id(bob, SCOPE, 'jellyfin', 'fx-a')
    with sqlite3.connect(root / 'compat/compat.sqlite') as worker:
        worker.execute('INSERT INTO compat_item_ids(compat_id,user_id,principal_scope,provider,provider_item_id) VALUES(?,?,?,?,?)',
                       (foreign, bob, SCOPE, 'jellyfin', 'fx-a'))
    if extras:
        from extras_oracle import compare
        return compare(open_client, client, db, index, reference, accounts, tokens, ids, foreign, shows)
    cases = []

    def check(path, status=200, *, who=0, scope=SCOPE, restart=False, sql='', logout=False):
        nonlocal client
        if restart:
            client.close()
            client = open_client()
        if sql:
            reference.executescript(sql)
        client.app.state.media_catalog_runtime = (index, None, scope, alice) if scope else None
        headers = {} if who is None else {'X-Emby-Token': tokens[who]}
        if logout:
            assert client.post('/Sessions/Logout', headers=headers).status_code == 204
        r = client.get(path, headers=headers)
        assert r.status_code == status, (path, status, r.status_code, r.text[:100])
        mappings = db.execute('SELECT compat_id,principal_scope,provider,provider_item_id FROM compat_item_ids WHERE user_id=? ORDER BY compat_id', (alice,)).fetchall()
        cases.append(dict(path=path, status=status, who=who, scope=scope, restart=restart, sql=sql, logout=logout,
                          body=r.json(), mappings=mappings, progress=r.headers.get('x-ozma-progress-mode'),
                          cache=r.headers.get('cache-control')))
        return r.json()

    item = ids[SCOPE]['items']['fx-a']
    view = ids[SCOPE]['views']['movie']
    uid = '?userId='+alice
    check('/Items/'+item, 404)
    check('/Items', 503, scope='')
    first = check('/Items?IncludeItemTypes=Movie&Limit=2')
    second = check('/emby/Items?StartIndex=2&Limit=2', restart=True)
    assert first['TotalRecordCount'] == second['TotalRecordCount'] > 4
    assert len({i['Id'] for i in first['Items']+second['Items']}) == 4
    check('/Items?SearchTerm=%25')
    check('/Items?IncludeItemTypes=Series')
    for prefix in ['', '/emby']:
        paths = ['/UserViews'+uid, f'/Users/{alice}/Views', '/Items', f'/Users/{alice}/Items',
                 '/Items/'+item, f'/Users/{alice}/Items/{item}', '/Items/Latest'+uid,
                 '/Items/Filters'+uid, '/Items/Filters2'+uid, '/UserItems/Resume'+uid,
                 f'/UserItems/{item}/UserData', f'/Users/{alice}/Items/{item}/UserData']
        for path in paths:
            check(prefix+path, 401, who=None)
        for i, path in enumerate(paths):
            result = check(prefix+path, restart=bool(prefix) and i == 0)
            if i == 4:
                assert result['CanPlay'] and result['UserData']['PlaybackPositionTicks'] == 12340000
            if i == 9:
                assert len(result) == 2 and result[1]['UserData']['PlaybackPositionTicks'] == 100000000
        check(prefix+'/Items', 403, who=1)
        check(prefix+'/Items/'+foreign, 404)
        check(prefix+f'/Users/{bob}/Items/{item}/UserData', 404)
        check(prefix+'/Items/'+item+'?UserId='+bob, 404)
        check(prefix+'/Items/'+view)
        check(prefix+'/Items?ParentId='+view+'&IncludeItemTypes=Series&StartIndex=2&Limit=2')
        check(prefix+'/Items?searchTerm=fixture+feat&limit=1&Limit=0&startINDEX=1')
        check(prefix+'/Items/Latest'+uid+'&Limit=1&StartIndex=1')
        check(prefix+'/Items/Filters2?USERID='+alice+'&ParentId='+view)
        check(prefix+'/UserItems/Resume'+uid+'&mediaTypes=Audio&mediaTypes=Video&limit=1')
    for path in ['/UserViews', '/Items/Latest?UserId='+alice, '/UserItems/Resume?userId='+bob,
                 '/Items/Filters'+uid+'&ParentId=missing', '/Items?ParentId=missing', f'/Users/{bob}/Views',
                 f'/Users/{bob}/Items', f'/Users/{bob}/Items/{item}', '/Items/'+str(uuid.uuid4())]:
        check(path, 404)
    for query in ['StartIndex=-1', 'StartIndex=10001', 'Limit=101', 'Limit=0', 'Limit=bad',
                  'SearchTerm='+'x'*201, 'IncludeItemTypes=Movie,Movie', 'IncludeItemTypes=Audio']:
        check('/Items?'+query, 422)
    for query in ['limit=bad', 'limit=0', 'limit=101']:
        check('/UserItems/Resume'+uid+'&'+query, 422)
    check('/Items?StartIndex=10000')
    check('/UserItems/Resume'+uid+'&mediaTypes=Audio')
    check('/UserViews'+uid, scope=shows)
    check('/Items?IncludeItemTypes=Series,Episode', scope=shows)
    check('/Items?ParentId='+ids[shows]['views']['episode'], scope=shows)
    check('/Items/'+item, 404, scope=shows)
    check('/Items/'+ids[shows]['items']['ep'], 404)
    changed = check(f'/UserItems/{item}/UserData', sql=f"UPDATE provider_media_items SET raw_reference=json_set(raw_reference,'$.UserData.PlaybackPositionTicks',71234567) WHERE principal_scope='{SCOPE}' AND provider_item_id='fx-a'")
    assert changed['PlaybackPositionTicks'] == 71230000
    check('/emby/UserItems/Resume'+uid, restart=True)
    result = check('/Items/'+item, sql=f"UPDATE media_offer_grants SET revoked_at=valid_from WHERE principal_scope='{SCOPE}' AND grant_id='grant:fixture:fx-a'")
    assert not result['CanPlay'] and result['MediaSourceCount'] == 0
    check('/emby/Items/'+item, restart=True)
    check('/Items/'+item, 404, sql=f"UPDATE provider_media_items SET freshness='stale' WHERE principal_scope='{SCOPE}' AND provider_item_id='fx-a'")
    check(f'/UserItems/{item}/UserData', 404)
    check('/UserItems/Resume'+uid)
    check('/Items', 401, logout=True)
    check('/emby/UserViews'+uid, 401, restart=True)
    check('/Items', 403, who=1)
    return cases
