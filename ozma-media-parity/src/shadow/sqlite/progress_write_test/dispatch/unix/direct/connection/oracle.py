"""Run the compatibility middleware and handlers on an independent private copy."""
import hashlib
import json
import os
from pathlib import Path
import sqlite3
import sys
from unittest.mock import patch

os.umask(0o077)
sys.path.insert(0, str(Path(__file__).resolve().parents[8] / 'scripts'))
from shadow_controller_capture import (AppState, AuthConfig, IdentityKeyPair, SEED, ScenarioManager,
                                       TestClient, build_app)
from controller.users import UserManager
from controller.auth import hash_password
from controller.jellyfin_compat import JellyfinCompatibilityRuntime

root = Path.cwd()
private = root / 'private/connection'
private.mkdir()
accounts = ['11111111-1111-4111-8111-111111111111', '22222222-2222-4222-8222-222222222222']
users = [dict(id=uid, username=name, role=role, display_name=display, email='hidden-email',
              connect_account_id='hidden-cloud', password_hash=hash_password('synthetic-'+name))
         for uid, name, role, display in zip(accounts, ['one', 'two'], ['owner', 'member'], ['First viewer', ''])]
for name in ['users.json', 'python.json']:
    (private / name).write_text(json.dumps({'users': users}))
source = sqlite3.connect(root / 'compat/compat.sqlite')
source.execute('CREATE TABLE ozma_parity_authenticated_fixture(run_id TEXT,viewer TEXT)')
run = hashlib.sha256(os.fsencode(root)).hexdigest()
with source:
    source.executemany('INSERT INTO ozma_parity_authenticated_fixture VALUES(?,?)', [(run, u) for u in accounts])
db = sqlite3.connect(private / 'reference.sqlite')
source.backup(db)
source.close()


def open_client():
    manager = UserManager(private / 'python.json')
    runtime = JellyfinCompatibilityRuntime(user_manager=manager, database_path=private / 'reference.sqlite')
    state = AppState()
    with patch('mesh_network.CONFIG_PATH', private / 'mesh.json'), patch.dict(os.environ, {
        'OZMA_MOBILE_STATE_DIR': str(private / 'mobile'), 'OZMA_NODE_COMPONENT_STORE': str(private / 'components'),
        'OZMA_NODE_TOKEN_STORE': str(private / 'nodes.json'), 'OZMA_DATA_DIR': str(private),
    }):
        app = build_app(state, ScenarioManager(private / 'scenario.json', state), auth_config=AuthConfig(enabled=True),
                        user_manager=manager, jellyfin_compat_runtime=runtime, jwt_keypair=IdentityKeyPair.from_seed(SEED))
    return TestClient(app)


if sys.argv[1:] in (['transcode'],['expiry'],['ladder']):
    sys.path.insert(0, str(Path(__file__).resolve().parent))
    from transcode_oracle import capture
    print(json.dumps(capture(root, private, accounts, open_client, db, expiry=sys.argv[1]=='expiry', dual=sys.argv[1]=='ladder')))
    sys.exit(0)

if sys.argv[1:] == ['assets']:
    sys.path.insert(0, str(Path(__file__).resolve().parent))
    from assets_oracle import capture
    print(json.dumps(capture(root, private, accounts, open_client, db)))
    sys.exit(0)

if sys.argv[1:] in (['library'], ['extras']):
    sys.path.insert(0, str(Path(__file__).resolve().parent))
    from library_oracle import capture
    print(json.dumps(capture(root, private, accounts, open_client, db, extras=sys.argv[1]=='extras')))
    sys.exit(0)

client = open_client()
tokens = {'invalid': 'hidden-invalid'}
cases = []


