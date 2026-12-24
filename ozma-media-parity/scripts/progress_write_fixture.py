# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Fixed progress corpora and pristine SQLite image. No caller paths or requests."""
import base64
import json
import sqlite3
import sys
import tempfile
from contextlib import closing
from dataclasses import replace
from datetime import datetime, timedelta, timezone
from pathlib import Path
from unittest.mock import patch

import shadow_controller_capture as fixture


def seed_provider(index, now):
    def item(key, played, ticks, runtime, viewer=fixture.SCOPE):
        return fixture._item(key, key, '1001', scope=viewer, observed_at=now.isoformat(),
                             user_data={'Played': played, 'PlaybackPositionTicks': ticks,
                                        'Private': 'fixture-private-user-data'}, runtime_ticks=runtime)

    index.sync('jellyfin', fixture.SCOPE, [item('fx-a', False, 3_219_999, 10_000_000),
                                          item('cut', True, 1, 40_000_000),
                                          item('invalid', False, True, 20_000_000)],
               cursor='provider', completed=True)
    other = fixture.OTHER_SCOPE
    index.sync('jellyfin', other, [item('fx-a', True, 1, 80_000_000, other),
                                   item('foreign', False, 3_000_000, 20_000_000, other)],
               cursor='foreign', completed=True)


def provider_reads(harness, offer, now, cases, post):
    """Capture the actual GET route before and after a native POST and provider changes."""
    reads = []

    def read(provider='fx-a', *, viewer=fixture.USER_ID, expected=200, change=None, **overrides):
        params = dict(work_id=offer.work_id, edition_id=offer.edition_id, provider_item_id=provider)
        params.update(overrides)
        response = harness.client.get('/api/v1/media/progress', params=params,
                                      headers=harness.auth(user_id=viewer)['headers'])
        assert response.status_code == expected
        reads.append(dict(viewer=viewer, query=response.request.url.query.decode('ascii'),
                          status=expected, body=response.json(), change=change))
        return response.json()

    initial = read()
    assert initial['progress'] is None and initial['provider_progress']['position_ms'] == 321
    post('competing progress', dict(offer_id=offer.offer_id, position_ms=899, duration_ms=1000), 200)
    both = read()
    assert both['progress']['position_ms'] == 899 and both['provider_progress'] == initial['provider_progress']
    read(viewer=fixture.OTHER_USER_ID, expected=403)
    read(principal_scope=fixture.OTHER_SCOPE)
    read('foreign')
    read('cut')
    read('invalid')
    read('fx-b')
    read(work_id='movie:tmdb:1002', edition_id='jellyfin:fx-b')
    read('')
    read(edition_id='other-cut')

    def update(freshness, raw, revision, expected=200):
        observed = (now + timedelta(seconds=len(reads))).isoformat()
        change = [freshness, json.dumps(raw), revision, observed]
        with closing(harness.index._connect()) as db, db:
            assert db.execute("UPDATE provider_media_items SET freshness=?, raw_reference=?, "
                              "source_revision=?, observed_at=? WHERE provider='jellyfin' "
                              "AND principal_scope=? AND provider_item_id='fx-a'", (*change, fixture.SCOPE)).rowcount == 1
        return read(change=change, expected=expected)

    raw = {'UserData': {'Played': False, 'PlaybackPositionTicks': 99_999_999}, 'RunTimeTicks': 20_000_000}
    assert update('stale', raw, 'r2')['provider_progress'] is None
    assert update('fresh', raw, 'r2')['provider_progress']['position_ms'] == 2000
    restart = len(reads)
    read()
    read(viewer=fixture.OTHER_USER_ID, expected=403)
    assert update('fresh', {'UserData': {'Played': True}}, 'r3')['provider_progress']['watched']
    update('fresh', {'UserData': {'Played': 1}}, 'r4')
    update('fresh', [], 'r4', expected=503)
    read('')
    read('cut')
    read(viewer=fixture.OTHER_USER_ID, expected=403)
    update('fresh', {'UserData': {'Played': False, 'PlaybackPositionTicks': 4_560_000}}, 'r5')
    return dict(cases=cases, reads=reads, restart=restart)


