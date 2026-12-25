# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Python owners for the private signed Unix progress test. No external paths."""
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import sqlite3
import sys
from contextlib import closing
from unittest.mock import patch

root = Path.cwd()
assert not sys.flags.optimize and re.fullmatch(r'ozma-post-\d+-\d+', root.name)
assert root.stat().st_uid == os.getuid() and root.stat().st_mode & 0o077 == 0
assert (root / 'private/owner').read_text() in ('before', 'after', 'packaged', 'python-before', 'python-after',
                                             'drain', 'supervised', 'unproven')
assert sys.argv[1:] in (['first'], ['last'], ['contend'])
os.umask(0o077)
lock = os.open('.', os.O_DIRECTORY | os.O_RDONLY)
try:
    fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
except BlockingIOError:
    sys.exit(75)
assert sys.argv[1] != 'contend'

sys.path.insert(0, str(Path(__file__).resolve().parent))
from shadow_controller_capture import (AppState, AuthConfig, ControllerHarness, IdentityKeyPair,
                                       ScenarioManager, SCOPE, TestClient, build_app)
from controller.media_playback_sqlite import SqlitePlaybackOwnerRegistry
from controller.jellyfin_compat import JellyfinCompatibilityRuntime
from controller.auth import hash_password
from controller.users import UserManager

first = sys.argv[1] == 'first'
private = root / 'private/connection'
index, registry, compat = [root / p for p in ('index/native.sqlite', 'registry/native.sqlite', 'compat/compat.sqlite')]
package = root / 'hls' / ('a' * 32)
paths = [index, registry, compat, package / 'master.m3u8', package / '240p/index.m3u8', package / '240p/segment_00000.ts']
key = root / 'keys/controller-jwt.key'
uid = '11111111-1111-4111-8111-111111111111'
if first:
    private.mkdir()
    key.parent.mkdir()
    key.write_bytes(os.urandom(32))
    (private / 'library-scope').write_text(SCOPE)
    (private / 'users.json').write_text(json.dumps({'users': [dict(id=uid, username='one', role='owner',
        display_name='First viewer', password_hash=hash_password('synthetic-one'))]}))

def fingerprint(path):
    info = path.lstat()
    assert path.is_file() and not path.is_symlink() and info.st_nlink == 1
    return [info.st_dev, info.st_ino]

def dump(path, skip=()):
    with closing(sqlite3.connect(f'file:{path}?mode=rw', uri=True)) as db:
        assert db.execute('PRAGMA integrity_check').fetchall() == [('ok',)]
        assert not db.execute('PRAGMA foreign_key_check').fetchall()
        return hashlib.sha256('\n'.join(line for line in db.iterdump() if not line.startswith(skip)).encode()).hexdigest()

def stable():
    with closing(sqlite3.connect(f'file:{index}?mode=rw', uri=True)) as db:
        other = db.execute('SELECT * FROM media_playback_progress WHERE NOT '
                           '(principal_scope=? AND work_id=? AND edition_id=?) ORDER BY 1,2,3',
                           (SCOPE, 'movie:tmdb:1001', 'jellyfin:fx-a')).fetchall()
        assert other
    return dict(files=[fingerprint(p) for p in [*paths, key]], compat=dump(compat),
                other=[list(row) for row in other],
                index=dump(index, ('INSERT INTO "media_playback_progress"', 'INSERT INTO "owner_audit"')),
                assets=[hashlib.sha256(p.read_bytes()).hexdigest() for p in paths[3:]])

if not first:
    state = json.loads(sys.stdin.readline())
    assert stable() == state['stable']
    dump(registry)

pair = IdentityKeyPair.from_seed(key.read_bytes())
h = ControllerHarness(private, index, pair, 'owner')
h.app.state.media_index = h.index
h.app.state.media_playback = SqlitePlaybackOwnerRegistry(registry, ttl_seconds=10, max_sessions=4,
                                                        clock=lambda: 201.0 if first else 203.0)
manager = UserManager(private / 'users.json')
runtime = JellyfinCompatibilityRuntime(user_manager=manager, database_path=compat)
with patch('mesh_network.CONFIG_PATH', private / 'mesh-compat.json'), patch.dict(os.environ, {
    'OZMA_MOBILE_STATE_DIR': str(private / 'mobile'), 'OZMA_NODE_COMPONENT_STORE': str(private / 'components'),
    'OZMA_NODE_TOKEN_STORE': str(private / 'nodes.json'), 'OZMA_DATA_DIR': str(private),
}):
    app = build_app(AppState(), ScenarioManager(private / 'scenario.json', AppState()), auth_config=AuthConfig(enabled=True),
                    user_manager=manager, jellyfin_compat_runtime=runtime, jwt_keypair=pair)
app.state.media_catalog_runtime = (h.index, None, SCOPE, uid)
os.environ['OZMA_MEDIA_HLS_ROOT'] = str(root / 'hls')
jf = TestClient(app)
base = '/api/v1/media/playback'
progress = '/api/v1/media/progress'
query = '?work_id=movie:tmdb:1001&edition_id=jellyfin:fx-a'
opening = dict(offer_id='offer:fixture:fx-a', owner_id='handoff', encoder_id='enc', destination_id='dest')
if first:
    state = dict(jwt=h.auth(scopes=('read', 'write'))['_token'])
