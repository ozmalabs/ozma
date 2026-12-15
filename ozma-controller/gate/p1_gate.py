#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""P1 gate driver: the grid fixtures through one edge, three implementations.

    p1_gate.py series   --base URL --state DIR --log FILE --label L --out F [--password P]
    p1_gate.py compare  --runs a1.json b.json c.json a2.json --report out.md
    p1_gate.py rollback --base URL --state DIR --log FILE --config CFG --pid PID --out F

``series`` runs against a controller started by ``run_p1_gate.sh``: every
step of ``capabilities/grid/fixtures/http.json`` in order, every case of
``denied.json`` (``unavailable-state`` by killing the grid's owner and
watching the supervisor restart it), the events of ``events.json`` (the
legacy event WebSocket and the core bus), and extra probes outside the
fixtures. Principals as the fixtures define them: ``read`` is a legacy
``guest`` user (scopes ``[read]``), ``write`` a ``member`` (``[read,
write]``), ``admin`` the legacy password token (``[read, write, admin]``);
all tokens are issued by the legacy controller. Every request carries an
``idempotency-key`` so the edge's audit line (implementation, who answered,
fault) can be matched to it.

``compare`` checks the runs against each other and against the fixtures
after the documented normalisation (see ``NORMALISATION``) and writes the
report. ``rollback`` rehearses rust → python → legacy under load.
"""
import argparse
import asyncio
import copy
import json
import os
import re
import signal
import subprocess
import sys
import threading
import time
from pathlib import Path

import aiohttp
import httpx

HERE = Path(__file__).resolve().parent
CAP = HERE.parent / 'capabilities' / 'grid'
FIX = CAP / 'fixtures'
REPO = HERE.parent.parent
G = '/api/v1/grid'
STUB = 'http://127.0.0.1:18399'
USER_PASSWORD = 'P1-gate-user-passw0rd!'
DESK_B = '192.0.2.11'
OUTSIDE_DESK = '192.0.2.12'
WG_SOURCE = '10.200.0.5'
HEADERS_THAT_MATTER = ('content-type', 'allow', 'location', 'access-control-allow-origin',
                       'access-control-allow-methods', 'www-authenticate')

NORMALISATION = [
    ('N1', 'JSON pointers the fixture lists as `volatile` (`last_seen`, `claimed_at`: time.monotonic()) are '
           'compared by type (number), not value.'),
    ('N2', '`/grid_name` is `Ozma Grid` in every deployed run: main.py cannot set the grid name (legacy defect 8), '
           'the fixtures were captured with `GridService(name="Fixture Grid")`. Runs are compared with each other '
           'unchanged and with the fixture after substituting the name.'),
    ('N3', 'Denied and unauthenticated requests are compared with the fixture `legacy_response` in every run: with '
           '`legacy_error_bodies` (default until C1) the edge answers them for split-out routes with the legacy '
           'bodies and scope rule. The A4 bodies of `edge_expected` are checked by '
           '`cargo test -p ozma-controller --test grid` with the option off.'),
    ('N4', '`unavailable-state` (grid not serving): the fixture `legacy_response` (`Grid service not available`) '
           'is what `build_app(grid=None)` answers; under the core "not serving" is the owner\'s worker gone, '
           'answered by the host with the A4 fault `unavailable`, `edge_expected`. Compared with `edge_expected`.'),
]

# Probes outside the fixtures: (id, principal, method, path, query, body, extra headers).
# body: dict/list -> JSON, str -> raw text with content-type application/json.
PROBES = [
    ('head-state', 'read', 'HEAD', f'{G}/state', None, None, {}),
    ('cors-get', 'read', 'GET', f'{G}/state', None, None, {'origin': 'http://example.test'}),
    ('cors-preflight', None, 'OPTIONS', f'{G}/desks', None, None,
     {'origin': 'http://example.test', 'access-control-request-method': 'POST'}),
    ('trailing-slash', 'read', 'GET', f'{G}/desks/', None, None, {}),
    ('encoded-slash-reroutes', 'read', 'GET', f'{G}/desks/desk-b%2Ffailover-candidates', None, None, {}),
    ('encoded-space', 'read', 'GET', f'{G}/desks/no%20such', None, None, {}),
    ('patch-not-allowed', 'write', 'PATCH', f'{G}/desks', None, {'id': 'x'}, {}),
    ('write-only-token-read', 'write-only', 'GET', f'{G}/state', None, None, {}),
    ('expired-token', 'expired', 'GET', f'{G}/state', None, None, {}),
    ('wireguard-bypass', 'wireguard', 'GET', f'{G}/claims', None, None, {}),
    ('put-desk-id-kwarg', 'write', 'PUT', f'{G}/desks/desk-b', None, {'desk_id': 'x'}, {}),
    ('list-body', 'write', 'POST', f'{G}/desks', None, '[1]', {}),
    ('empty-body', 'write', 'POST', f'{G}/claims', None, '', {}),
    ('bom-body', 'write', 'POST', f'{G}/claims', None, '\ufeff{"mark_id": "m-bom", "desk_id": "desk-b"}', {}),
    ('release-bom', 'write', 'DELETE', f'{G}/claims/m-bom', {'desk_id': 'desk-b'}, None, {}),
    ('release-query-repeat', 'write', 'DELETE', f'{G}/claims/none', [('desk_id', 'a'), ('desk_id', 'b')], None, {}),
    ('release-charset-ignored', 'write', 'DELETE', f'{G}/claims/none', None, {'desk_id': 'desk-b'},
     {'content-type': 'application/json; charset=utf-8'}),
    ('unicode-register', 'write', 'POST', f'{G}/desks', None,
     {'id': 'desk-\u00fc', 'host': DESK_B, 'name': 'D\u00e9sk \u2713', 'marks': {'z': 1, 'a': 2}}, {}),
    ('unicode-get', 'read', 'GET', f'{G}/desks/desk-%C3%BC', None, None, {}),
    ('unicode-delete', 'write', 'DELETE', f'{G}/desks/desk-%C3%BC', None, None, {}),
    ('typed-loosely-register', 'write', 'POST', f'{G}/desks', None,
     {'id': 7, 'host': DESK_B, 'priority': '9', 'failover_group': 'zone-1'}, {}),
    ('typed-loosely-failover', 'read', 'GET', f'{G}/desks/desk-b/failover-candidates', None, None, {}),
    ('typed-loosely-get-int-id', 'read', 'GET', f'{G}/desks/7', None, None, {}),
    ('typed-loosely-delete', 'write', 'DELETE', f'{G}/desks/7', None, None, {}),
    ('bigint-register', 'write', 'POST', f'{G}/desks', None,
     {'id': 'desk-big', 'host': DESK_B, 'priority': 2 ** 70}, {}),
    ('bigint-get', 'read', 'GET', f'{G}/desks/desk-big', None, None, {}),
    ('bigint-delete', 'write', 'DELETE', f'{G}/desks/desk-big', None, None, {}),
]
# Run last: these leave the legacy and Python grids broken in memory.
# Python sets a DeskInfo method from a PUT body (NaN first, while saves still work).
LAST_PROBES = [
    ('nan-register', 'write', 'POST', f'{G}/desks', None, f'{{"id": "desk-nan", "host": "{DESK_B}", "priority": NaN}}', {}),
    ('nan-list', 'read', 'GET', f'{G}/desks', None, None, {}),
    ('nan-unregister', 'write', 'DELETE', f'{G}/desks/desk-nan', None, None, {}),
    ('put-method-attribute', 'write', 'PUT', f'{G}/desks/desk-b', None, {'to_dict': 1}, {}),
    ('after-method-attribute', 'write', 'POST', f'{G}/claims', None, {'mark_id': 'm-late', 'desk_id': 'desk-b'}, {}),
]

# Probe differences that are expected, with their classification.
EXPECTED_PROBE_DIFFS = {
    'cors-get': ('edge gap', 'The legacy app adds CORS headers (`CORSMiddleware`, allow_origins=*) to every response; '
                 'a split-out capability does not, and the edge does not either.'),
    'egress-outside-profile': ('intended (lease enforcement)', 'A Desk outside the `grid-desks` egress profile is '
                               'never contacted by the Python and Rust workers and goes offline; the legacy '
                               'controller has no egress policy and polls it.'),
    'unicode-get': ('residual (Rust)', 'An object a client sent inside a field (`marks: {"z": 1, "a": 2}`) comes back '
                    'with sorted keys from the Rust grid: request values are serde_json values, whose maps are '
                    'sorted (the workspace does not enable `preserve_order`). Top-level and record keys keep '
                    'Python\'s order.'),
    'bigint-get': ('residual (Rust)', 'Integers beyond 64 bits: Python keeps them exact, the Rust grid stores them '
                   'as f64 (serde_json without arbitrary_precision).'),
    'nan-register': ('residual (Rust)', 'Python `json.loads` accepts `NaN`: the legacy and Python grids store the '
                     'Desk (and FastAPI renders the value as `null`); the Rust grid rejects the body with 500 and '
                     'stores nothing.'),
    'nan-list': ('residual (Rust)', 'Follows from nan-register: the listing has `desk-nan` with `priority: null` in '
                 'the legacy and Python grids, not in the Rust grid.'),
    'put-method-attribute': ('residual (Rust)', 'Setting a DeskInfo method (`to_dict`) through PUT: Python sets it, '
                             'then fails on save (500) and the Desk stays broken in memory; Rust answers 500 '
                             'without changing anything.'),
    'after-method-attribute': ('residual (Rust)', 'Follows from put-method-attribute: every later write fails in '
                               'Python (500) until the process restarts; the Rust grid is unaffected.'),
}


# ── Helpers ─────────────────────────────────────────────────────────────────

def scrub(value, pointers):
    value = copy.deepcopy(value)
    for p in pointers:
        parts = [int(x) if x.isdigit() else x for x in p.strip('/').split('/')]
        node = value
        try:
            for k in parts[:-1]:
                node = node[k]
            v = node[parts[-1]]
        except (KeyError, IndexError, TypeError):
            continue
        if isinstance(v, (int, float)) and not isinstance(v, bool):
            node[parts[-1]] = 0
        else:
            node[parts[-1]] = f'<not a number: {v!r}>'
    return value


def record(resp, volatile=()):
    out = {'status': resp.status_code,
           'headers': {h: resp.headers.get_list(h) for h in HEADERS_THAT_MATTER if resp.headers.get_list(h)},
           'text': resp.text}
    try:
        data = json.loads(resp.content)
        out['json'] = scrub(data, volatile)
        out['normalized'] = json.dumps(out['json'], ensure_ascii=False)
    except ValueError:
        out['normalized'] = resp.text
    return out


class Driver:
    def __init__(self, base, label, password):
        self.base = base.rstrip('/')
        self.label = label
        self.password = password
        self.n = 0
        self.client = httpx.Client(timeout=60, follow_redirects=False)
        self.tokens = {}

    def key(self):
        self.n += 1
        return f'p1-{self.label}-{self.n}'

    def request(self, principal, method, path, query=None, body=None, headers=None, client=None):
        h = dict(headers or {})
        if principal is not None and principal in self.tokens:
            h['authorization'] = f'Bearer {self.tokens[principal]}'
        key = self.key()
        h['idempotency-key'] = key
        kwargs = {'params': query or None, 'headers': h}
        if isinstance(body, str):
            h.setdefault('content-type', 'application/json')
            kwargs['content'] = body.encode()
        elif body is not None:
            if 'content-type' in h:
                kwargs['content'] = json.dumps(body).encode()
            else:
                kwargs['json'] = body
        resp = (client or self.client).request(method, self.base + path, **kwargs)
        return key, resp

    def wait_ready(self, path=f'{G}/state', principal='admin', timeout=300):
        deadline = time.time() + timeout
        while time.time() < deadline:
            try:
                _, r = self.request(principal, 'GET', path)
                if r.status_code == 200:
                    return r
            except httpx.HTTPError:
                pass
            time.sleep(0.25)
        raise SystemExit(f'{path} not 200 after {timeout} s')

    def login(self):
        r = self.client.post(self.base + '/api/v1/auth/token', json={'password': self.password})
        r.raise_for_status()
        self.tokens['admin'] = r.json()['token']
        for principal, (user, role) in {'read': ('p1-reader', 'guest'), 'write': ('p1-writer', 'member')}.items():
            r = self.client.post(self.base + '/api/v1/users', headers={'authorization': f'Bearer {self.tokens["admin"]}'},
                                 json={'username': user, 'password': USER_PASSWORD, 'role': role})
            if r.status_code not in (200, 409):
                raise SystemExit(f'create user {user}: {r.status_code} {r.text}')
            r = self.client.post(self.base + '/api/v1/auth/token', json={'username': user, 'password': USER_PASSWORD})
            r.raise_for_status()
            self.tokens[principal] = r.json()['token']
            granted = r.json()['scopes']
            want = {'read': ['read'], 'write': ['read', 'write']}[principal]
            if granted != want:
                raise SystemExit(f'{user} got scopes {granted}, expected {want}')


def mint(seed_file, scopes, expiry):
    """A token as the legacy controller issues it (controller/auth.py create_jwt), for scopes it never issues."""
    code = ('import sys; sys.path.insert(0, sys.argv[1]); from auth import create_jwt; '
            'from transport import IdentityKeyPair; import json; '
            'k = IdentityKeyPair.from_seed(open(sys.argv[2], "rb").read()); '
            'print(create_jwt(k, json.loads(sys.argv[3]), int(sys.argv[4]), subject="p1-minted"))')
    py = os.environ.get('OZMA_GATE_PYTHON', '/usr/bin/python3')
    out = subprocess.run([py, '-c', code, os.environ['P1_CONTROLLER_DIR'], seed_file, json.dumps(scopes), str(expiry)],
                         check=True, capture_output=True, text=True)
    return out.stdout.strip()


class Events(threading.Thread):
    """The legacy event WebSocket, recorded with arrival times."""

    def __init__(self, base, token):
        super().__init__(daemon=True)
        self.url = base.replace('http://', 'ws://') + f'/api/v1/events?token={token}'
        self.events = []
        self.error = None
        self.stop_flag = False
        self.connected = threading.Event()

    def run(self):
        asyncio.run(self._run())

    async def _run(self):
        try:
            async with aiohttp.ClientSession() as s:
                async with s.ws_connect(self.url, timeout=10, max_msg_size=0) as ws:
                    self.connected.set()
                    while not self.stop_flag:
                        try:
                            msg = await ws.receive(timeout=0.2)
                        except asyncio.TimeoutError:
                            continue
                        if msg.type != aiohttp.WSMsgType.TEXT:
                            break
                        try:
                            data = json.loads(msg.data)
                        except ValueError:
                            data = {}
                        self.events.append({'t': time.time(), 'type': data.get('type'), 'bytes': len(msg.data)})
        except Exception as error:  # noqa: BLE001 - recorded
            self.error = repr(error)
            self.connected.set()


ANSI = re.compile(r'\x1b\[[0-9;]*m')
FIELD = re.compile(r'(\w+)=("(?:[^"\\]|\\.)*"|\S+)')


def audit_lines(log):
    out = []
    for line in Path(log).read_text(errors='replace').splitlines():
        line = ANSI.sub('', line)
        if 'ozma_controller::audit' not in line:
            continue
        fields = {k: v[1:-1] if v.startswith('"') else v for k, v in FIELD.findall(line.split('ozma_controller::audit', 1)[1])}
        fields['message'] = 'grid core-bus event' if 'grid core-bus event' in line else (
            'grid request' if 'grid request' in line else 'core call' if 'core call' in line else 'other')
        out.append(fields)
    return out


def stub(path, method='GET'):
    return httpx.request(method, STUB + path, timeout=5).json()


def workload_records(state):
    records = []
    for p in sorted(Path(state, 'workloads').rglob('*.json')):
        try:
            r = json.loads(p.read_text())
        except (ValueError, OSError):
            continue
        if isinstance(r, dict) and 'workload_id' in r:
            r.pop('launch_handle', None)
            records.append(r)
    return records


def live_pid(state, capability):
    for r in workload_records(state):
        if r['capability'] == capability and r['state'] == 'running' and r.get('pid'):
            return r['pid']
    return None


# ── Series ─────────────────────────────────────────────────────────────────

def run_series(args):
    d = Driver(args.base, args.label, args.password)
    d.wait_ready('/health', principal=None)
    d.login()
    d.wait_ready()
    seed = os.environ['P1_JWT_SEED']
    d.tokens['write-only'] = mint(seed, ['write'], 3600)
    d.tokens['expired'] = mint(seed, ['read'], -10)
    wg = httpx.Client(timeout=30, transport=httpx.HTTPTransport(local_address=WG_SOURCE))
    events = Events(d.base, d.tokens['admin'])
    events.start()
    events.connected.wait(15)
    time.sleep(2.0)  # idle window: events that arrive without grid traffic
    idle_end = time.time()
    stub('/reset', 'POST')
    out = {'label': args.label, 'implementation': args.implementation, 'steps': [], 'denied': [], 'probes': [],
           'idle_end': idle_end}

    http = json.loads((FIX / 'http.json').read_text())
    for step in http['steps']:
        if step['id'] == 'desk-update-any-attribute':
            # Desk B stops answering before it is set offline, so the health
            # loop leaves it offline (as the fixture expects) in every run.
            stub(f'/set?ip={DESK_B}&up=0', 'POST')
        req = step['request']
        t0 = time.time()
        body = req.get('json', req.get('body'))
        key, r = d.request(step['principal'], req['method'], req['path'], req.get('query'), body)
        out['steps'].append({'id': step['id'], 'key': key, 't0': t0, 't1': time.time(),
                             'response': record(r, step.get('volatile', []))})

    denied = json.loads((FIX / 'denied.json').read_text())
    _, before = d.request('admin', 'GET', f'{G}/state')
    for case in denied['cases']:
        if case['id'] == 'unavailable-state':
            continue
        req = case['request']
        key, r = d.request(case['principal'], req['method'], req['path'], req.get('query'), req.get('json'))
        out['denied'].append({'id': case['id'], 'key': key, 'response': record(r)})
    _, after = d.request('admin', 'GET', f'{G}/state')
    vol = ['/desks/0/last_seen']
    out['denied_effect'] = {'before': record(before, vol)['normalized'], 'after': record(after, vol)['normalized']}

    for pid_, principal, method, path, query, body, headers in PROBES:
        client = wg if principal == 'wireguard' else None
        key, r = d.request(None if principal == 'wireguard' else principal, method, path, query, body, headers, client)
        out['probes'].append({'id': pid_, 'key': key, 'response': record(r, ['/last_seen', '/candidates/0/last_seen'])})
    # Egress: a Desk outside the grid-desks profile.
    hits0 = stub('/hits')['hits'].get(OUTSIDE_DESK, 0)
    key, r = d.request('write', 'POST', f'{G}/desks', None, {'id': 'desk-c', 'host': OUTSIDE_DESK, 'port': 7380})
    time.sleep(11)
    key2, r2 = d.request('read', 'GET', f'{G}/desks/desk-c')
    hits = stub('/hits')['hits'].get(OUTSIDE_DESK, 0) - hits0
    d.request('write', 'DELETE', f'{G}/desks/desk-c')
    out['probes'].append({'id': 'egress-outside-profile', 'key': key2,
                          'response': {'status': r2.status_code, 'normalized': json.dumps(
                              {'online': r2.json().get('online'), 'health_checks_received': hits > 0})}})

    # unavailable-state: the grid's owner process dies; the host answers
    # `unavailable` until the supervisor has a new generation serving.
    owner = 'legacy' if args.implementation == 'legacy' else 'grid'
    _, before = d.request('admin', 'GET', f'{G}/state')
    pid = live_pid(args.state, owner)
    os.kill(pid, signal.SIGKILL)
    t_kill = time.time()
    seen = None
    after_kill = []
    # A request already on the dead connection resolves `uncertain` (504);
    # once the host has fenced the generation, requests get `unavailable`.
    while time.time() - t_kill < 10 and seen is None:
        key, r = d.request('read', 'GET', f'{G}/state')
        after_kill.append(r.status_code)
        if r.status_code == 503:
            seen = (key, r)
        time.sleep(0.01)
    recovered = d.wait_ready(timeout=400)
    t_back = time.time()
    _, after = d.request('admin', 'GET', f'{G}/state')
    vol = ['/desks/0/last_seen']
    out['unavailable'] = {
        'killed': owner, 'pid': pid,
        'key': seen[0] if seen else None,
        'response': record(seen[1]) if seen else None,
        'recovered_after_s': round(t_back - t_kill, 2),
        'statuses_after_kill': sorted({str(c): after_kill.count(c) for c in set(after_kill)}.items()),
        'state_survived': record(before, vol)['normalized'] == record(after, vol)['normalized'],
        'new_pid': live_pid(args.state, owner),
    }
    _ = recovered
    for pid_, principal, method, path, query, body, headers in LAST_PROBES:
        key, r = d.request(principal, method, path, query, body, headers)
        out['probes'].append({'id': pid_, 'key': key, 'response': record(r, ['/desks/0/last_seen'])})

    time.sleep(1.0)
    events.stop_flag = True
    events.join(5)
    out['events'] = events.events
    out['events_error'] = events.error
    out['audit'] = audit_lines(args.log)
    out['workloads'] = workload_records(args.state)
    Path(args.out).write_text(json.dumps(out, indent=1, ensure_ascii=False))
    print(f'{args.label}: {len(out["steps"])} steps, {len(out["denied"])} denied cases, {len(out["probes"])} probes, '
          f'{len(out["events"])} websocket events, unavailable {out["unavailable"]["response"]["status"] if out["unavailable"]["response"] else None}')


# ── Comparison ─────────────────────────────────────────────────────────────

def by_key(run):
    return {a.get('request_id'): a for a in run['audit'] if a.get('message') == 'grid request' and a.get('request_id')}


def step_events(run, step, noise):
    """Event types that arrived during the step (until the next step began)."""
    return sorted(e['type'] for e in run['events'] if step['t0'] <= e['t'] < step['t1_next'] and e['type'] not in noise)


def compare(args):
    runs = [json.loads(Path(p).read_text()) for p in args.runs]
    http = {s['id']: s for s in json.loads((FIX / 'http.json').read_text())['steps']}
    denied = {c['id']: c for c in json.loads((FIX / 'denied.json').read_text())['cases']}
    expected_events = json.loads((FIX / 'events.json').read_text())['expected']
    labels = [r['label'] for r in runs]
    lines = ['# P1 comparison', '', f'Runs: {", ".join(f"{r["label"]} ({r["implementation"]})" for r in runs)}', '',
             '## Normalisation', '']
    lines += [f'- {k}: {v}' for k, v in NORMALISATION]
    ok = True
    problems = []
    audits = [by_key(r) for r in runs]

    # Event noise: types seen in the idle window before the first step.
    for r in runs:
        r['noise'] = sorted({e['type'] for e in r['events'] if e['t'] < r['idle_end']})
        for i, s in enumerate(r['steps']):
            s['t1_next'] = r['steps'][i + 1]['t0'] if i + 1 < len(r['steps']) else s['t1'] + 1.0

    def fault(i, key):
        a = audits[i].get(key)
        return (a or {}).get('fault', '<no audit line>'), (a or {}).get('implementation'), (a or {}).get('answered_by')

    # HTTP steps.
    counts = {'steps': 0, 'identical_across_runs': 0, 'match_fixture': 0}
    lines += ['', '## http.json steps', '', '| step | status | across runs | fixture | faults | events |', '|---|---|---|---|---|---|']
    for idx, step_id in enumerate(s['id'] for s in runs[0]['steps']):
        counts['steps'] += 1
        rs = [r['steps'][idx] for r in runs]
        assert all(s['id'] == step_id for s in rs)
        resp = [s['response'] for s in rs]
        same = len({(x['status'], x['normalized'], json.dumps(x['headers'].get('content-type'))) for x in resp}) == 1
        fx = http[step_id]['response']
        mine = resp[0]
        if 'json' in fx:
            want = copy.deepcopy(fx['json'])
            if isinstance(want, dict) and 'grid_name' in want:
                want['grid_name'] = mine.get('json', {}).get('grid_name')  # N2
            fixture_ok = all(x['status'] == fx['status'] and x.get('json') == want
                             and x['normalized'] == json.dumps(want, ensure_ascii=False) for x in resp)
        else:
            fixture_ok = all(x['status'] == fx['status'] and x['text'] == fx['text'] for x in resp)
        faults = [fault(i, s['key']) for i, s in enumerate(rs)]
        faults_same = len({f[0] for f in faults}) == 1
        impl_ok = all(f[1] == runs[i]['implementation'] for i, f in enumerate(faults))
        evs = [step_events(r, r['steps'][idx], r['noise']) for r in runs]
        events_ok = all(e == expected_events[step_id] for e in evs)
        counts['identical_across_runs'] += same
        counts['match_fixture'] += fixture_ok
        row_ok = same and fixture_ok and faults_same and impl_ok and events_ok
        ok &= row_ok
        if not row_ok:
            problems.append(f'{step_id}: same={same} fixture={fixture_ok} faults={faults} events={evs} '
                            f'bodies={[x["normalized"][:200] for x in resp]}')
        lines.append(f'| {step_id} | {mine["status"]} | {"same" if same else "DIFFERENT"} | '
                     f'{"match" if fixture_ok else "MISMATCH"} | {faults[0][0]}{"" if faults_same else " DIFFERENT"} | '
                     f'{len(evs[0])}{"" if events_ok else " UNEXPECTED"} |')

    # Denied.
    lines += ['', '## denied.json cases', '', '| case | status | across runs | legacy_response | fault | answered by |',
              '|---|---|---|---|---|---|']
    denied_ok = True
    for idx, case_id in enumerate(c['id'] for c in runs[0]['denied']):
        rs = [r['denied'][idx] for r in runs]
        resp = [s['response'] for s in rs]
        same = len({(x['status'], x['normalized']) for x in resp}) == 1
        lr = denied[case_id]['legacy_response']
        legacy_ok = all(x['status'] == lr['status'] and x.get('json') == lr['json'] for x in resp)
        faults = [fault(i, s['key']) for i, s in enumerate(rs)]
        faults_same = len({f[0] for f in faults}) == 1
        row_ok = same and legacy_ok and faults_same
        denied_ok &= row_ok
        if not row_ok:
            problems.append(f'{case_id}: {resp} {faults}')
        lines.append(f'| {case_id} | {resp[0]["status"]} | {"same" if same else "DIFFERENT"} | '
                     f'{"match" if legacy_ok else "MISMATCH"} | {faults[0][0]} | {", ".join(f"{labels[i]}: {f[2]}" for i, f in enumerate(faults))} |')
    effect_ok = all(r['denied_effect']['before'] == r['denied_effect']['after'] for r in runs)
    lines.append(f'\nDenied requests changed no state (state before == after in every run): {effect_ok}')
    denied_ok &= effect_ok
    ok &= denied_ok

    # Unavailable.
    lines += ['', '## unavailable-state (owner killed)', '',
              '| run | killed | status | body | fault | answers after the kill | recovered after | state survived |',
              '|---|---|---|---|---|---|---|---|']
    ee = denied['unavailable-state']['edge_expected']
    unavailable_ok = True
    for i, r in enumerate(runs):
        u = r['unavailable']
        resp = u['response'] or {}
        f = fault(i, u['key'])[0] if u['key'] else None
        others = {k for k, _ in u['statuses_after_kill']} - {'200', '503', '504'}
        good = resp.get('status') == ee['status'] and resp.get('json') == ee['json'] and f == ee['fault'] \
            and u['state_survived'] and not others
        unavailable_ok &= good
        lines.append(f'| {r["label"]} | {u["killed"]} pid {u["pid"]} → {u["new_pid"]} | {resp.get("status")} | '
                     f'`{resp.get("normalized")}` | {f} | {dict(u["statuses_after_kill"])} | {u["recovered_after_s"]} s | '
                     f'{u["state_survived"]} |')
    ok &= unavailable_ok

    # Events.
    lines += ['', '## Events', '']
    for r in runs:
        bus = [a for a in r['audit'] if a.get('message') == 'grid core-bus event']
        types = {}
        for e in r['events']:
            types[e['type']] = types.get(e['type'], 0) + 1
        attributed = sum(len(step_events(r, s, r['noise'])) for s in r['steps'])
        lines.append(f'- {r["label"]}: event WebSocket {len(r["events"])} messages {types} (idle-window types {r["noise"]}), '
                     f'attributed to grid steps: {attributed}; grid events on the core bus: {len(bus)}'
                     f'{"; websocket error " + r["events_error"] if r["events_error"] else ""}')
        ok &= not bus and not r['events_error']

    # Probes.
    lines += ['', '## Probes outside the fixtures', '', '| probe | ' + ' | '.join(labels) + ' | verdict |',
              '|---|' + '---|' * len(labels) + '---|']
    probe_ids = [p['id'] for p in runs[0]['probes']]
    for idx, pid_ in enumerate(probe_ids):
        resp = [r['probes'][idx]['response'] for r in runs]
        cells = []
        for x in resp:
            extra = f' ACAO={x["headers"]["access-control-allow-origin"]}' if x.get('headers', {}).get('access-control-allow-origin') else ''
            cells.append(f'{x["status"]} `{x["normalized"][:90]}`{extra}')
        same = len({(x['status'], x['normalized'], json.dumps(x.get('headers', {}))) for x in resp}) == 1
        if same:
            verdict = 'same'
        elif pid_ in EXPECTED_PROBE_DIFFS:
            verdict = f'differs: {EXPECTED_PROBE_DIFFS[pid_][0]}'
        else:
            verdict = 'UNCLASSIFIED DIFFERENCE'
            ok = False
            problems.append(f'probe {pid_}: {cells}')
        lines.append(f'| {pid_} | ' + ' | '.join(c.replace('|', '\\|') for c in cells) + f' | {verdict} |')

    # Audit: one implementation per request.
    lines += ['', '## Audit', '']
    for i, r in enumerate(runs):
        reqs = [a for a in r['audit'] if a.get('message') == 'grid request']
        keys = [a.get('request_id') for a in reqs if a.get('request_id')]
        dup = len(keys) - len(set(keys))
        impls = {}
        for a in reqs:
            impls[a.get('implementation')] = impls.get(a.get('implementation'), 0) + 1
        lines.append(f'- {r["label"]}: {len(reqs)} grid requests audited, by implementation {impls}, '
                     f'request IDs seen twice: {dup}')
        ok &= dup == 0

    lines += ['', f'Counts: {counts}', f'Denied cases: {len(runs[0]["denied"])}, all pass: {denied_ok}',
              f'Unavailable: {unavailable_ok}']
    if problems:
        lines += ['', '## Problems', ''] + [f'- {p}' for p in problems]
    lines += ['', f'P1 COMPARISON {"PASS" if ok else "FAIL"}']
    text = '\n'.join(lines)
    print(text)
    if args.report:
        Path(args.report).write_text(text + '\n')
    return 0 if ok else 1


# ── Rollback rehearsal ─────────────────────────────────────────────────────

def worker_processes():
    """Grid owner processes alive now (this PID namespace)."""
    found = []
    for p in Path('/proc').iterdir():
        if not p.name.isdigit():
            continue
        try:
            cmd = (p / 'cmdline').read_bytes().replace(b'\0', b' ').decode(errors='replace')
            st = (p / 'stat').read_text().split(') ', 1)[1].split()[0]
        except OSError:
            continue
        if st == 'Z':
            continue
        if 'ozma_grid_capability.py' in cmd and 'python' in cmd:
            found.append(('python', int(p.name)))
        elif 'ozma-grid-capability' in cmd.split(' ')[0]:
            found.append(('rust', int(p.name)))
    return found


def rollback(args):
    d = Driver(args.base, 'rb', args.password)
    d.wait_ready('/health', principal=None)
    d.login()
    d.wait_ready()
    stub('/reset', 'POST')
    _, r = d.request('write', 'POST', f'{G}/desks', None, {'id': 'desk-a', 'host': '192.0.2.10', 'port': 7380})
    assert r.status_code == 200, r.text
    results = []
    lock = threading.Lock()
    stop = threading.Event()

    def writer(w):
        c = httpx.Client(timeout=60)
        i = 0
        while not stop.is_set():
            i += 1
            mark = f'w{w}-{i}'
            t0 = time.time()
            try:
                key, resp = d.request('write', 'POST', f'{G}/claims', None, {'mark_id': mark, 'desk_id': 'desk-a'}, client=c)
                status, body = resp.status_code, resp.text
            except httpx.HTTPError as error:
                key, status, body = None, 'error', repr(error)
            with lock:
                results.append({'kind': 'write', 'mark': mark, 'key': key, 'status': status, 'body': body[:200],
                                't0': t0, 't1': time.time()})
            time.sleep(0.01)

    def reader(n):
        c = httpx.Client(timeout=60)
        while not stop.is_set():
            t0 = time.time()
            try:
                key, resp = d.request('read', 'GET', f'{G}/state', client=c)
                status, body = resp.status_code, resp.text if resp.status_code != 200 else ''
            except httpx.HTTPError as error:
                key, status, body = None, 'error', repr(error)
            with lock:
                results.append({'kind': 'read', 'key': key, 'status': status, 'body': body[:200], 't0': t0, 't1': time.time()})
            time.sleep(0.01)

    samples = []

    def sampler():
        while not stop.is_set():
            samples.append({'t': time.time(), 'processes': worker_processes(),
                            'live_records': [(r['capability'], r['generation'], r['state'], r.get('pid'))
                                             for r in workload_records(args.state)
                                             if r['capability'] == 'grid' and r['state'] not in ('stopped', 'exited', 'start_failed')]})
            time.sleep(0.05)

    threads = [threading.Thread(target=writer, args=(w,), daemon=True) for w in range(4)]
    threads += [threading.Thread(target=reader, args=(n,), daemon=True) for n in range(4)]
    threads.append(threading.Thread(target=sampler, daemon=True))
    for t in threads:
        t.start()
    cfg = json.loads(Path(args.config).read_text())
    switches = []
    time.sleep(3)
    for target in args.sequence.split(','):
        cfg['grid']['implementation'] = target
        Path(args.config).write_text(json.dumps(cfg, indent=1))
        t0 = time.time()
        os.kill(args.pid, signal.SIGHUP)
        # Applied when the journal shows the target serving.
        deadline = time.time() + 300
        while time.time() < deadline:
            entries = [json.loads(l) for l in Path(args.state, 'grid', 'owners.jsonl').read_text().splitlines()]
            if entries and entries[-1]['step'] == 'serving' and entries[-1].get('implementation') == target \
                    and entries[-1]['unix_ms'] / 1000 >= t0:
                break
            time.sleep(0.05)
        else:
            raise SystemExit(f'switch to {target} not applied')
        switches.append({'to': target, 'sighup': t0, 'serving': time.time()})
        time.sleep(4)
    stop.set()
    for t in threads:
        t.join(70)
    _, final = d.request('admin', 'GET', f'{G}/state')
    held = {c['mark_id'] for c in final.json()['claims']}
    journal = [json.loads(l) for l in Path(args.state, 'grid', 'owners.jsonl').read_text().splitlines()]
    audit = by_key({'audit': audit_lines(args.log)})
    out = {'switches': switches, 'results': results, 'samples': samples, 'journal': journal,
           'final_claims': sorted(held), 'workloads': workload_records(args.state),
           'audit': {k: v for k, v in audit.items() if k and k.startswith('p1-rb-')}}
    Path(args.out).write_text(json.dumps(out, indent=1))

    # Verdict.
    lines = ['# P1 rollback rehearsal', '']
    ok = True
    by_status = {}
    for r in results:
        by_status[(r['kind'], r['status'])] = by_status.get((r['kind'], r['status']), 0) + 1
    lines.append(f'- requests: {len(results)} ({", ".join(f"{k[0]} {k[1]}: {v}" for k, v in sorted(by_status.items(), key=str))})')
    bad = [r for r in results if r['status'] not in (200, 503, 504)]
    ok &= not bad
    lines.append(f'- answers other than 200, 503 (gate) and 504 (uncertain): {len(bad)} {bad[:3]}')
    wrong503 = [r for r in results if r['status'] == 503 and json.loads(r['body'] or '{}') != {'detail': 'unavailable'}]
    ok &= not wrong503
    lines.append(f'- 503 answers whose body is not the A4 `unavailable`: {len(wrong503)} {wrong503[:3]}')
    committed = [r for r in results if r['kind'] == 'write' and r['status'] == 200]
    lost = [r['mark'] for r in committed if r['mark'] not in held]
    uncertain = [r for r in results if r['kind'] == 'write' and r['status'] == 504]
    ok &= not lost
    lines.append(f'- committed claims: {len(committed)}, missing from the final state: {len(lost)} {lost[:5]}')
    lines.append(f'- uncertain writes: {len(uncertain)}, of which in the final state: '
                 f'{sum(1 for r in uncertain if r["mark"] in held)}')
    phantom = held - {r['mark'] for r in results if r['kind'] == 'write' and r['status'] in (200, 504)} - {'desk-a'}
    ok &= not phantom
    lines.append(f'- claims in the final state that no committed or uncertain request made: {len(phantom)}')
    impls = {}
    unaudited = 0
    for r in results:
        a = out['audit'].get(r['key'])
        if a is None:
            unaudited += r['status'] != 'error'
            continue
        k = (a['implementation'], a['answered_by'])
        impls[k] = impls.get(k, 0) + 1
    all_audit = [a for a in audit_lines(args.log) if a.get('message') == 'grid request' and
                 a.get('request_id', '').startswith('p1-rb-')]
    dup = len(all_audit) - len({a['request_id'] for a in all_audit})
    lines.append(f'- answered by (implementation, who): {impls}; requests without an audit line: {unaudited}; '
                 f'request IDs with more than one audit line: {dup}')
    ok &= unaudited == 0 and dup == 0
    multi = [s for s in samples if len(s['processes']) > 1]
    lines.append(f'- process samples: {len(samples)} every 50 ms; samples with more than one grid worker process alive: '
                 f'{len(multi)} {multi[:2]}')
    ok &= not multi
    jmax = max(len(e['owners']['live']) for e in journal)
    lines.append(f'- journal entries: {len(journal)}; most live owners in any entry: {jmax}')
    ok &= jmax <= 1
    lines += ['', '| switch | in flight at gate close → after drain | unavailable window | journal steps |', '|---|---|---|---|']
    for s in switches:
        steps = [e for e in journal if s['sighup'] * 1000 <= e['unix_ms'] <= s['serving'] * 1000 + 50]
        win = [r for r in results if r['status'] == 503 and s['sighup'] - 1 <= r['t0'] <= s['serving'] + 1]
        span = (max(r['t1'] for r in win) - min(r['t0'] for r in win)) if win else 0
        closed = next((e for e in steps if e['step'] == 'gate-closed'), {}).get('owners', {}).get('inflight')
        left = next((e for e in steps if e['step'] == 'drained'), {}).get('in_flight_left')
        lines.append(f'| → {s["to"]} | {closed} → {left} | {len(win)} answers 503 over {span:.2f} s | '
                     + '; '.join(f'{e["step"]}: live {e["owners"]["live"]}, gate {e["owners"]["gate"]}, '
                                 f'worker {(e["owners"]["worker"] or {}).get("state")}/{(e["owners"]["worker"] or {}).get("generation")}, '
                                 f'legacy {e["owners"]["legacy_grid_active"]}' for e in steps) + ' |')
    lines += ['', f'ROLLBACK {"PASS" if ok else "FAIL"}']
    text = '\n'.join(lines)
    print(text)
    Path(args.out).with_suffix('.md').write_text(text + '\n')
    return 0 if ok else 1


def main():
    p = argparse.ArgumentParser()
    sub = p.add_subparsers(dest='cmd', required=True)
    s = sub.add_parser('series')
    for a in ('--base', '--state', '--log', '--label', '--out', '--implementation'):
        s.add_argument(a, required=True)
    s.add_argument('--password', required=True)
    c = sub.add_parser('compare')
    c.add_argument('--runs', nargs='+', required=True)
    c.add_argument('--report')
    r = sub.add_parser('rollback')
    for a in ('--base', '--state', '--log', '--config', '--out', '--password'):
        r.add_argument(a, required=True)
    r.add_argument('--pid', type=int, required=True)
    r.add_argument('--sequence', default='python,legacy')
    args = p.parse_args()
    if args.cmd == 'series':
        run_series(args)
        return 0
    if args.cmd == 'compare':
        return compare(args)
    return rollback(args)


if __name__ == '__main__':
    sys.exit(main())
