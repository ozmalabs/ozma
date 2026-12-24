"""Exercise controller GETs with an isolated catalog, fake router and fake Seerr transport."""
import base64
from datetime import datetime, timedelta, timezone
import hashlib
import json
import os
from pathlib import Path
import sqlite3
import sys
from types import SimpleNamespace
from unittest.mock import patch

os.umask(0o077)
sys.path.insert(0, str(Path(__file__).resolve().parents[7] / 'scripts'))
from shadow_controller_capture import ControllerHarness, IdentityKeyPair, SEED, SCOPE, OTHER_SCOPE
from controller import api, voice_seerr
from controller.media_acquisition import AcquisitionRecord, AcquisitionState
from controller.media_index import MediaIndex
from controller.media_router import MediaItem

root = Path.cwd()
art = root / 'index/artwork'
(art / 'assets').mkdir(parents=True)
private = root / 'private/reads'
private.mkdir()
index = MediaIndex(root / 'index/native.sqlite')
now = datetime(2026, 1, 1, 12, tzinfo=timezone.utc)
alice, bob = 'fixture-user-1', 'fixture-user-2'
for n, user in enumerate((alice, alice, alice, bob)):
    at = now - timedelta(minutes=n == 2)
    index.begin_acquisition(AcquisitionRecord(f'order-{n}', f'hidden-key-{n}', 'user:'+user,
                            'movie:tmdb:1002' if n == 2 else 'movie:tmdb:1001', 'seerr',
                            AcquisitionState.submitting, at, at, evidence='hidden-evidence'))
    if n != 1:
        index.transition_acquisition(f'order-{n}', 'user:'+user, AcquisitionState.accepted,
                                     provider_request_id=f'request-{n}', evidence='hidden-evidence', at=at)
src = sqlite3.connect(index.path)
png = base64.b64decode('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=')
(art / 'assets/pixel.png').write_bytes(png)
(art / 'assets/other.png').write_bytes(b'hidden-other')
(art / 'assets/link.png').symlink_to('pixel.png')
(art / 'assets/bad.png').write_bytes(bytes(len(png)))
(root / 'index/outside.png').write_bytes(png)
with src:
    src.execute("INSERT INTO media_migration_runs VALUES('images','jellyfin',?,?,2,0)", ('a'*64, now.isoformat()))
    for user, entity, key, kind, number, file in [
        (SCOPE, 'item', 'fx-a', 'Primary', 0, 'pixel'), (OTHER_SCOPE, 'item', 'fx-a', 'Primary', 0, 'other'),
        (OTHER_SCOPE, 'item', 'foreign', 'Primary', 0, 'other'), (SCOPE, 'collection', 'box:1', 'Backdrop', 3, 'pixel'),
        (SCOPE, 'item', 'link', 'Thumb', 1, 'link'), (SCOPE, 'item', 'bad', 'Thumb', 1, 'bad'),
        (SCOPE, 'item', 'escape', 'Thumb', 1, '../../outside'),
        (SCOPE, 'item', 'missing', 'Thumb', 1, 'missing'), (SCOPE, 'item', 'size', 'Thumb', 1, 'pixel')]:
        data = png if user == SCOPE else b'hidden-other'
        src.execute("""INSERT INTO media_migration_artwork VALUES('jellyfin',?,?,?,?,?,?,'image/png',?,?,'current','images',?)""",
                    (user, entity, key, kind, number, f'assets/{file}.png', len(data)+(key == 'size'),
                     hashlib.sha256(data).hexdigest(), now.isoformat()))
    src.execute('''INSERT INTO provider_media_items(provider,principal_scope,provider_item_id,title,title_key,media_type,
                provider_ids,raw_reference,source_revision,observed_at,freshness)
                VALUES('jellyfin',?,'hidden-foreign','hidden-title','hidden-title','movie','{"tmdb":"1001"}','{}','r1',?,'fresh')''',
                (OTHER_SCOPE, now.isoformat()))