def check(path, status=200, *, body=None, issue='', emby='', browser='', restart=False, lost=False, fill=False,
          expire='', query=''):
    global client
    if restart:
        client.close()
        client = open_client()
    if fill:
        count, = db.execute('SELECT count(*) FROM compat_tokens WHERE user_id=?', (accounts[0],)).fetchone()
        with db:
            db.executemany('INSERT INTO compat_tokens(token_hash,user_id,expires_at) VALUES(?,?,unixepoch()+43200)',
                           [(f'{i:064x}', accounts[0]) for i in range(64-count)])
    headers = {}
    if expire:
        with db:
            db.execute('UPDATE compat_tokens SET expires_at=unixepoch()-1 WHERE token_hash=?',
                       (hashlib.sha256(tokens[expire].encode()).hexdigest(),))
    if browser:
        headers['Authorization'] = f'MediaBrowser Token="{tokens[browser]}"'
    if emby:
        headers['X-Emby-Token'] = tokens[emby]
    if issue:
        headers.update({'X-Emby-Device-Id': 'x'*140, 'X-Emby-Device-Name': 'synthetic TV', 'X-Emby-Client': 'test'})
    method = 'POST' if body is not None else 'GET'
    target = path+'?api_key='+tokens[query] if query else path
    r = client.request(method, target, headers=headers, json=body)
    assert r.status_code == status, (path, r.status_code, status)
    doc = r.json() if r.content else None
    if status == 422:
        # FastAPI may echo the rejected input. Compare status and effects only.
        assert doc['detail']
        doc = None
    if issue:
        value = doc.pop('AccessToken')
        assert len(value) == 43 and value not in tokens.values()
        uid, ttl = db.execute('SELECT user_id,expires_at-unixepoch() FROM compat_tokens WHERE token_hash=?',
                              (hashlib.sha256(value.encode()).hexdigest(),)).fetchone()
        assert uid == doc['User']['Id'] and 43140 <= ttl <= 43200
        tokens[issue] = value
    rows = db.execute('SELECT user_id,revoked_at IS NOT NULL FROM compat_tokens ORDER BY 1,2').fetchall()
    seen = sorted(u['id'] for u in json.loads((private / 'python.json').read_text())['users'] if u.get('last_seen'))
    cases.append(dict(method=method, path=path, status=status, body=body, issue=issue, emby=emby, browser=browser,
                      restart=restart, lost=lost, fill=fill, doc=doc, rows=rows, seen=seen, retry=r.headers.get('retry-after'),
                      expire=expire, query=query))


one = {'Username': 'one', 'Pw': 'synthetic-one'}
two = {'username': 'two', 'password': 'synthetic-two'}
login = '/Users/AuthenticateByName'
lower = '/Users/authenticatebyname'
public = ['/System/Info/Public', '/Users/Public', '/QuickConnect/Enabled', '/Branding/Configuration']
for prefix in ['', '/emby']:
    for path in public:
        check(prefix+path)
    for path in ['/System/Info', '/System/Endpoint', '/Users/Me', '/Users/'+accounts[0]]:
        check(prefix+path, 401)
check('/users/public')
for invalid in [{'Username': 'one'}, dict(one, Pw=''), dict(one, Pw=42), dict(one, Pw='x'*513),
                dict(one, password='hidden-duplicate'), dict(one, Extra='hidden-extra')]:
    check(login, 422, body=invalid)
check(login, 401, body=dict(one, Pw='hidden-wrong'))
check(lower, 401, body=dict(one, Username='unknown'))
check(login, body=one, issue='a')
check('/emby'+lower, body=two, issue='b')
check('/Users/Me', emby='a', browser='b')
check('/Users/Me', 401, emby='invalid', browser='a')
check('/Users/Me', 401, query='a')
check('/Users/Public', emby='a', browser='b')
for prefix in ['', '/emby']:
    check(prefix+'/System/Info', browser='a', restart=not prefix)
    check(prefix+'/System/Endpoint', emby='b')
    check(prefix+'/Users/Me', browser='b')
    check(prefix+'/Users/'+accounts[0], emby='a')
    check(prefix+'/Users/'+accounts[1], browser='b')
    check(prefix+'/Users/'+accounts[1], 404, emby='a')
    check(prefix+'/Users/'+accounts[0], 404, browser='b')
check(lower, body=one, issue='second')
check('/Sessions/Logout', 204, emby='a', body={})
check('/Users/Me', 401, browser='a', restart=True)
check('/Users/Me', browser='second')
check('/emby/Users/Me', emby='b')
check('/emby'+login, body=two, issue='again')
check('/emby/Sessions/Logout', 204, browser='b', body={})
check('/emby/Users/Me', 401, emby='b')
check(login, body=one, issue='lost', lost=True)
check('/System/Info/Public', restart=True)
check('/Users/Me', emby='again')
check('/Users/Me', browser='second')
check('/emby'+lower, 429, body=one, fill=True)
check('/Users/Me', 401, emby='second', expire='second')
check('/Users/Me', emby='again')
print(json.dumps(cases))