def browse_reads(harness, now):
    index = harness.index
    reads = []

    def read(expected=200, viewer=fixture.USER_ID, *, page=False, **filters):
        params = {'principal_scope': fixture.OTHER_SCOPE, **filters}
        response = harness.client.get('/api/v1/media/catalog/browse', params=params,
                                      headers=harness.auth(user_id=viewer)['headers'])
        assert response.status_code == expected
        body = response.json()
        reads.append(dict(viewer=viewer, query=response.request.url.query.decode('ascii'),
                          status=expected, body=body, page=page))
        return body

    def progress():
        response = harness.client.get('/api/v1/media/progress', headers=harness.auth()['headers'],
                                      params=dict(work_id='movie:tmdb:1001', edition_id='jellyfin:fx-a',
                                                  provider_item_id='fx-a', principal_scope=fixture.OTHER_SCOPE))
        assert response.status_code == 200
        return response.json()

    fresh = progress()
    assert fresh['provider_progress']['position_ms'] == 321 and fresh['progress'] is None
    first = read(limit=3, page=True)
    cursor = first['next_cursor']
    assert cursor and first['principal_scope'] == fixture.SCOPE
    resume = dict(limit=3, cursor=cursor)
    read(403, fixture.OTHER_USER_ID, **resume)
    foreign = index.browse_page(fixture.OTHER_SCOPE, limit=3).next_cursor
    assert foreign
    read(400, limit=3, cursor=foreign)
    read(400, limit=2, cursor=cursor)
    read(400, provider='jellyfin', **resume)
    read(400, include_stale='true', **resume)
    read(400, cursor='bad')
    read(422, limit=101)
    read(422, limit='abc')
    read(422, include_stale='1')
    read(provider='ozma-local')
    read(provider='jellyfin', media_type='movie')
    read(limit=2)
    restart = len(reads)
    second = read(page=True, **resume)
    third = read(limit=3, cursor=second['next_cursor'], page=True)
    assert third['next_cursor'] is None
    items = first['items'] + second['items'] + third['items']
    assert items == read()['items']
    selected = next(row for row in items if row['provider_item_id'] == 'fx-a')
    assert selected['raw_reference'] == {'Id': 'fx-a', 'RunTimeTicks': 10_000_000,
                                         'UserData': {'Played': False, 'PlaybackPositionTicks': 3_219_999}}
    assert selected['metadata'] == {'Name': selected['title'], **selected['raw_reference']}
    assert progress() == fresh
    change = len(reads)
    index.sync('jellyfin', fixture.SCOPE, [], cursor='empty', completed=True,
               full_scan=True, checked_at=now + timedelta(seconds=1))
    read(409, **resume)
    assert not read()['items']
    assert len(read(include_stale='TrUe')['items']) == 9
    stale = progress()
    assert stale['provider_progress'] is None
    return dict(cases=[], reads=reads, restart=restart, change=change, fresh=fresh, stale=stale)


