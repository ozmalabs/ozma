"""Run the actual HTTP handlers on a private copy, with no provider calls."""
import asyncio
from datetime import datetime
import itertools
import json
import os
from pathlib import Path
import sqlite3
import sys
from types import SimpleNamespace
from unittest.mock import patch

os.umask(0o077)
sys.path.insert(0, str(Path(__file__).resolve().parents[7] / 'scripts'))
from shadow_controller_capture import ControllerHarness, IdentityKeyPair, SEED
from controller.media_acquisition import AcquisitionRecord, AcquisitionState
from controller.media_index import MediaIndex
from controller.voice_pending import PendingMovie, PendingMovies
from controller.voice_terminal import VoiceConfig, pending_for

private = Path.cwd() / 'private/watch-oracle'
private.mkdir()
source = Path.cwd() / 'index/native.sqlite'
copy = private / 'copy.sqlite'
alice, bob = 'fixture-user-1', 'fixture-user-2'
now = datetime.fromisoformat('2026-01-01T12:00:00+00:00')


def config(path):
    return VoiceConfig.model_validate(dict(
        pending_movies=str(path), nemo_origin='http://127.0.0.1:18030',
        seerr=dict(origin='http://127.0.0.1:5055', user_id=7),
        jellyfin=dict(origin='http://127.0.0.1:8096', user_id='jf-7', display_socket='private/unconnected.sock')))


pending = pending_for(config(source))
for i, status in enumerate(('watching', 'ready', 'decision', 'approved', 'playing', 'result', 'done',
                            'expired', 'cancelled', 'rejected', 'watching', 'approved')):
    movie = PendingMovie(100+i, f'Demo {i}', '2026', 2100000000, 0, occurrence=f'watch-{i:02}')
    asyncio.run(pending.remember(movie))
    assert asyncio.run(pending.transition(movie, 'watching', status, 'private-result'))
for key in ('watch-00', 'foreign'):
    asyncio.run(PendingMovies(source, 'other-config').remember(
        PendingMovie(900, 'private-other', '2020', 2100000000, 0, occurrence=key)))
index = MediaIndex(source)
for user, key in [(alice, 'watch-00'), (bob, 'watch-01')]:
    index.begin_acquisition(AcquisitionRecord(key, key, 'user:'+user, 'movie:tmdb:10'+key[-1],
                                             'seerr', AcquisitionState.submitting, now, now))
    index.transition_acquisition(key, 'user:'+user, AcquisitionState.accepted,
                                 provider_request_id='demo' if user == alice else 'private-other',
                                 evidence='private-evidence')
db = sqlite3.connect(copy)
src = sqlite3.connect(source)
src.executescript('CREATE TABLE fixture_watch_sequence(n INTEGER); INSERT INTO fixture_watch_sequence VALUES(0);')
src.backup(db)
src.close()
h = ControllerHarness(private, copy, IdentityKeyPair.from_seed(SEED), 'watches')
h.app.state.media_index = h.index
h.app.state.movie_watch_runtime = (config(copy), alice)
add = h.index.add_watchlist_entry
serial = itertools.count(1)


def fixed_add(*args, **kwargs):
    tokens = SimpleNamespace(token_hex=lambda n: f'{next(serial):0{2*n}x}')
    with patch('controller.media_index.secrets', tokens):
        return add(*args, **kwargs, at=now)


h.index.add_watchlist_entry = fixed_add
cases = []
wl = '/api/v1/media/watchlist'
movies = '/api/v1/media/movie-watches'


def cancel(key):
    return f'{movies}/{key}/cancel'


def delete(key):
    return wl + '?entry_id=' + key


def snapshot():
    return {table: db.execute(f'SELECT * FROM {table} ORDER BY 1,2').fetchall() for table in
            ('media_watchlist_entries', 'movie_occurrences', 'media_acquisition_records')}