db = sqlite3.connect(private / 'copy.sqlite')
src.backup(db)
src.close()
h = ControllerHarness(private, private / 'copy.sqlite', IdentityKeyPair.from_seed(SEED), 'reads')
h.app.state.media_index = h.index
reference, = db.execute("SELECT observed_at FROM media_delivery_offers WHERE principal_scope=? AND offer_id='offer:fixture:fx-a'", (SCOPE,)).fetchone()
authorize = h.index.authorize_delivery_offer
h.index.authorize_delivery_offer = lambda *a: authorize(*a, at=datetime.fromisoformat(reference))
calls, cases = [], []
secret = 'fixture-private-key'
origin = 'http://127.0.0.1:5055'
os.environ.update(OZMA_MEDIA_ARTWORK_ROOT=str(art), OZMA_MEDIA_SEERR_ORIGIN=origin, OZMA_MEDIA_SEERR_USER_ID='7')
data = dict(router='enabled', seerr_key=secret, origin=origin, user_id=7,
            health=dict(enabled=True, kodi_enabled=True, jellyfin_enabled=True,
                        kodi=dict(ok=False, url=origin, error='hidden-error'), jellyfin=dict(ok=True, token=secret)),
            items=[dict(id='fx-a', title='Demo', year=2020, kind='movie', source='jellyfin',
                        raw=dict(Path='hidden-file', token=secret), match_evidence=dict(level='exact')),
                   dict(id='ep', title='Pilot', year=None, kind='episode', source='kodi',
                        show_title='Demo', season=1, episode=2, raw=dict(url=origin)),
                   dict(id='show', title='Demo', year=2019, kind='series', source='jellyfin')],
            unavailable=[], results=[dict(mediaType='movie', id=n, title='Demo', releaseDate=year, token=secret)
                                     for n, year in [(1001, '2020-03-01'), (1001, '2020-03-01'), (1004, '2001'),
                                                     (1005, '2002'), (1006, '2003'), (1007, '2004'), (9988, '')]]
            + [dict(mediaType='tv', id=99, title='Demo'), dict(mediaType='movie', id=98, title='Demo extra')])


class Router:
    config = SimpleNamespace(enabled=True)

    async def health(self):
        calls.append(['health'])
        if data['health'] is None:
            raise RuntimeError('hidden-error '+secret)
        return data['health']

    async def search_with_status(self, query, *, kind, limit):
        calls.append(['search', query, kind, limit])
        if data['items'] is None:
            raise RuntimeError('hidden-error '+secret)
        return [MediaItem(**r) for r in data['items'] if kind in ('auto', r['kind'])][:limit], data['unavailable']


async def seerr_call(self, method, path, **kwargs):
    assert self.origin == origin and self.headers == {'X-Api-Key': secret} and self.user_id == 7
    assert method == 'GET' and path.startswith('/search?query=') and not kwargs
    calls.append(['seerr', method, path, self.user_id])
    if data['results'] is None:
        raise voice_seerr.SeerrError('hidden-error '+secret)
    return {'results': data['results']}


class Clock(datetime):
    @classmethod
    def now(cls, tz=None):
        return now


router = Router()
base = '/api/v1/media/'
acq, health, search, seerr, images = [base + p for p in ('acquisitions', 'health', 'search', 'discovery/seerr', 'catalog/artwork/')]
image = images+'item/fx-a/Primary/0'


def check(path, status=200, *, user=alice, scope='read', sql='', storage='ok'):
    if sql:
        db.executescript(sql)
    router.config.enabled = data['router'] == 'enabled'
    h.app.state.media_router_runtime = None if data['router'] == 'absent' else (router, data.get('router_user', alice))
    os.environ['OZMA_MEDIA_SEERR_API_KEY'] = data['seerr_key']
    os.environ['OZMA_MEDIA_SEERR_ORIGIN'] = data['origin']
    os.environ['OZMA_MEDIA_ARTWORK_ROOT'] = '' if storage == 'absent' else str(art)
    art.chmod(0o755 if storage == 'public' else 0o700)
    response = h.client.get(path, headers=h.auth(user_id=user, scopes=(scope,))['headers'])
    assert response.status_code == status, (path, response.status_code, response.text[:200])
    binary = path.startswith(images) and status == 200
    headers = {k: response.headers[k] for k in ('content-type', 'cache-control', 'etag') if k in response.headers}
    cases.append(dict(path=path, user=user, scope=scope, status=status, sql=sql, storage=storage,
                      fake=json.dumps(data), calls=list(calls), headers=headers,
                      body=response.content.hex() if binary else response.json(), binary=binary))
    return cases[-1]['body']