def capture(root):
    scope = fixture.SCOPE
    harness = fixture.ControllerHarness(
        root, root / 'reference.sqlite', fixture.IdentityKeyPair.from_seed(fixture.SEED), 'post',
    )
    index = harness.index
    now = datetime.now(timezone.utc).replace(microsecond=123456) - timedelta(seconds=3)
    offers = fixture._seed_active_catalog(index, now)
    # Independent worker catalogs. Insert the fallback before the preferred grant.
    for catalog, rows in [
        ('local', [('screen', '2001', 'offer', ['grant']),
                   ('projector', '2002', 'alternate', ['z-backup', 'a-first'])]),
        ('viewer:bob', [('private', '2003', 'offer', ['bob-grant'])]),
    ]:
        index.sync(fixture.PROVIDER, catalog,
                   [fixture._item(key, key, tmdb, scope=catalog) for key, tmdb, _, _ in rows],
                   cursor='screen', completed=True, full_scan=True, checked_at=now)
        for key, tmdb, name, grants in rows:
            local = replace(fixture._offer(key, tmdb, observed_at=now),
                            principal_scope=catalog, offer_id=name)
            assert index.put_delivery_offer(local)
            for grant in grants:
                index.put_offer_grant(fixture._grant(local, now=now, grant_id=grant))
    a = offers['a']
    if sys.argv[1:] == ['provider']:
        seed_provider(index, now)
    if sys.argv[1:] == ['browse']:
        index.sync('jellyfin', scope, [
            fixture._item('fx-a', 'Fixture Feature A', '1001',
                          user_data={'Played': False, 'PlaybackPositionTicks': 3_219_999}, runtime_ticks=10_000_000),
            fixture._item('fx-b', 'Fixture Feature B', '1002', user_data={'Played': True}),
            fixture._item('fx-c', 'Fixture Feature C', '1003', runtime_ticks=30_000_000),
            fixture._item('fx-zero', 'Fixture Zero Position', '1009',
                          user_data={'Played': False, 'PlaybackPositionTicks': 0}),
        ], cursor='browse', completed=True, checked_at=now)
        index.sync('jellyfin', fixture.OTHER_SCOPE, [
            fixture._item(key, 'Private ' + key, '1001' if i == 0 else str(9000 + i), scope=fixture.OTHER_SCOPE,
                          user_data={'Played': True, 'PlaybackPositionTicks': 87654321,
                                     'Private': 'fixture-private-user-data'}, runtime_ticks=98765432)
            for i, key in enumerate(['fx-a', 'private-b', 'private-c', 'private-d'])
        ], cursor='other', completed=True)
    index.save_playback_progress(fixture.OTHER_SCOPE, a.work_id, a.edition_id, 12, 1234, at=now)
    index.save_playback_progress(scope, a.work_id, 'other-cut', 13, 1234, at=now)
    for key in 'abc':
        offer = offers[key]
        package = root / key
        index.reserve_hls_session(
            key * 32, scope, offer.offer_id, fixture._grant(offer, now=now).grant_id,
            package, at=now, expires_at=now + timedelta(hours=1), maximum_scope_sessions=3,
        )
        package.mkdir(mode=0o700)
        master = package / 'master.m3u8'
        master.touch(mode=0o600)
        master.write_bytes(b'#EXTM3U\n')
        index.publish_hls_session(key * 32, total_bytes=8)
    # B has a different live grant. C still has its grant but a newer offer.
    b = offers['b']
    assert index.revoke_offer_grant(scope, fixture._grant(b, now=now).grant_id, at=now)
    index.put_offer_grant(fixture._grant(b, now=now, grant_id='replacement'))
    assert index.put_delivery_offer(fixture._offer('fx-c', '1003', observed_at=now + timedelta(seconds=1)))
    image = root / 'seed.sqlite'
    with closing(index._connect()) as db, closing(sqlite3.connect(image)) as seed:
        db.execute('DELETE FROM media_playback_progress WHERE principal_scope=? AND edition_id=?',
                   (scope, a.edition_id))
        db.commit()
        db.backup(seed)
        seed.execute('PRAGMA journal_mode=DELETE')

    if sys.argv[1:] == ['browse']:
        return dict(seed=base64.b64encode(image.read_bytes()).decode('ascii'),
                    **browse_reads(harness, now))

    cases = []
    writer = harness.auth(scopes=('write',))

    def post(name, body, status, auth=writer, *, minutes=0):
        # Share only a clock input; the real route computes and persists the result.
        instant = now + timedelta(minutes=minutes, seconds=2, milliseconds=len(cases))

        class Clock(datetime):
            @classmethod
            def now(cls, tz=None):
                return instant.astimezone(tz)

        raw = json.dumps(body) if not isinstance(body, str) else body
        with patch('controller.media_index.datetime', Clock):
            response = harness.client.post('/api/v1/media/progress', content=raw,
                                           headers=auth['headers'] if auth else {})
        assert response.status_code == status, (name, response.status_code, response.json())
        with closing(index._connect()) as db:
            rows = db.execute('SELECT * FROM media_playback_progress ORDER BY 1,2,3').fetchall()
        cases.append(dict(name=name, raw=raw, auth=auth['descriptor'] if auth else None,
                          now=instant.isoformat(), status=response.status_code,
                          body=response.json(), rows=rows))

    if sys.argv[1:] == ['provider']:
        return dict(seed=base64.b64encode(image.read_bytes()).decode('ascii'),
                    **provider_reads(harness, a, now, cases, post))

    direct = dict(offer_id=a.offer_id, position_ms=899, duration_ms=1000)
    session = dict(session_id='a' * 32, position_ms=900, duration_ms=1000)
    post('anonymous', '{', 401, None)
    post('read-only', '{', 403, harness.auth())
    post('wrong viewer', '{', 403, harness.auth(user_id=fixture.OTHER_USER_ID, scopes=('write',)))
    post('insert below threshold', direct, 200)
    post('session at threshold', session, 200)
    for name, body in [
        ('syntax', '{'), ('array', []), ('missing', {}), ('null', dict(session, session_id=None)),
        ('mixed', direct | session), ('scope', dict(direct, principal_scope=fixture.OTHER_SCOPE)),
        ('edition', dict(direct, edition_id='other-cut')), ('boolean', dict(direct, position_ms=True)),
        ('float', dict(direct, duration_ms=1000.0)), ('uppercase', dict(session, session_id='A' * 32)),
        ('empty', dict(direct, offer_id='')), ('long', dict(direct, offer_id='é' * 257)),
        ('negative', dict(direct, position_ms=-1)), ('short', dict(direct, duration_ms=999)),
        ('long duration', dict(direct, duration_ms=86400001)), ('past end', dict(direct, position_ms=1001)),
    ]:
        post(name, body, 422)
    for key in ('expired', 'revoked', 'stale', 'nogrant'):
        post(key, dict(direct, offer_id=offers[key].offer_id, position_ms=-1), 404)
    post('unknown', dict(direct, offer_id='é' * 256), 404)
    post('missing session', dict(session, session_id='d' * 32), 404)
    post('revoked session grant', dict(session, session_id='b' * 32), 403)
    post('replaced offer', dict(session, session_id='c' * 32), 403)
    post('replacement grant direct', dict(direct, offer_id=b.offer_id), 200)
    post('admin reset', dict(direct, position_ms=0, duration_ms=86400000), 200,
         harness.auth(scopes=('admin',)))
    post('finished', dict(direct, position_ms=1000), 200)
    post('aged direct evidence', direct, 404, minutes=6)
    post('still active session', dict(session, position_ms=500), 200, minutes=6)
    post('expired session', session, 404, minutes=61)
    return dict(seed=base64.b64encode(image.read_bytes()).decode('ascii'), cases=cases)


if __name__ == '__main__':
    if sys.argv[1:] not in ([], ['provider'], ['browse']):
        raise SystemExit('unknown progress corpus')
    with tempfile.TemporaryDirectory(prefix='ozma-progress-') as directory:
        print(json.dumps(capture(Path(directory).resolve())))
