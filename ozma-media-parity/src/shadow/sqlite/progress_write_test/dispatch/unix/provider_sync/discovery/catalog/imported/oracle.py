"""Seed disposable migration rows and capture real controller responses on a backup."""
import json
import os
from pathlib import Path
import sqlite3
import sys

os.umask(0o077)
sys.path.insert(0, str(Path(__file__).resolve().parents[10] / 'scripts'))
from shadow_controller_capture import ControllerHarness, IdentityKeyPair, SEED, SCOPE, OTHER_SCOPE

root = Path.cwd()
private = root / 'private/import-oracle'
private.mkdir(mode=0o700)
db = sqlite3.connect('file:index/native.sqlite?mode=rw', uri=True)
now = '2026-01-01T12:00:00+00:00'
revision = 'a' * 64

def movie(key, title, ids, *, scope=SCOPE, kind='movie', provider='jellyfin', fresh='fresh'):
    db.execute('''INSERT INTO provider_media_items(provider,principal_scope,provider_item_id,title,
        title_key,media_type,release_year,provider_ids,raw_reference,source_revision,observed_at,freshness)
        VALUES(?,?,?,?,?,?,?,?,?,?,?,?)''', (provider, scope, key, title, title.lower(), kind, 2026,
        json.dumps(ids), json.dumps({'Id': key}), revision, now, fresh))

with db:
    db.execute("INSERT INTO media_migration_runs VALUES('import-demo','jellyfin',?,?,2,0)", (revision, now))
    for scope, title, folder in [(SCOPE, 'Box set', '1'), (OTHER_SCOPE, 'foreign-only', '2')]:
        policy = dict(enable_all_folders=False, enabled_folder_ids=[f'{folder*8}-1234-1234-1234-123456789012'])
        db.execute("INSERT INTO media_migration_library_access VALUES('jellyfin',?,0,?,'current','import-demo',?)",
                   (scope, json.dumps(policy), now))
        for key, name, state in [('set:1', title, 'current'), ('empty', 'alpha', 'current'),
                                 ('past', 'Past', 'stale')]:
            db.execute("INSERT INTO media_migration_collections VALUES('jellyfin',?,?,?,?,?,?,'import-demo',?)",
                       (scope, key, name, revision, json.dumps({'Id': key, 'Name': name, 'Type': 'BoxSet'}), state, now))
        for position, key in enumerate(['demo-b', 'demo-a', 'gone', 'fx-a'] if scope == SCOPE else ['foreign-only']):
            db.execute("INSERT INTO media_migration_collection_items VALUES('jellyfin',?,'set:1',?,?)",
                       (scope, key, position))
    movie('demo-a', 'First', {'Tmdb': '881001'}, fresh='stale')
    movie('demo-b', 'Second', {'Tmdb': '881001'})
    movie('demo-b', 'foreign-only', {'Tmdb': '881001'}, scope=OTHER_SCOPE)
    movie('gone', 'foreign-only', {'Tmdb': '881001'}, scope=OTHER_SCOPE)
    movie('both', 'Two IDs', {'Imdb': 'tt000123', 'Tmdb': '881001'})
    movie('show', 'Series', {'Tvdb': '881001'}, kind='series')
    movie('episode', 'Episode', {'Tvdb': '881001'}, kind='episode')
    for i in range(51):
        movie(f'cut-{i:02}', 'Edition', {'Tmdb': '881002'})
    for key, rev in [('reviewed', revision), ('old-review', 'b'*64)]:
        movie(key, 'Local', {}, provider='ozma-local')
        db.execute('''UPDATE provider_media_items SET identity_review_namespace='tmdb',
            identity_review_value='881001',identity_review_source_revision=?,identity_reviewed_by='reviewer',
            identity_reviewed_at=? WHERE principal_scope=? AND provider_item_id=?''', (rev, now, SCOPE, key))

copy = sqlite3.connect(private / 'index.sqlite')
db.backup(copy)
db.close()
h = ControllerHarness(private, private / 'index.sqlite', IdentityKeyPair.from_seed(SEED), 'imported')
base = '/api/v1/media/catalog/'
collections = base + 'collections'
members = collections + '/set%3A1/members'
access = base + 'library-access'
identity = base + 'identity-candidates/'
matches = identity + 'movie/tmdb/881001'
cases = []

def check(path, code=200, user='fixture-user-1'):
    response = h.client.get(path, headers=h.auth(user_id=user)['headers'])
    assert response.status_code == code, (path, response.status_code, response.text)
    cases.append([path, user, code, response.json()])

for path in (collections, members, access, matches):
    check(path, 403, 'fixture-user-2')
    check(path + '?principal_scope=viewer%3Afixture-user-2')
check(collections + '?include_stale=TRUE&limit=3')
for query in ('limit=1', 'limit=0', 'limit=x', 'limit=1001', 'include_stale=1'):
    check(collections + '?' + query, 422)
for query in ('offset=-1', 'limit=1001', 'offset=abc', 'limit=0'):
    check(members + '?' + query, 422)
check(collections + '/past/members?include_stale=true', 404)
check(collections + '/missing/members', 404)
check(collections + '/empty/members')
check(collections + '/%20/members', 422)
for suffix in ('Movie/TMDB/881001', 'movie/imdb/tt000123', 'series/tvdb/881001',
               'episode/tvdb/881001', 'movie/tmdb/881002', 'movie/tmdb/none'):
    check(identity + suffix)
for suffix in ('movie/tvdb/1', 'episode/tmdb/1', 'movie/tmdb/%20', 'movie/imdb/' + 'a'*129):
    check(identity + suffix, 422)
check(members + '?limit=1')
restart = len(cases)
check(members + '?limit=3&offset=1')
check(members + '?offset=99')
check(access)
check(matches)
revoke = len(cases)
with copy:
    assert copy.execute("UPDATE media_offer_grants SET revoked_at=valid_from WHERE principal_scope=? AND grant_id='grant:fixture:fx-a'", (SCOPE,)).rowcount == 1
    copy.execute("UPDATE media_migration_library_access SET enable_all_folders=1,policy_json=? WHERE principal_scope=?",
                 (json.dumps(dict(enable_all_folders=True, enabled_folder_ids=[])), SCOPE))
check(access)
check(members + '?offset=3')
check(identity + 'movie/tmdb/1001')
stale = len(cases)
with copy:
    copy.execute("UPDATE media_migration_library_access SET state='stale' WHERE principal_scope=?", (SCOPE,))
    copy.execute("UPDATE media_migration_collections SET state='stale' WHERE principal_scope=? AND collection_id='set:1'", (SCOPE,))
    copy.execute("UPDATE provider_media_items SET freshness='stale' WHERE principal_scope=? AND provider_item_id='demo-b'", (SCOPE,))
check(access + '?include_stale=true', 404)
check(members, 404)
check(collections)
check(collections + '?include_stale=true')
check(matches)
print(json.dumps(dict(cases=cases, restart=restart, revoke=revoke, stale=stale)))
