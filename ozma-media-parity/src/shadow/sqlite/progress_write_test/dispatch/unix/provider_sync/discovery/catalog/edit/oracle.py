"""Compare edits on a private copy of the worker's synthetic scan."""
from datetime import datetime, timedelta
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys

os.umask(0o077)
sys.path.insert(0, str(Path(__file__).resolve().parents[10] / 'scripts'))
from shadow_controller_capture import ControllerHarness, IdentityKeyPair, SEED, SCOPE, OTHER_SCOPE
from controller.media_index import MediaIndex
from controller.media_library import register_local_library

root = Path.cwd()
private = root / 'private/edit-oracle'
library = private / 'library'
library.mkdir(parents=True)
subprocess.run(['ffmpeg', '-nostdin', '-v', 'error', '-f', 'lavfi', '-i', 'color=red:size=32x32',
                '-t', '0.25', '-c:v', 'ffv1', str(library / 'Demo.mkv')], check=True, timeout=30)
now = datetime.fromisoformat('2026-01-01T12:00:00+00:00')
index = MediaIndex(root / 'index/native.sqlite')
source = sqlite3.connect(index.path)
for scope in (SCOPE, OTHER_SCOPE):
    register_local_library(index, scope, roots=(library,), at=now)
    key, rev = source.execute("SELECT provider_item_id,source_revision FROM provider_media_items WHERE provider='ozma-local' AND principal_scope=?", (scope,)).fetchone()
    edition = 'ozma-local:' + key
    index.save_playback_progress(scope, 'asset:' + edition, edition, 1234 if scope == SCOPE else 7777, 10000, at=now)
    with source:
        inserted = source.execute('''INSERT INTO media_hls_sessions(session_id,principal_scope,offer_id,grant_id,offer_payload,
            package_root,source_sha256,source_revision,state,reserved_bytes,created_at,expires_at)
            SELECT ?,principal_scope,offer_id,'demo',payload,'private',?,?,'ready',1,?,?
            FROM media_delivery_offers WHERE principal_scope=? AND offer_id=?''',
            (scope, rev, rev, now.isoformat(), (now + timedelta(hours=1)).isoformat(), scope, edition))
        assert inserted.rowcount == 1
index.save_playback_progress(SCOPE, 'movie:imdb:tt1234567', edition, 3210, 10000, at=now + timedelta(seconds=1))
jrev, = source.execute("SELECT source_revision FROM provider_media_items WHERE provider='jellyfin' AND principal_scope=? AND provider_item_id='fx-a'", (SCOPE,)).fetchone()
db = sqlite3.connect(private / 'copy.sqlite')
source.backup(db)
source.close()
h = ControllerHarness(private, private / 'copy.sqlite', IdentityKeyPair.from_seed(SEED), 'edit')
review = h.index.review_catalog_identity
h.index.review_catalog_identity = lambda *a, **kw: review(*a, at=now, **kw)

tables = ('provider_media_items', 'media_scope_revisions', 'media_delivery_offers', 'media_offer_grants',
          'media_hls_sessions', 'media_playback_progress', 'media_placement_jobs', 'media_optimization_jobs')
def snapshot():
    return {t: db.execute(f'SELECT * FROM {t} ORDER BY rowid').fetchall() for t in tables}

base = '/api/v1/media/catalog/items/'
local = base + 'ozma-local/' + key
jelly = base + 'jellyfin/fx-a'
identity = dict(expected_source_revision=rev, namespace='TMDB', external_id=' 12345 ')
metadata = dict(expected_source_revision=rev, overrides=dict(Overview='Café 🎬', Genres=['Demo'], Tags=['New'],
                OriginalTitle='Example', OfficialRating='G', CommunityRating=8))
cases = []
initial = snapshot()

def check(field, body, code=200, *, item=local, user='fixture-user-1', scope='write', sql='', lose=False):
    if sql:
        db.executescript(sql)
    path = item + '/' + field + '?principal_scope=viewer%3Afixture-user-2'
    r = h.client.put(path, json=body, headers=h.auth(user_id=user, scopes=(scope,))['headers'])
    assert r.status_code == code, (path, r.status_code, r.text)
    cases.append(dict(path=path, body=body, user=user, scope=scope, sql=sql, lose=lose,
                      status=code, response=r.json(), after=snapshot()))

for field, body in [('identity', identity), ('metadata', metadata)]:
    check(field, body, 403, user='fixture-user-2')
    check(field, dict(body, principal_scope=SCOPE), 422)
    check(field, dict(body, expected_source_revision='old'), 409)
    check(field, dict(body, expected_source_revision=' '), 422)
    check(field, body, 409 if field == 'identity' else 404, item=base+'ozma-local/missing')
    check(field, body, 409 if field == 'identity' else 404,
          sql=f"UPDATE provider_media_items SET freshness='stale' WHERE principal_scope='{SCOPE}' AND provider_item_id='{key}'")
    check(field, {}, 422, sql=f"UPDATE provider_media_items SET freshness='fresh' WHERE principal_scope='{SCOPE}' AND provider_item_id='{key}'")
for overrides in ({'Path':'secret'}, {'Tags':[' ']}, {'Genres':['a']*101}, {'OfficialRating':'a'*501},
                  {'CommunityRating':True}, {'CommunityRating':11}, {'Overview':None}, []):
    check('metadata', dict(metadata, overrides=overrides), 422)
for ns, val in [('tvdb','1'), ('imdb','123'), ('tmdb','01'), ('other','1'), ('tmdb','1'*13)]:
    check('identity', dict(identity, namespace=ns, external_id=val), 422)
check('identity', identity, 422, item=jelly)
cleanup = ''
for table in ('media_placement_jobs','media_optimization_jobs'):
    job = json.dumps(dict(source_offer_id=edition))
    check('identity', identity, 409, sql=cleanup + f'''INSERT INTO {table}(job_id,idempotency_key,principal_scope,work_id,state,updated_at,payload)
        VALUES('demo','demo','{SCOPE}','asset:{edition}','planned','{now.isoformat()}','{job}');''')
    cleanup = f"DELETE FROM {table} WHERE job_id='demo';"
check('identity', identity, 409, sql=cleanup + '''
    CREATE TABLE bad_commit(id TEXT REFERENCES media_scope_revisions(principal_scope) DEFERRABLE INITIALLY DEFERRED);
    CREATE TRIGGER fail_edit AFTER UPDATE ON media_scope_revisions BEGIN INSERT INTO bad_commit VALUES('absent'); END;''')
check('metadata', metadata, 409)
assert snapshot() == initial
check('metadata', dict(metadata, expected_source_revision=jrev), item=jelly,
      sql='DROP TRIGGER fail_edit; DROP TABLE bad_commit;')
check('metadata', metadata, scope='admin')
check('identity', identity)
check('metadata', dict(metadata, overrides={}), lose=True)
check('identity', dict(identity, namespace='imdb', external_id='tt1234567'), lose=True)
# An explicit repeat after readback is another edit, even with the same source revision.
check('identity', dict(identity, namespace='imdb', external_id='tt1234567'), scope='admin')
check('metadata', dict(metadata, overrides={'Tags': ['after replacement']}))
print(json.dumps(dict(initial=initial, cases=cases)))
