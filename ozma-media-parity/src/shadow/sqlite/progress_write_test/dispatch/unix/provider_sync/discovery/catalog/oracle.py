"""Run the real Python GET handlers over a private copy of the leased snapshot."""
import json
import os
import sqlite3
import sys
from datetime import datetime
from pathlib import Path

os.umask(0o077)
sys.path.insert(0, str(Path(__file__).resolve().parents[9] / 'scripts'))
from shadow_controller_capture import ControllerHarness, IdentityKeyPair, SEED, SCOPE

root = Path.cwd()
private = root / 'private/catalog-oracle'
private.mkdir(mode=0o700)
db = sqlite3.connect(private / 'catalog.sqlite')
with sqlite3.connect('file:index/native.sqlite?mode=ro', uri=True) as source:
    source.backup(db)
now = datetime.fromisoformat(db.execute(
    'SELECT updated_at FROM media_offer_discovery_state WHERE principal_scope=?', (SCOPE,)
).fetchone()[0])
h = ControllerHarness(private, private / 'catalog.sqlite', IdentityKeyPair.from_seed(SEED), 'catalog')
select = h.index.select_delivery_offer
h.index.select_delivery_offer = lambda request: select(request, at=now)
search = '/api/v1/media/catalog/search'
item = '/api/v1/media/catalog/items/jellyfin/' + 'a' * 32
offers = '/api/v1/media/offers/select'
work = offers + '?work_id=movie%3Atmdb%3A101'
page = search + '?q=Syn&limit=2'
cases = []

def check(path, status=200, viewer='fixture-user-1'):
    response = h.client.get(path, headers=h.auth(user_id=viewer)['headers'])
    assert response.status_code == status, (path, response.status_code, response.text)
    body = response.json()
    cases.append([path, viewer, status, body])
    return body

for path in (search + '?q=synthetic', item, work):
    check(path, 403, 'fixture-user-2')
    check(path + ('&' if '?' in path else '?') + 'principal_scope=viewer%3Afixture-user-2')
for query in ('', '?q=+', '?q=x&limit=x', '?q=x&limit=0', '?q=x&mode=exact',
              '?q=x&include_stale=1', '?q=x&provider='):
    check(search + query, 422)
for query in ('?q=the&mode=substring&provider=jellyfin', '?q=%25', '?q=_', '?q=Syn&provider=other',
              '?q=notfound&q=+SYNTHETIC+b+', '?q=synthetic&include_stale=TRUE'):
    check(search + query)
check(item[:-1] + 'f', 404)
check(item.replace('a' * 32, 'f' * 32), 404)
check(item.replace('jellyfin', 'other'), 404)
for query in ('', '?work_id=+', '?work_id=x&edition_id=', '?work_id=x&min_width=abc',
              '?work_id=x&min_height=0', '?work_id=x&preferred_width=160', '?work_id=x&audio_track='):
    check(offers + query, 422)
for query in ('&min_width=161', '&audio_track=1&audio_track=2', '&subtitle_track=1', '&edition_id=other'):
    check(work + query, 404)
check(work + '&edition_id=jellyfin%3A' + 'a' * 32 + '&min_height=90&audio_track=1&preferred_width=640&preferred_height=360')
check(offers + '?work_id=movie:tmdb:103', 404)
check(search + '?q=Syn&cursor=bad', 400)
cursor = check(page)['next_cursor']
assert cursor
resume = page + '&cursor=' + cursor
restart = len(cases)
check(resume)
check(resume.replace('q=Syn', 'q=S'), 400)
check(resume.split('.')[0] + '.AAAA', 400)
check(item)
check(work)
revoke = len(cases)
with db:
    db.execute("UPDATE media_offer_grants SET revoked_at=valid_from WHERE principal_scope=? AND offer_id LIKE 'jellyfin:%'", (SCOPE,))
check(work, 404)
check(item)
stale = len(cases)
with db:
    db.execute("UPDATE provider_media_items SET freshness='stale' WHERE principal_scope=? AND provider_item_id=?", (SCOPE, 'a' * 32))
    db.execute('UPDATE media_scope_revisions SET revision=revision+1 WHERE principal_scope=?', (SCOPE,))
check(resume, 409)
check(item, 404)
check(search + '?q=synthetic')
check(search + '?q=synthetic&include_stale=true')
malformed = len(cases)
with db:
    db.execute("UPDATE media_delivery_offers SET payload='{}' WHERE principal_scope=? AND work_id='movie:tmdb:101'", (SCOPE,))
check(work, 503)
print(json.dumps(dict(cases=cases, restart=restart, revoke=revoke, stale=stale, malformed=malformed)))