def check(method, path, code=200, body='', *, user=alice, admin=False, race=False, lose=False, sql=''):
    raw = body if isinstance(body, str) else json.dumps(body)
    if sql:
        db.executescript(sql)
    scope = 'admin' if admin else ('read' if method == 'GET' else 'write')
    foreign_admin = admin and user == bob
    scopes = (scope, 'read' if method == 'GET' else 'write') if foreign_admin else (scope,)
    if foreign_admin:
        denied = h.client.request(method, path, headers=h.auth(user_id=user, scopes=('admin',))['headers'])
        assert denied.status_code == 403
        assert denied.json() == {'detail': 'Movie watches are not bound to this authenticated user'}
    headers = h.auth(user_id=user, scopes=scopes)['headers']
    headers['Content-Type'] = 'application/json'
    expected = []
    for status in ([code, race] if race else [code]):
        response = h.client.request(method, path, content=raw, headers=headers)
        assert response.status_code == status, (method, path, response.status_code, response.text)
        expected.append([status, response.json()])
    cases.append(dict(method=method, path=path, raw=raw, user=user, scope=scope, sql=sql,
                      expected=expected, lose=lose, after=snapshot()))
    return expected[0][1]


initial = snapshot()
first = dict(work_id=' movie:tmdb:100 ', title=' Demo é ', media_type='movie')
check('GET', wl)
check('GET', movies)
check('GET', movies, 403, user=bob)
check('POST', cancel('watch-00'), 403, user=bob)
check('POST', wl, 400, '{')
for bad in ([], {}, dict(first, principal_scope='user:'+bob), dict(first, title=' '),
            dict(first, work_id='x'*257), dict(first, title='x'*301), dict(first, media_type=1),
            dict(first, media_type='film')):
    check('POST', wl, 422, bad)
for query in ('limit=0', 'limit=201', 'offset=-1', 'offset=1000001', 'limit=bad'):
    check('GET', wl+'?'+query, 422)
check('DELETE', wl, 422)
check('DELETE', delete('x'*65), 422)
a = check('POST', wl+'?principal_scope=user:fixture-user-2', 201, first, race=200)['entry']['entry_id']
check('POST', wl, 200, dict(first, title='Ignored', media_type='book'))
b = check('POST', wl, 201, dict(first, title='Bob only'), user=bob)['entry']['entry_id']
check('DELETE', delete(a), 404, user=bob)
check('DELETE', delete(b), 404)
check('GET', wl+'?principal_scope=user:fixture-user-1', user=bob)
check('POST', wl, 201, dict(work_id='second', title='Demo é', media_type=None), admin=True)
check('GET', wl+'?limit=0&limit=1&offset=1')
check('GET', wl+'?limit=200&offset=1000000')
check('DELETE', delete(a), race=404)
check('POST', cancel('foreign'), 409)
check('POST', cancel('x'*129), 422)
check('POST', cancel('%20'), 503)
for i in range(4, 10):
    check('POST', cancel(f'watch-{i:02}'), 409)
check('POST', cancel('watch-01'), race=409)
check('POST', cancel('watch-02'), admin=True)
check('POST', cancel('watch-03'))
check('POST', cancel('watch-11'), 409, sql="UPDATE movie_occurrences SET status='playing' WHERE occurrence='watch-11'")
check('GET', movies+'?principal_scope=user:fixture-user-2', admin=True)
new = check('POST', wl, 201, first, lose=True)['entry']['entry_id']
assert new != a
check('GET', wl)
check('DELETE', delete(new), lose=True)
check('GET', wl)
check('POST', cancel('watch-00'), lose=True)
check('GET', movies)
check('POST', cancel('watch-00'), 409)
check('DELETE', delete(a), 404)
check('GET', movies, 403, user=bob, admin=True)
check('POST', cancel('watch-10'), 403, user=bob, admin=True)
check('GET', wl, user=bob)
check('GET', movies, 503, sql="UPDATE media_acquisition_records SET payload='{' WHERE acquisition_id='watch-00'")
print(json.dumps(dict(initial=initial, cases=cases)))