headers = {'Authorization': 'Bearer ' + state['jwt']}

def post(path, data, status=200):
    r = h.client.post(path, json=data, headers=headers)
    assert r.status_code == status, (path, r.status_code)
    return r.json()

def observe(lease, status=200):
    r = h.client.get(base, params={'session_id': lease['session_id']}, headers=headers)
    assert r.status_code == status, r.status_code
    return r.json()

def event(lease, seq, kind, position, status=200):
    return post(base+'/event', dict(lease, sequence=seq, event=kind, position_ms=position), status)

if first:
    with closing(sqlite3.connect(index)) as db:
        assert db.execute('PRAGMA journal_mode=WAL').fetchone()[0] == 'wal'
    state['seed'] = post(progress, dict(offer_id=opening['offer_id'], position_ms=899, duration_ms=1000))['progress']
    with closing(sqlite3.connect(index)) as db:
        db.executescript('''CREATE TABLE owner_audit(position INTEGER);
          CREATE TRIGGER handoff_update AFTER UPDATE ON media_playback_progress BEGIN
          INSERT INTO owner_audit VALUES(new.position_ms); END;''')
    lease = state['lease'] = post(base+'/open', opening)
    event(lease, 1, 'playing', 650)
    state['opening'] = opening
    state['observed'] = observe(lease)
    state['login'] = jf.post('/Users/AuthenticateByName', json={'Username':'one','Pw':'synthetic-one'}).json()['AccessToken']
    item = runtime.compat_item_id(uid, SCOPE, 'jellyfin', 'fx-a')
    session = h.index.get_hls_session(package.name, SCOPE)
    ticket = runtime.issue_stream_ticket(state['login'], uid, item, session.offer_id, session.grant_id, ttl_seconds=3600)
    play = runtime.create_playback_session(state['login'], uid, item, session.offer_id, session.grant_id)
    runtime.bind_hls_session(play, package.name)
    state['master'] = f'/Videos/{item}/hls/{play}/{package.name}/master.m3u8?api_key={ticket}&PlaySessionId={play}'
    state['stable'] = stable()
else:
    assert stable() == state['stable']
    lease = state['lease']
    observed = observe(lease)
    expected = (dict(sequence=3, state='playing', position_ms=800) if state.get('successor') else
                dict(sequence=2, state='paused', position_ms=725))
    assert observed == dict(state['observed'], **expected)
    assert observed['active'] and not observed['expired']

def check_progress():
    r = h.client.get(progress+query, headers=headers)
    assert r.status_code == 200
    assert r.json()['progress'] == (state['seed'] if first else state['expected'])

check_progress()
assert jf.get('/Users/Me', headers={'X-Emby-Token':state['login']}).json()['Id'] == uid
url = state['master']
digests = []
for path in paths[3:]:
    r = jf.get(url)
    assert r.status_code == 200, r.status_code
    digests.append(hashlib.sha256(r.content).hexdigest())
    if path.suffix == '.m3u8':
        url, = [line for line in r.text.splitlines() if line and not line.startswith('#')]
    else:
        assert r.content == path.read_bytes()
if first:
    state['digests'] = digests
    print(json.dumps(state), flush=True)
    assert sys.stdin.readline() == 'release\n'
    check_progress()
else:
    assert digests == state['digests']
    with closing(sqlite3.connect(index)) as db:
        assert list(db.execute('SELECT position FROM owner_audit')) == ([(1000,)] if state['committed'] else [])
    post(base+'/open', opening, 409)
    event(lease, observed['sequence'], 'closed', 900, 409)
    if not state.get('successor'):
        event(lease, 3, 'playing', 800)
    event(lease, 4, 'closed', 900)
    fresh = post(base+'/open', opening)
    assert fresh['generation'] == lease['generation'] + 1 and fresh['lease_token'] != lease['lease_token']
    assert fresh['session_id'] != lease['session_id']
    event(fresh, 1, 'playing', 1000)
    before = dump(registry)
    event(lease, 5, 'closed', 901, 409)
    event(dict(fresh, generation=lease['generation']), 2, 'closed', 1001, 409)
    event(dict(fresh, lease_token=lease['lease_token']), 2, 'closed', 1001, 403)
    observe(lease, 409)
    assert dump(registry) == before and observe(fresh)['position_ms'] == 1000
    event(fresh, 2, 'closed', 1100)
    assert not observe(fresh)['active']
    with closing(sqlite3.connect(registry)) as db:
        rows = db.execute('SELECT session_id, generation, token_digest, active, expired, invalidated, '
                          'last_sequence, position_ms FROM playback_owner_sessions '
                          'WHERE owner_id=? ORDER BY generation', (opening['owner_id'],)).fetchall()
        assert rows == [(entry['session_id'], entry['generation'], hashlib.sha256(entry['lease_token'].encode()).digest(),
                         0, 0, invalidated, sequence, position)
                        for entry, invalidated, sequence, position in [(lease, 1, 4, 900), (fresh, 0, 2, 1100)]]
    check_progress()
    assert stable() == state['stable']
    print('reopened', flush=True)
    assert sys.stdin.readline() == 'release\n'
