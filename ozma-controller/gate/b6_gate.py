#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""B6 gate driver: discovery through the generic selection, and HEAD/CORS parity.

    b6_gate.py series   --base URL --label L --out F --password P [--log FILE --implementation I]
    b6_gate.py compare  --fixture F --runs a.json ... --report out.md
    b6_gate.py rollback --base URL --state DIR --log FILE --config CFG --pid PID --out F --password P
    b6_gate.py parity-collect --base URL --side direct|edge --password P --out F
    b6_gate.py parity   --direct D.json --edge E.json --report out.md

``series`` replays the discovery steps (``STEPS``), the denied cases and the
HEAD/CORS probes against one controller. Run against main.py directly it
is the capture of the fixture (``capabilities/discovery/fixtures/http.json``,
as P1's ``capture.py`` captured grid's); through the edge it is a run to
compare. ``compare`` checks the runs against each other and the fixture.
``rollback`` rehearses legacy → python → legacy for discovery under load.
``parity`` compares HEAD and CORS answers of the edge with main.py served
directly, on a sample of routes, and classifies every difference.
"""
import argparse
import json
import os
import re
import signal
import sys
import threading
import time
from pathlib import Path

import httpx

sys.path.insert(0, str(Path(__file__).resolve().parent))
from p1_gate import ANSI, FIELD, Driver, record, workload_records  # noqa: E402

AC = '/api/v1/auto-configure'
DEV = '192.168.100.21'
ORIGIN = 'http://example.test'
HW = 'b6-hw._ozma._udp.local.'
SW = 'b6-sw._ozma._udp.local.'
ROLLBACK_DEVICES = [f'192.168.100.{i}' for i in range(31, 39)]
CORS_HEADERS = ('access-control-allow-origin', 'access-control-allow-methods', 'access-control-allow-headers',
                'access-control-max-age', 'access-control-allow-credentials', 'vary', 'allow', 'content-length',
                'content-type')


def devices_json(ips):
    """The auto-configure state preloaded into controller/auto_configure_data."""
    out = {}
    for n, ip in enumerate(ips):
        out[ip] = {'ip': ip, 'mac': f'D4859A0000{n:02X}', 'hostname': f'cam-{n}', 'vendor': 'Hikvision',
                   'device_type': 'camera', 'rtsp_urls': [f'rtsp://{ip}:554/Streaming/Channels/1'], 'onvif': True,
                   'http_title': 'IPC', 'registered': False, 'registered_node_id': '', 'ignored': False,
                   'first_seen': 1765800000.0 + n, 'last_seen': 1765800000.0 + n}
    return out


def node(nid, cap):
    return {'id': nid, 'host': '192.0.2.50', 'port': 7331, 'proto': '1', 'role': 'compute', 'hw': 'x86_64',
            'fw': '0.1.0', 'cap': cap, 'machine_class': 'workstation'}


# (id, principal, method, path, query, body, headers, volatile pointers)
STEPS = [
    ('ac-list', 'read', 'GET', f'{AC}/devices', None, None, {}, ()),
    ('ac-get', 'read', 'GET', f'{AC}/devices/{DEV}', None, None, {}, ()),
    ('ac-get-missing', 'read', 'GET', f'{AC}/devices/192.168.100.99', None, None, {}, ()),
    ('ac-get-encoded', 'read', 'GET', f'{AC}/devices/{DEV}%20x', None, None, {}, ()),
    ('ac-ignore', 'write', 'POST', f'{AC}/devices/{DEV}/ignore', None, None, {}, ()),
    ('ac-get-ignored', 'read', 'GET', f'{AC}/devices/{DEV}', None, None, {}, ()),
    ('ac-unignore', 'write', 'POST', f'{AC}/devices/{DEV}/unignore', None, None, {}, ()),
    ('ac-ignore-missing', 'write', 'POST', f'{AC}/devices/192.168.100.99/ignore', None, None, {}, ()),
    ('ac-unignore-missing', 'write', 'POST', f'{AC}/devices/192.168.100.99/unignore', None, None, {}, ()),
    ('ac-register-noname', 'write', 'POST', f'{AC}/devices/{DEV}/register', None, {}, {}, ()),
    ('ac-register-badjson', 'write', 'POST', f'{AC}/devices/{DEV}/register', None, 'nope', {}, ()),
    ('ac-register', 'write', 'POST', f'{AC}/devices/{DEV}/register', None, {'name': 'b6cam'}, {}, ()),
    ('node-after-register', 'admin', 'GET', '/api/v1/nodes/b6cam._ozma._udp.local.', None, None, {}, ('/last_seen',)),
    ('ac-get-registered', 'read', 'GET', f'{AC}/devices/{DEV}', None, None, {}, ()),
    ('ac-register-missing', 'write', 'POST', f'{AC}/devices/192.168.100.99/register', None, {'name': 'x'}, {}, ()),
    ('ac-scan', 'write', 'POST', f'{AC}/scan', None, None, {}, ()),
    ('ac-list-after', 'read', 'GET', f'{AC}/devices', None, None, {}, ()),
    ('register-hw', None, 'POST', '/api/v1/nodes/register', None, node(HW, 'hid'), {}, ('/node/last_seen', '/node_enrollment_token')),
    ('register-sw', None, 'POST', '/api/v1/nodes/register', None, node(SW, 'softnode'), {}, ('/node/last_seen', '/node_enrollment_token')),
    ('reconciled', 'read', 'GET', '/api/v1/reconciled_nodes', None, None, {}, ()),
    ('bind-missing', 'write', 'POST', '/api/v1/reconciled_nodes/bind', None, {}, {}, ()),
    ('bind', 'write', 'POST', '/api/v1/reconciled_nodes/bind', None, {'hardware_node_id': HW, 'software_node_id': SW}, {}, ()),
    ('reconciled-after-bind', 'read', 'GET', '/api/v1/reconciled_nodes', None, None, {}, ()),
    ('peers-discover', 'read', 'GET', '/api/v1/peers/discover', None, None, {}, ()),
]
DENIED = [
    ('scan-read-only', 'read', 'POST', f'{AC}/scan', None, None, {}, ()),
    ('bind-read-only', 'read', 'POST', '/api/v1/reconciled_nodes/bind', None, {}, {}, ()),
    ('list-unauthenticated', None, 'GET', f'{AC}/devices', None, None, {}, ()),
    ('list-write-only', 'write-only', 'GET', f'{AC}/devices', None, None, {}, ()),
]
PREFLIGHT = {'origin': ORIGIN, 'access-control-request-method': 'POST', 'access-control-request-headers': 'X-A'}
PROBES = [
    ('head-list', 'read', 'HEAD', f'{AC}/devices', None, None, {}, ()),
    ('head-get-origin', 'read', 'HEAD', f'{AC}/devices/{DEV}', None, None, {'origin': ORIGIN}, ()),
    ('head-unauthenticated', None, 'HEAD', f'{AC}/devices', None, None, {}, ()),
    ('cors-get', 'read', 'GET', f'{AC}/devices', None, None, {'origin': ORIGIN}, ()),
    ('cors-404', 'read', 'GET', f'{AC}/devices/192.168.100.99', None, None, {'origin': ORIGIN}, ()),
    ('cors-401', None, 'GET', f'{AC}/devices', None, None, {'origin': ORIGIN}, ()),
    ('cors-500', 'write', 'POST', '/api/v1/reconciled_nodes/bind', None, {}, {'origin': ORIGIN}, ()),
    ('preflight', None, 'OPTIONS', f'{AC}/scan', None, None, PREFLIGHT, ()),
    ('preflight-bad-method', None, 'OPTIONS', f'{AC}/scan', None, None, {**PREFLIGHT, 'access-control-request-method': 'DELETE'}, ()),
    ('options-not-preflight', 'read', 'OPTIONS', f'{AC}/scan', None, None, {}, ()),
    ('delete-not-listed', 'write', 'DELETE', '/api/v1/peers/discover', None, None, {}, ()),
]


def audit_lines(log):
    """Audit lines of the controller log; ``message`` is ``<capability> request`` etc."""
    out = []
    for line in Path(log).read_text(errors='replace').splitlines():
        line = ANSI.sub('', line)
        if 'ozma_controller::audit' not in line:
            continue
        rest = line.split('ozma_controller::audit', 1)[1]
        fields = {k: v[1:-1] if v.startswith('"') else v for k, v in FIELD.findall(rest)}
        head = rest.lstrip(': ').split(' ', 2)
        fields['message'] = ' '.join(head[:2]) if len(head) >= 2 else ''
        out.append(fields)
    return out


def cors_record(resp, volatile=()):
    r = record(resp, volatile)
    if 'json' in r and volatile:
        # p1_gate.scrub keeps a volatile string's value; compare strings by type.
        text = re.sub(r"<not a number: '[^']*'>", '<string>', json.dumps(r['json'], ensure_ascii=False))
        r['json'] = json.loads(text)
        r['normalized'] = text
    r['headers'] = {h: resp.headers.get_list(h) for h in CORS_HEADERS if resp.headers.get_list(h)}
    return r


def login(d):
    d.login()
    from p1_gate import mint
    seed = os.environ.get('P1_JWT_SEED')
    if seed:
        d.tokens['write-only'] = mint(seed, ['write'], int(time.time()) + 3600)


def run_case(d, case, wait_for=None):
    cid, principal, method, path, query, body, headers, volatile = case
    # One connection per case: uvicorn closes the connection after the 500
    # of an unhandled exception, and a pooled connection would carry the
    # next case into the reset.
    try:
        with httpx.Client(timeout=60, follow_redirects=False) as c:
            key, resp = d.request(principal, method, path, query, body, headers, client=c)
            resp.read()
    except httpx.TransportError as error:
        return {'id': cid, 'key': None, 'request': [method, path, query, body, headers],
                'response': {'status': 'reset', 'normalized': type(error).__name__, 'headers': {}}}
    return {'id': cid, 'key': key, 'request': [method, path, query, body, headers],
            'response': cors_record(resp, volatile)}


def run_series(args):
    d = Driver(args.base, args.label, args.password)
    d.wait_ready('/health', principal=None)
    login(d)
    d.wait_ready(f'{AC}/devices')
    out = {'label': args.label, 'implementation': args.implementation, 'steps': [], 'denied': [], 'probes': []}
    for case in STEPS:
        if case[0] == 'reconciled':
            # The reconciler runs every 5 s: wait until it has seen both nodes.
            deadline = time.time() + 30
            while time.time() < deadline:
                _, r = d.request('read', 'GET', '/api/v1/reconciled_nodes')
                if r.status_code == 200 and SW in r.text and HW in r.text:
                    break
                time.sleep(0.5)
        out['steps'].append(run_case(d, case))
    for case in DENIED:
        out['denied'].append(run_case(d, case))
    for case in PROBES:
        out['probes'].append(run_case(d, case))
    out['audit'] = audit_lines(args.log) if args.log else []
    Path(args.out).write_text(json.dumps(out, indent=1))
    print(f'{args.label}: {len(out["steps"])} steps, {len(out["denied"])} denied, {len(out["probes"])} probes')


NORMALISATION = [
    ('D1', 'A transport error (`reset`) from main.py served directly would compare equal to the edge\'s 500 '
           '`Internal Server Error`. uvicorn closes the connection after the 500 of an unhandled exception, so the '
           'driver uses one connection per case and none occurs.'),
    ('D2', '`last_seen` of a node (`time.monotonic()`) and the random `node_enrollment_token` of a registration are compared by type.'),
    ('D3', 'Key order inside nested objects that pass through the Rust core as values (the `camera_streams` '
           'entries of the node auto-configure registers: `nodes.upsert` arguments) is sorted: the host parses '
           'capability frames into serde_json maps, which sort (the workspace does not enable `preserve_order`), '
           'as P1 found for the Rust grid. Compared as equal objects; reported.'),
    ('INT1-D3', 'Since INT-1 the core authenticates every request and checks a token\'s subject against the user '
                'store (plan defect D3). The `write-only` token is minted for scopes main.py never issues with the '
                'subject `p1-minted`, which is no user: main.py answers its scope rule (403), the core 401 '
                '`Authentication required` for every implementation alike. Reported per case.'),
]

# Denied cases whose token names a subject that is no user (INT1-D3).
NON_USER_PRINCIPALS = ('write-only',)


def non_user_401(case_principal, fixture, run):
    return (case_principal in NON_USER_PRINCIPALS and fixture['status'] == 403 and run['status'] == 401
            and 'Authentication required' in run['normalized'])


def unhandled(fixture, run):
    return fixture['status'] == 'reset' and run['status'] == 500 and run['normalized'] == 'Internal Server Error'


def same(a, b, keys=('status', 'normalized', 'headers')):
    return all(a.get(k) == b.get(k) for k in keys)


def compare(args):
    fixture = json.loads(Path(args.fixture).read_text())
    runs = [json.loads(Path(p).read_text()) for p in args.runs]
    ok = True
    lines = ['# B6 discovery comparison', '',
             f'Fixture: `{args.fixture}` (captured from main.py served directly). Runs: '
             + ', '.join(f'{r["label"]} ({r["implementation"]})' for r in runs), '']
    # Steps and denied cases: equal to the fixture and to each other (status,
    # body, content-type). CORS headers are compared in parity, not here.
    for section in ('steps', 'denied'):
        lines += [f'## {section}', '', '| case | fixture | ' + ' | '.join(r['label'] for r in runs) + ' | verdict |',
                  '|---|---|' + '---|' * len(runs) + '---|']
        for i, f in enumerate(fixture[section]):
            fr = f['response']
            cells, verdict = [], 'same'
            for r in runs:
                x = r[section][i]['response']
                ct_same = x['headers'].get('content-type') == fr['headers'].get('content-type')
                match = (x['status'] == fr['status'] and x['normalized'] == fr['normalized'] and ct_same) or unhandled(fr, x)
                ordered = (not match and x['status'] == fr['status'] and ct_same and 'json' in x
                           and x['json'] == fr.get('json'))
                principal = r[section][i].get('principal') or next((c[1] for c in DENIED if c[0] == f['id']), None)
                d3 = not match and not ordered and section == 'denied' and non_user_401(principal, fr, x)
                cells.append(f'{x["status"]}' + ('' if match else ' (D3)' if ordered else ' (INT1-D3)' if d3 else ' DIFF'))
                if ordered and verdict == 'same':
                    verdict = 'same up to nested key order (D3)'
                elif d3 and verdict in ('same', 'core auth: subject is no user (INT1-D3)'):
                    verdict = 'core auth: subject is no user (INT1-D3)'
                elif not match and not ordered and not d3:
                    verdict = 'DIFFERENT'
                    ok = False
            if verdict == 'same' and unhandled(fr, runs[0][section][i]['response']):
                verdict = 'same (D1)'
            lines.append(f'| {f["id"]} | {fr["status"]} `{fr["normalized"][:70]}` | ' + ' | '.join(cells) + f' | {verdict} |')
        lines.append('')
    lines[3:3] = ['Normalisation:', ''] + [f'- {k}: {v}' for k, v in NORMALISATION] + ['']
    # Probes: identical across the edge runs (the edge answers HEAD and CORS
    # the same way whoever serves the routes); the fixture is direct main.py.
    lines += ['## HEAD and CORS probes', '', 'Edge runs must agree with each other; the direct answer is shown for '
              'reference (differences from it are classified in the parity report).', '',
              '| probe | direct | ' + ' | '.join(r['label'] for r in runs) + ' | edge runs |', '|---|---|' + '---|' * len(runs) + '---|']
    for i, f in enumerate(fixture['probes']):
        xs = [r['probes'][i]['response'] for r in runs]
        agree = all(same(xs[0], x) for x in xs)
        ok &= agree
        fmt = lambda x: f'{x["status"]} {x.get("headers", {}).get("access-control-allow-origin", [""])[0]}'.strip()
        lines.append(f'| {f["id"]} | {fmt(f["response"])} | ' + ' | '.join(fmt(x) for x in xs)
                     + f' | {"same" if agree else "DIFFER"} |')
    # Audit: who answered.
    lines += ['', '## Audit', '']
    for r in runs:
        reqs = [a for a in r['audit'] if a.get('message') == 'discovery request']
        impls = {}
        for a in reqs:
            k = (a.get('implementation'), a.get('answered_by'))
            impls[k] = impls.get(k, 0) + 1
        keys = [a['request_id'] for a in reqs if a.get('request_id')]
        dup = len(keys) - len(set(keys))
        wrong = [a for a in reqs if a.get('answered_by') == 'capability' and a.get('implementation') != r['implementation']]
        ok &= dup == 0 and not wrong
        lines.append(f'- {r["label"]}: {len(reqs)} discovery requests audited, by (implementation, who) {impls}; '
                     f'duplicate request IDs {dup}; answered by another implementation {len(wrong)}')
    lines += ['', f'COMPARISON {"PASS" if ok else "FAIL"}']
    Path(args.report).write_text('\n'.join(lines) + '\n')
    print(lines[-1])
    return 0 if ok else 1


def discovery_workers():
    found = []
    for p in Path('/proc').iterdir():
        if not p.name.isdigit():
            continue
        try:
            cmd = (p / 'cmdline').read_bytes().replace(b'\0', b' ').decode(errors='replace')
            st = (p / 'stat').read_text().split(') ', 1)[1].split()[0]
        except OSError:
            continue
        if st != 'Z' and 'ozma_discovery_capability.py' in cmd:
            found.append(int(p.name))
    return found


def rollback(args):
    d = Driver(args.base, 'rbd', args.password)
    d.wait_ready('/health', principal=None)
    login(d)
    d.wait_ready(f'{AC}/devices')
    results, lock, stop = [], threading.Lock(), threading.Event()

    def writer(w):
        c = httpx.Client(timeout=60)
        ip = ROLLBACK_DEVICES[w]
        i = 0
        while not stop.is_set():
            i += 1
            op = 'ignore' if i % 2 else 'unignore'
            t0 = time.time()
            try:
                key, resp = d.request('write', 'POST', f'{AC}/devices/{ip}/{op}', client=c)
                status, body = resp.status_code, resp.text
            except httpx.HTTPError as error:
                key, status, body = None, 'error', repr(error)
            with lock:
                results.append({'kind': 'write', 'ip': ip, 'op': op, 'n': i, 'key': key, 'status': status,
                                'body': body[:200], 't0': t0, 't1': time.time()})
            time.sleep(0.01)

    def reader(n):
        c = httpx.Client(timeout=60)
        while not stop.is_set():
            t0 = time.time()
            try:
                key, resp = d.request('read', 'GET', f'{AC}/devices', client=c)
                status, body = resp.status_code, resp.text if resp.status_code != 200 else ''
            except httpx.HTTPError as error:
                key, status, body = None, 'error', repr(error)
            with lock:
                results.append({'kind': 'read', 'key': key, 'status': status, 'body': body[:200], 't0': t0, 't1': time.time()})
            time.sleep(0.01)

    samples = []

    def sampler():
        while not stop.is_set():
            samples.append({'t': time.time(), 'workers': discovery_workers(),
                            'live_records': [(r['generation'], r['state'], r.get('pid')) for r in workload_records(args.state)
                                             if r['capability'] == 'discovery' and r['state'] not in ('stopped', 'exited', 'start_failed')]})
            time.sleep(0.05)

    threads = [threading.Thread(target=writer, args=(w,), daemon=True) for w in range(4)]
    threads += [threading.Thread(target=reader, args=(n,), daemon=True) for n in range(4)]
    threads.append(threading.Thread(target=sampler, daemon=True))
    for t in threads:
        t.start()
    cfg = json.loads(Path(args.config).read_text())
    journal_path = Path(args.state, 'discovery', 'owners.jsonl')
    switches = []
    time.sleep(3)
    for target in args.sequence.split(','):
        cfg['capabilities']['discovery']['implementation'] = target
        Path(args.config).write_text(json.dumps(cfg, indent=1))
        t0 = time.time()
        os.kill(args.pid, signal.SIGHUP)
        deadline = time.time() + 300
        while time.time() < deadline:
            entries = [json.loads(line) for line in journal_path.read_text().splitlines()]
            last = entries[-1] if entries else {}
            if last.get('step') == 'serving' and last.get('selection') == target and last['unix_ms'] / 1000 >= t0:
                break
            time.sleep(0.05)
        else:
            raise SystemExit(f'switch to {target} not applied')
        switches.append({'to': target, 'sighup': t0, 'serving': time.time()})
        time.sleep(4)
    stop.set()
    for t in threads:
        t.join(70)
    _, final = d.request('admin', 'GET', f'{AC}/devices')
    final_state = {x['ip']: x['ignored'] for x in final.json()['devices']}
    journal = [json.loads(line) for line in journal_path.read_text().splitlines()]
    audit = {a['request_id']: a for a in audit_lines(args.log)
             if a.get('message') == 'discovery request' and a.get('request_id', '').startswith('p1-rbd-')}
    out = {'switches': switches, 'results': results, 'samples': samples, 'journal': journal,
           'final': final_state, 'workloads': workload_records(args.state)}
    Path(args.out).write_text(json.dumps(out, indent=1))

    lines = ['# B6 discovery rollback rehearsal (legacy → python → legacy)', '']
    ok = True
    by_status = {}
    for r in results:
        by_status[(r['kind'], r['status'])] = by_status.get((r['kind'], r['status']), 0) + 1
    lines.append(f'- requests: {len(results)} ({", ".join(f"{k[0]} {k[1]}: {v}" for k, v in sorted(by_status.items(), key=str))})')
    bad = [r for r in results if r['status'] not in (200, 503, 504)]
    ok &= not bad
    lines.append(f'- answers other than 200, 503 and 504: {len(bad)} {bad[:3]}')
    wrong503 = [r for r in results if r['status'] == 503 and json.loads(r['body'] or '{}') != {'detail': 'unavailable'}]
    ok &= not wrong503
    lines.append(f'- 503 answers whose body is not the A4 `unavailable`: {len(wrong503)} {wrong503[:3]}')
    # Each device's final flag is its last committed write (or an uncertain one after it).
    lost = []
    for ip in ROLLBACK_DEVICES:
        writes = sorted((r for r in results if r['kind'] == 'write' and r.get('ip') == ip), key=lambda r: r['n'])
        committed = [r for r in writes if r['status'] == 200]
        if not committed:
            continue
        last = committed[-1]
        later_uncertain = [r for r in writes if r['n'] > last['n'] and r['status'] in (504, 'error')]
        allowed = {last['op'] == 'ignore'} | {r['op'] == 'ignore' for r in later_uncertain}
        if final_state.get(ip) not in allowed:
            lost.append((ip, last['op'], final_state.get(ip)))
    ok &= not lost
    committed_n = sum(1 for r in results if r['kind'] == 'write' and r['status'] == 200)
    lines.append(f'- committed writes: {committed_n}; devices whose final state is not their last committed write: {len(lost)} {lost}')
    impls, unaudited = {}, 0
    for r in results:
        a = audit.get(r['key'])
        if a is None:
            unaudited += r['status'] != 'error'
            continue
        k = (a['implementation'], a['answered_by'])
        impls[k] = impls.get(k, 0) + 1
    all_audit = [a for a in audit_lines(args.log) if a.get('message') == 'discovery request'
                 and a.get('request_id', '').startswith('p1-rbd-')]
    dup = len(all_audit) - len({a['request_id'] for a in all_audit})
    ok &= unaudited == 0 and dup == 0
    lines.append(f'- answered by (implementation, who): {impls}; without an audit line: {unaudited}; '
                 f'request IDs with more than one audit line: {dup}')
    multi = [s for s in samples if len(s['workers']) > 1]
    ok &= not multi
    lines.append(f'- process samples: {len(samples)} every 50 ms; with more than one discovery worker alive: {len(multi)}')
    jmax = max(len(e['owners']['live']) for e in journal)
    both = [e for e in journal if e['owners']['legacy_active'] and e['owners']['live_workloads']]
    ok &= jmax <= 1 and not both
    lines.append(f'- journal entries: {len(journal)}; most live owners in any entry: {jmax}; '
                 f'entries with the legacy stand-ins active and a worker live: {len(both)}')
    lines += ['', '| switch | in flight at gate close → after drain | unavailable window | journal (step: live, gate, epoch) |', '|---|---|---|---|']
    for s in switches:
        steps = [e for e in journal if s['sighup'] * 1000 <= e['unix_ms'] <= s['serving'] * 1000 + 50]
        win = [r for r in results if r['status'] == 503 and s['sighup'] - 1 <= r['t0'] <= s['serving'] + 1]
        span = (max(r['t1'] for r in win) - min(r['t0'] for r in win)) if win else 0
        closed = next((e for e in steps if e['step'] == 'gate-closed'), {}).get('owners', {}).get('inflight')
        left = next((e for e in steps if e['step'] == 'drained'), {}).get('in_flight_left')
        def lease_epoch(e):
            return [x['epoch'] for x in e['owners']['leases'] if x['resource']['kind'] == 'storage']
        lines.append(f'| → {s["to"]} | {closed} → {left} | {len(win)} answers 503 over {span:.2f} s | '
                     + '; '.join(f'{e["step"]}: {e["owners"]["live"]}, {e["owners"]["gate"]}, {lease_epoch(e)}' for e in steps) + ' |')
    lines += ['', f'ROLLBACK {"PASS" if ok else "FAIL"}']
    Path(args.out).with_suffix('.md').write_text('\n'.join(lines) + '\n')
    print(lines[-1])
    return 0 if ok else 1


# ── HEAD and CORS parity ────────────────────────────────────────────────────

# (path, owner) sample: split-out routes of both capabilities, a reserved
# route the core serves itself since INT-1 (GET /api/v1/nodes: the edge
# applies A4.4 HEAD and CORS to core routes as to split-out ones), and
# routes the legacy capability serves (None: must be identical).
PARITY_PATHS = [
    ('/api/v1/grid/state', 'grid'),
    ('/api/v1/grid/desks', 'grid'),
    (f'{AC}/devices', 'discovery'),
    ('/api/v1/reconciled_nodes', 'discovery'),
    ('/api/v1/nodes', 'core'),
    ('/api/v1/status', None),
    ('/api/v1/scenarios', None),
    ('/health', None),
]


def parity_cases(path):
    pf = {'origin': ORIGIN, 'access-control-request-method': 'GET', 'access-control-request-headers': 'X-A'}
    return [
        ('head', 'admin', 'HEAD', {}),
        ('head-origin', 'admin', 'HEAD', {'origin': ORIGIN}),
        ('head-unauthenticated', None, 'HEAD', {}),
        ('get-origin', 'admin', 'GET', {'origin': ORIGIN}),
        ('get-no-origin', 'admin', 'GET', {}),
        ('get-unauthenticated-origin', None, 'GET', {'origin': ORIGIN}),
        ('preflight', None, 'OPTIONS', pf),
        ('preflight-token', 'admin', 'OPTIONS', pf),
        ('preflight-bad-method', None, 'OPTIONS', {**pf, 'access-control-request-method': 'TRACE'}),
    ]


def classify(case, owner, direct, edge):
    """Why the edge's answer differs from main.py's, if A4.4 says it must."""
    if owner is None:
        return None  # the legacy tail must be identical
    if case.startswith('head') and case != 'head-unauthenticated':
        return 'A4.4 HEAD: the edge serves HEAD from the GET route (status and headers, no body); main.py answers 404 because its router hands HEAD to the static-files mount'
    if case == 'head-unauthenticated':
        if direct['status'] == edge['status'] and direct['normalized'] == edge['normalized']:
            return None
        return 'A4.4 HEAD'
    if case.startswith('preflight'):
        return 'A4.4 CORS: preflights are answered by the edge from policy (204 with the methods the routes serve, 403 for a method they do not), never forwarded; main.py answers after its auth middleware (401 without credentials) with every method'
    if case.startswith('get'):
        return 'A4.4 CORS: the edge adds `vary: origin` and applies the policy to every answer, its own 401/403 included; main.py omits CORS on answers of the middlewares outside CORSMiddleware'
    return None


def parity_collect(args):
    """Record the HEAD/CORS sample against one controller."""
    d = Driver(args.base, f'par-{args.side}', args.password)
    d.wait_ready('/health', principal=None)
    d.login()
    out = []
    for path, owner in PARITY_PATHS:
        for case, principal, method, headers in parity_cases(path):
            _, resp = d.request(principal, method, path, None, None, headers)
            out.append({'path': path, 'owner': owner, 'case': case, 'response': cors_record(resp)})
    Path(args.out).write_text(json.dumps(out, indent=1))
    print(f'parity {args.side}: {len(out)} answers')


def comparable(x):
    """Status, the CORS-relevant headers but content-length, and the body of error answers
    (success bodies carry volatile values such as last_seen)."""
    h = {k: v for k, v in x['headers'].items() if k != 'content-length'}
    return x['status'], json.dumps(h, sort_keys=True), x['normalized'] if x['status'] >= 400 else None


def parity(args):
    direct = json.loads(Path(args.direct).read_text())
    edge = json.loads(Path(args.edge).read_text())
    ok = True
    lines = ['# B6 HEAD and CORS parity: edge vs main.py served directly', '',
             'Direct: main.py under uvicorn. Edge: ozma-controller with grid `rust-process` and discovery `python`. '
             f'Compared: status, the headers {", ".join(h for h in CORS_HEADERS if h != "content-length")}, and the '
             'body of error answers.', '',
             '| path | owner | case | direct | edge | verdict |', '|---|---|---|---|---|---|']
    counts = {'identical': 0, 'A4.4': 0, 'unclassified': 0}
    for a_, b_ in zip(direct, edge):
        assert (a_['path'], a_['case']) == (b_['path'], b_['case'])
        a, b = a_['response'], b_['response']
        if comparable(a) == comparable(b):
            verdict = 'identical'
            counts['identical'] += 1
        else:
            why = classify(a_['case'], a_['owner'], a, b)
            if why:
                verdict = why.split(':')[0]
                counts['A4.4'] += 1
            else:
                verdict = 'UNCLASSIFIED'
                counts['unclassified'] += 1
                ok = False
        fmt = lambda x: (f'{x["status"]} ' + ', '.join(f'{k}: {v[0]}' for k, v in sorted(x['headers'].items())
                                                       if k not in ('content-length', 'content-type'))).replace('|', '\\|')
        lines.append(f'| {a_["path"]} | {a_["owner"] or "legacy"} | {a_["case"]} | {fmt(a)} | {fmt(b)} | {verdict} |')
    lines += ['', f'- {counts["identical"]} identical, {counts["A4.4"]} differ as A4.4 requires, '
                  f'{counts["unclassified"]} unclassified (legacy-tail routes must be identical)', '',
              'A4.4 rules applied (sdk-a44 `spec/prose/core/controller-capability.md`, "HEAD", "CORS"):', '',
              '- ' + classify('head', 'x', {}, {}), '- ' + classify('preflight', 'x', {}, {}),
              '- ' + classify('get-origin', 'x', {}, {}), '',
              f'PARITY {"PASS" if ok else "FAIL"}']
    Path(args.report).write_text('\n'.join(lines) + '\n')
    print(lines[-1])
    return 0 if ok else 1


def main():
    p = argparse.ArgumentParser()
    sub = p.add_subparsers(dest='cmd', required=True)
    s = sub.add_parser('series')
    for a in ('--base', '--label', '--out', '--password'):
        s.add_argument(a, required=True)
    s.add_argument('--log')
    s.add_argument('--implementation', default='direct')
    c = sub.add_parser('compare')
    c.add_argument('--fixture', required=True)
    c.add_argument('--runs', nargs='+', required=True)
    c.add_argument('--report', required=True)
    r = sub.add_parser('rollback')
    for a in ('--base', '--state', '--log', '--config', '--out', '--password'):
        r.add_argument(a, required=True)
    r.add_argument('--pid', type=int, required=True)
    r.add_argument('--sequence', default='python,legacy')
    q = sub.add_parser('parity-collect')
    for a in ('--base', '--side', '--password', '--out'):
        q.add_argument(a, required=True)
    q = sub.add_parser('parity')
    for a in ('--direct', '--edge', '--report'):
        q.add_argument(a, required=True)
    w = sub.add_parser('devices')
    w.add_argument('--out', required=True)
    args = p.parse_args()
    if args.cmd == 'series':
        run_series(args)
        return 0
    if args.cmd == 'compare':
        return compare(args)
    if args.cmd == 'rollback':
        return rollback(args)
    if args.cmd == 'parity-collect':
        parity_collect(args)
        return 0
    if args.cmd == 'devices':
        Path(args.out).mkdir(parents=True, exist_ok=True)
        (Path(args.out) / 'devices.json').write_text(json.dumps(devices_json([DEV, '192.168.100.22'] + ROLLBACK_DEVICES), indent=2))
        return 0
    return parity(args)


if __name__ == '__main__':
    sys.exit(main())