def run():
    check(acq+'?principal_scope=user:fixture-user-2')
    check(image)
    joined = check(seerr+'?q=Demo')['items']
    assert len(joined) == 6
    assert joined[3]['catalog_items'][0]['offers'] == []
    for i in (1, 2, 4):
        assert not joined[i]['catalog_items'][0]['offers'][0]['playback_authorized']
    check(health, scope='admin')
    check(search+'?query=Demo')
    check(acq+'?principal_scope=user:fixture-user-1', user=bob)
    for path in (image, seerr+'?q=Demo', search+'?query=Demo'):
        check(path, 403, user=bob)
    for query in ('limit=0', 'limit=1001', 'limit=bad', 'work_id=%20'):
        check(acq+'?'+query, 422)
    for query in ('limit=0&limit=1', 'work_id=movie%3Atmdb%3A1001', 'work_id=absent'):
        check(acq+'?'+query)
    for suffix in ('item/fx-a/Logo/0', 'item/foreign/Primary/0'):
        check(images+suffix, 404)
    for suffix in ('user/fx-a/Primary/0', 'item/fx-a/Bad/0', 'item/fx-a/Primary/4', 'item/fx-a/Primary/bad'):
        check(images+suffix, 422)
    for name in ('link', 'missing', 'size', 'bad', 'escape'):
        check(images+'item/'+name+'/Thumb/1', 503)
    for mode in ('absent', 'public'):
        check(image, 503, storage=mode)
    check(images+'collection/box%3A1/Backdrop/3', scope='admin')
    check(seerr+'?q=The+Demo%21+2001')
    check(seerr+'?q=Caf%C3%A9+%26+Film%2FTest')
    check(seerr+'?q=Demo+1990')
    for path, key in ((search, 'query'), (seerr, 'q')):
        check(path, 422)
        check(path+'?'+key+'='+'x'*201, 422)
    check(search+'?query=Demo&kind=album', 422)
    check(search+'?query=first&query=%20Demo%20&kind=episode')
    check(search+'?query=Demo&kind=series')
    data['unavailable'] = ['kodi']
    check(search+'?query=Demo&kind=movie')
    data['items'] = []
    data['unavailable'] = ['kodi', 'jellyfin']
    check(search+'?query=Demo')
    data['router'] = 'disabled'
    check(search+'?query=Demo', 503)
    data.update(router='enabled', router_user=bob)
    check(health, scope='admin')
    check(search+'?query=Demo', 403, scope='admin')
    data.pop('router_user')
    data['router'] = 'absent'
    check(search+'?query=Demo', 503)
    check(health, 503, scope='admin')
    data.update(router='enabled', items=None, health=None, results=None)
    check(health, 502, scope='admin')
    check(search+'?query=Demo', 502)
    check(seerr+'?q=Demo', 503)
    data['seerr_key'] = ''
    check(seerr+'?q=Demo', 503)
    data.update(seerr_key=secret, origin=origin+'/invalid')
    check(seerr+'?q=Demo', 503)
    data['origin'] = origin
    data.update(seerr_key=secret, health=dict(enabled=True, kodi='hidden-error', jellyfin=dict(ok='hidden-error')),
                items=[dict(id=str(i), title='Second', kind='movie', year=2025, source='kodi') for i in range(11)],
                unavailable=[], results=[dict(mediaType='movie', id=1001, title='Demo', releaseDate='2020')])
    check(seerr+'?q=Other')
    match = seerr+'?q=%20demo+%282020%29&principal_scope=viewer:fixture-user-2&api_key=forged-carrier'
    before = check(match)
    assert before['items'][0]['catalog_items'][0]['offers'][0]['playback_authorized']
    restart = len(cases)
    check(match)
    check(match, 403, user=bob)
    check(image, 403, user=bob)
    check(search+'?query=Second', 403, user=bob)
    check(image)
    check(health, scope='admin')
    check(search+'?query=Second&principal_scope=viewer:fixture-user-2', scope='admin')
    check(acq)
    after = check(match, sql=f"UPDATE media_offer_grants SET revoked_at=valid_from WHERE principal_scope='{SCOPE}' AND grant_id='grant:fixture:fx-a'")
    assert not after['items'][0]['catalog_items'][0]['offers'][0]['playback_authorized']
    check(match, sql=f"UPDATE provider_media_items SET freshness='stale' WHERE principal_scope='{SCOPE}' AND provider_item_id='fx-a'")
    check(image, 404, sql=f"UPDATE media_migration_artwork SET state='stale' WHERE principal_scope='{SCOPE}' AND entity_id='fx-a'")
    check(acq, 503, sql="UPDATE media_acquisition_records SET payload='{' WHERE acquisition_id='order-0'")
    check(acq, user=bob)
    check(match, 503, sql=f"UPDATE media_delivery_offers SET payload='{{' WHERE principal_scope='{SCOPE}' AND offer_id='offer:fixture:fx-a'")
    return restart


with patch.object(voice_seerr.Seerr, 'call', seerr_call), patch.object(api, 'datetime', Clock):
    restart = run()
print(json.dumps(dict(cases=cases, restart=restart)))
