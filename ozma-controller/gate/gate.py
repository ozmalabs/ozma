#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""B3 gate driver: collect responses from a controller, then compare runs.

    gate.py collect --base http://127.0.0.1:18380 --out run.json [--ownership-map F] [--token-password P]
    gate.py compare --direct-a d1.json --edge e.json --direct-b d3.json [--report out.md]

``collect`` fetches /openapi.json, a sample of routes (up to four
parameter-free GET routes per capability of the A3 ownership map, skipping
streams, scans and other routes with effects), runs node registration and
heartbeat with ozma-node's exact wire (ozma-node/tests/parity/
registration_baseline.json and the reqwest headers registration.rs sends),
opens the event WebSocket, and measures latency for a fixed request mix.

``compare`` checks the edge run against the direct run taken right after
it. A JSON leaf that also differs between the two direct runs is volatile
(timestamps, uptimes) and is not counted as a difference.
"""
import argparse
import asyncio
import hashlib
import json
import statistics
import sys
import time
from pathlib import Path

import aiohttp
import httpx

HERE = Path(__file__).resolve().parent
REPO = HERE.parent.parent
OWNERSHIP_MAP = Path('/applications/data/projects/ozma/docs/controller-migration/ownership-map.json')
REGISTRATION_FIXTURE = REPO / 'ozma-node/tests/parity/registration_baseline.json'

# reqwest 0.12 (registration.rs: Client::post(url).json(&payload)).
NODE_HEADERS = {'content-type': 'application/json', 'accept': '*/*'}

HEADERS_THAT_MATTER = ('content-type', 'location', 'set-cookie', 'cache-control', 'www-authenticate',
                       'content-encoding', 'content-disposition', 'allow', 'access-control-allow-origin',
                       'x-content-type-options', 'content-security-policy', 'x-frame-options')

RISKY = ('stream', 'mjpeg', 'video', 'hls', 'events', 'scan', 'export', 'download', 'backup', 'speedtest',
         'discover', 'snapshot', 'record', '/ws', 'terminal', 'vnc', 'screenshot', 'wake', 'sync', 'logs',
         'probe', 'test', 'refresh', 'poll', 'check', 'update', 'ocr', 'frame', 'capture', 'audio/level',
         'metrics/live', 'wifi', 'bluetooth', 'pair', 'connect/status', 'transcri', 'diagnos')
PER_OWNER = 4


def pick_sample(ownership, spec):
    served = spec.get('paths', {})
    by_owner = {}
    for path, info in ownership['paths'].items():
        ops = served.get(path)
        if not ops or 'get' not in ops or '{' in path:
            continue
        if any(word in path.lower() for word in RISKY):
            continue
        by_owner.setdefault(info['owner'], []).append(path)
    sample = []
    for owner in sorted(by_owner):
        for path in sorted(by_owner[owner])[:PER_OWNER]:
            sample.append({'owner': owner, 'path': path})
    owners_without = sorted(set(ownership['capabilities']) - set(by_owner))
    return sample, owners_without


def record(response):
    headers = {h: response.headers.get_list(h) for h in HEADERS_THAT_MATTER if response.headers.get_list(h)}
    body = response.content
    entry = {'status': response.status_code, 'headers': headers, 'length': len(body),
             'sha256': hashlib.sha256(body).hexdigest()}
    try:
        entry['json'] = response.json()
    except ValueError:
        entry['text'] = body[:200].decode('utf-8', 'replace')
    return entry


def percentiles(samples):
    s = sorted(samples)
    pick = lambda q: s[min(len(s) - 1, int(q * len(s)))]  # noqa: E731
    return {'n': len(s), 'p50': pick(0.50), 'p90': pick(0.90), 'p99': pick(0.99), 'max': s[-1],
            'mean': statistics.fmean(s)}


async def websocket_probe(base, client, token=None):
    url = base.replace('http://', 'ws://') + '/api/v1/events' + (f'?token={token}' if token else '')
    out = {}
    async with aiohttp.ClientSession() as session:
        try:
            async with session.ws_connect(url, timeout=10) as ws:
                first = await ws.receive(timeout=10)
                out['first_type'] = json.loads(first.data).get('type') if first.type == aiohttp.WSMsgType.TEXT else str(first.type)
                out['first_bytes'] = len(first.data) if isinstance(first.data, (str, bytes)) else 0
                # An event the controller broadcasts: a node registering.
                probe = json.loads(REGISTRATION_FIXTURE.read_text())
                probe = {k: v for k, v in probe.items() if not k.startswith('_')}
                probe['id'] = 'ws-probe._ozma._udp.local.'
                probe['host'] = '192.0.2.11'
                await asyncio.to_thread(client.post, base + '/api/v1/nodes/register', content=json.dumps(probe),
                                        headers=NODE_HEADERS)
                events = []
                deadline = time.monotonic() + 8
                while time.monotonic() < deadline:
                    try:
                        msg = await ws.receive(timeout=max(0.1, deadline - time.monotonic()))
                    except asyncio.TimeoutError:
                        break
                    if msg.type != aiohttp.WSMsgType.TEXT:
                        break
                    event = json.loads(msg.data)
                    events.append(event.get('type'))
                    if 'ws-probe' in msg.data:
                        out['probe_event'] = event.get('type')
                        break
                out['events'] = events
                # Round trip the client side: the endpoint reads and ignores text.
                await ws.send_str('ping')
                await ws.close()
                out['closed'] = True
        except aiohttp.WSServerHandshakeError as error:
            out['handshake_status'] = error.status
    return out


def latency_mix(base, client, rounds):
    heartbeat = json.dumps({'node_id': 'parity-node._ozma._udp.local.'})
    mix = [
        ('GET', '/health', None),
        ('GET', '/api/v1/nodes', None),
        ('GET', '/api/v1/status', None),
        ('POST', '/api/v1/nodes/heartbeat', heartbeat),
    ]
    for _ in range(50):
        for method, path, body in mix:
            client.request(method, base + path, content=body, headers=NODE_HEADERS if body else None)
    samples = {path: [] for _, path, _ in mix}
    all_samples = []
    for _ in range(rounds):
        for method, path, body in mix:
            t = time.perf_counter()
            r = client.request(method, base + path, content=body, headers=NODE_HEADERS if body else None)
            dt = (time.perf_counter() - t) * 1000
            assert r.status_code < 500, (path, r.status_code)
            samples[path].append(dt)
            all_samples.append(dt)
    big = []
    for _ in range(30):
        t = time.perf_counter()
        r = client.get(base + '/openapi.json')
        big.append((time.perf_counter() - t) * 1000)
    return {'sequential': percentiles(all_samples),
            'per_route': {p: percentiles(s) for p, s in samples.items()},
            'openapi_json': percentiles(big)}


async def concurrent_mix(base, total, workers):
    paths = ['/health', '/api/v1/nodes', '/api/v1/status']
    samples = []
    async with httpx.AsyncClient(timeout=30, limits=httpx.Limits(max_connections=workers)) as client:
        queue = asyncio.Queue()
        for i in range(total):
            queue.put_nowait(paths[i % len(paths)])

        async def worker():
            while not queue.empty():
                path = queue.get_nowait()
                t = time.perf_counter()
                r = await client.get(base + path)
                samples.append((time.perf_counter() - t) * 1000)
                assert r.status_code < 500
        started = time.perf_counter()
        await asyncio.gather(*(worker() for _ in range(workers)))
        elapsed = time.perf_counter() - started
    out = percentiles(samples)
    out['requests_per_second'] = total / elapsed
    out['workers'] = workers
    return out


def collect(args):
    base = args.base.rstrip('/')
    client = httpx.Client(timeout=30, follow_redirects=False)
    result = {'base': base}
    openapi = client.get(base + '/openapi.json')
    spec = openapi.json()
    result['openapi'] = {'status': openapi.status_code, 'sha256': hashlib.sha256(
        json.dumps(spec, sort_keys=True).encode()).hexdigest(), 'paths': len(spec.get('paths', {})),
        'content_type': openapi.headers.get('content-type'), 'bytes': len(openapi.content)}
    (Path(args.out).with_suffix('.openapi.json')).write_text(json.dumps(spec, sort_keys=True, indent=1))
    headers = {}
    token = None
    if args.token_password:
        r = client.post(base + '/api/v1/auth/token', json={'password': args.token_password})
        result['login'] = {'status': r.status_code}
        token = r.json().get('token')
        headers['authorization'] = f'Bearer {token}'
        result['auth_probe'] = {
            'no_credentials': record(client.get(base + '/api/v1/nodes')),
            'bad_bearer': record(client.get(base + '/api/v1/nodes', headers={'authorization': 'Bearer nope'})),
            'bearer': record(client.get(base + '/api/v1/nodes', headers=headers)),
        }
    ownership = json.loads(Path(args.ownership_map).read_text())
    sample, owners_without = pick_sample(ownership, spec)
    result['owners_without_safe_get'] = owners_without
    result['samples'] = []
    for item in sample:
        try:
            r = client.get(base + item['path'], headers=headers)
            entry = record(r)
        except httpx.HTTPError as error:
            entry = {'error': type(error).__name__}
        result['samples'].append({**item, **entry})
    # Paths no route template matches, and FastAPI's own errors.
    result['edge_cases'] = {p: record(client.get(base + p, headers=headers)) for p in
                            ['/', '/ui/', '/ui', '/api/v1/nodes/', '/no/such/path', '/api/v1/no%20such', '/api/v1/events']}
    result['edge_cases']['DELETE /health'] = record(client.delete(base + '/health', headers=headers))
    # Node registration and heartbeat, ozma-node's wire.
    payload = {k: v for k, v in json.loads(REGISTRATION_FIXTURE.read_text()).items() if not k.startswith('_')}
    reg = client.post(base + '/api/v1/nodes/register', content=json.dumps(payload), headers=NODE_HEADERS)
    hb = client.post(base + '/api/v1/nodes/heartbeat', content=json.dumps({'node_id': payload['id']}),
                     headers=NODE_HEADERS)
    turn = client.get(base + '/api/v1/turn/credentials', params={'node_id': payload['id']})
    nodes = client.get(base + '/api/v1/nodes', headers=headers)
    node_ids = [n.get('id') for n in (nodes.json().get('nodes', nodes.json()) if nodes.status_code == 200 else [])
                if isinstance(n, dict)] if nodes.status_code == 200 else []
    result['registration'] = {'register': record(reg), 'heartbeat': record(hb), 'turn_credentials': record(turn),
                              'listed': payload['id'] in json.dumps(nodes.json()) if nodes.status_code == 200 else False,
                              'node_ids': node_ids}
    # Capabilities with no safe parameter-free GET: their parameterised GETs,
    # with the registered node's ID (nodes-proxy then proxies to the node's
    # TEST-NET address, which the sandbox cannot reach).
    result['param_samples'] = []
    for owner in owners_without:
        paths = sorted(p for p, info in ownership['paths'].items()
                       if info['owner'] == owner and 'get' in spec['paths'].get(p, {})
                       and not any(word in p.lower() for word in RISKY))
        for path in paths[:3]:
            concrete = path.replace('{node_id}', payload['id'])
            while '{' in concrete:
                start = concrete.index('{')
                concrete = concrete[:start] + 'b3-gate' + concrete[concrete.index('}', start) + 1:]
            try:
                entry = record(client.get(base + concrete, headers=headers))
            except httpx.HTTPError as error:
                entry = {'error': type(error).__name__}
            result['param_samples'].append({'owner': owner, 'path': concrete, **entry})
    result['not_served_owners'] = [o for o in owners_without if not any(
        s['owner'] == o for s in result['param_samples'])]
    result['websocket'] = asyncio.run(websocket_probe(base, client, token))
    if token:
        result['websocket_unauthenticated'] = asyncio.run(websocket_probe(base, client, None))
    if args.latency_rounds:
        result['latency'] = latency_mix(base, client, args.latency_rounds)
        result['latency']['concurrent'] = asyncio.run(concurrent_mix(base, args.concurrent_total, 16))
    Path(args.out).write_text(json.dumps(result, indent=1, sort_keys=True))
    print(f'collected {len(result["samples"])} samples from {base} -> {args.out}')


# Comparison.

def leaves(value, prefix=()):
    if isinstance(value, dict):
        if not value:
            yield prefix, {}
        for k, v in value.items():
            yield from leaves(v, prefix + (k,))
    elif isinstance(value, list):
        if not value:
            yield prefix, []
        for i, v in enumerate(value):
            yield from leaves(v, prefix + (i,))
    else:
        yield prefix, value


def shape(value):
    if isinstance(value, dict):
        return {k: shape(v) for k, v in sorted(value.items())}
    if isinstance(value, list):
        return [shape(value[0])] if value else []
    return type(value).__name__


def differing(a, b):
    la, lb = dict(leaves(a)), dict(leaves(b))
    return {k for k in set(la) | set(lb) if la.get(k, '<absent>') != lb.get(k, '<absent>')}


def compare_entry(edge, direct_b, direct_a):
    """'exact', 'volatile-only', 'shape', or a mismatch reason."""
    if 'error' in edge or 'error' in direct_b:
        return 'exact' if edge.get('error') == direct_b.get('error') else f'error {edge.get("error")} vs {direct_b.get("error")}'
    if edge['status'] != direct_b['status']:
        return f'status {edge["status"]} vs {direct_b["status"]}'
    he = {k: v for k, v in edge['headers'].items() if k != 'set-cookie'}
    hd = {k: v for k, v in direct_b['headers'].items() if k != 'set-cookie'}
    if he != hd:
        return f'headers {he} vs {hd}'
    if ('set-cookie' in edge['headers']) != ('set-cookie' in direct_b['headers']):
        return 'set-cookie presence'
    if edge['sha256'] == direct_b['sha256']:
        return 'exact'
    if 'json' in edge and 'json' in direct_b:
        diff = differing(edge['json'], direct_b['json'])
        volatile = differing(direct_a.get('json'), direct_b['json']) if 'json' in direct_a else set()
        if diff <= volatile:
            return 'volatile-only'
        if shape(edge['json']) == shape(direct_b['json']):
            return 'shape'
        return f'body differs at {sorted(map(str, diff - volatile))[:5]}'
    if direct_a.get('sha256') != direct_b['sha256']:
        return 'volatile-only'
    return 'body bytes differ'



# Legacy event types and the core topics that replace them (C0 A1).
CORE_TOPICS = {
    'node.online': 'org.ozma.controller.core.node.registered',
    'node.offline': 'org.ozma.controller.core.node.removed',
    'node.switched': 'org.ozma.controller.core.focus.changed',
}

def compare(args):
    d1 = json.loads(Path(args.direct_a).read_text())
    e = json.loads(Path(args.edge).read_text())
    d3 = json.loads(Path(args.direct_b).read_text())
    lines = ['# B3 gate comparison', '']
    ok = True
    same_openapi = e['openapi']['sha256'] == d3['openapi']['sha256'] == d1['openapi']['sha256']
    ok &= same_openapi
    lines.append(f'- /openapi.json identical through the edge: {same_openapi} '
                 f'({e["openapi"]["paths"]} paths, {e["openapi"]["bytes"]} bytes, status {e["openapi"]["status"]})')
    outcomes = {}
    owners = set()
    mismatches = []
    for se, sb, sa in zip(e['samples'] + e['param_samples'], d3['samples'] + d3['param_samples'],
                          d1['samples'] + d1['param_samples']):
        assert se['path'] == sb['path'] == sa['path']
        verdict = compare_entry(se, sb, sa)
        kind = verdict if verdict in ('exact', 'volatile-only', 'shape') else 'mismatch'
        outcomes[kind] = outcomes.get(kind, 0) + 1
        owners.add(se['owner'])
        if kind in ('mismatch', 'shape'):
            mismatches.append(f'  - {se["owner"]} GET {se["path"]}: {verdict}')
    ok &= 'mismatch' not in outcomes
    lines.append(f'- sampled routes: {len(e["samples"]) + len(e["param_samples"])} across {len(owners)} '
                 f'capabilities: {outcomes}')
    lines.append(f'- parameterised samples for capabilities without a safe parameter-free GET: '
                 f'{[(s["path"], s.get("status")) for s in e["param_samples"]]}')
    lines.append(f'- capabilities with no GET route served by this controller revision: {e["not_served_owners"]}')
    lines.extend(mismatches)
    for name in e['edge_cases']:
        verdict = compare_entry(e['edge_cases'][name], d3['edge_cases'][name], d1['edge_cases'][name])
        ok &= verdict in ('exact', 'volatile-only', 'shape')
        lines.append(f'- edge case {name}: {verdict} (status {e["edge_cases"][name]["status"]})')
    for name in ('register', 'heartbeat', 'turn_credentials'):
        verdict = compare_entry(e['registration'][name], d3['registration'][name], d1['registration'][name])
        ok &= verdict in ('exact', 'volatile-only', 'shape')
        lines.append(f'- node {name}: {verdict} (status {e["registration"][name]["status"]})')
    ok &= e['registration']['listed']
    lines.append(f'- registered node listed through the edge: {e["registration"]["listed"]}')
    for key in ('auth_probe',):
        if key in e:
            for name in e[key]:
                verdict = compare_entry(e[key][name], d3[key][name], d1[key][name])
                ok &= verdict in ('exact', 'volatile-only', 'shape')
                lines.append(f'- auth {name}: {verdict} (status {e[key][name]["status"]})')
    ws_e, ws_d = e['websocket'], d3['websocket']
    ws_ok = ws_e.get('first_type') == ws_d.get('first_type') and ws_e.get('probe_event') == ws_d.get('probe_event') \
        and ws_e.get('handshake_status') == ws_d.get('handshake_status')
    # Since INT-1 the core owns the node registry and publishes its events
    # under the core topic names (C0 allowed difference A1).
    ws_a1 = not ws_ok and ws_e.get('first_type') == ws_d.get('first_type') \
        and ws_e.get('handshake_status') == ws_d.get('handshake_status') \
        and CORE_TOPICS.get(ws_d.get('probe_event')) == ws_e.get('probe_event')
    ok &= ws_ok or ws_a1
    verdict = 'same' if ws_ok else 'same up to the core topic name (A1)' if ws_a1 else 'DIFFERENT'
    lines.append(f'- event WebSocket: edge {ws_e} / direct {ws_d}: {verdict}')
    if 'websocket_unauthenticated' in e:
        same = e['websocket_unauthenticated'] == d3['websocket_unauthenticated']
        # Core auth refuses an unauthenticated upgrade with 401 (EDGE-WS-AUTH,
        # C1); uvicorn turns main.py's close-before-accept into 403. C0 A7:
        # only acceptance is compared.
        ws_a7 = not same and e['websocket_unauthenticated'] == {'handshake_status': 401} \
            and d3['websocket_unauthenticated'] == {'handshake_status': 403}
        ok &= same or ws_a7
        lines.append(f'- event WebSocket without token: edge {e["websocket_unauthenticated"]} / direct '
                     f'{d3["websocket_unauthenticated"]}'
                     + ('' if same else ': refused both ways (A7, EDGE-WS-AUTH)' if ws_a7 else ': DIFFERENT'))
    if 'latency' in e and 'latency' in d3:
        le, ld = e['latency'], d3['latency']
        lines.append('')
        lines.append('| mix | direct p50 | edge p50 | direct p99 | edge p99 | added p99 |')
        lines.append('|---|---|---|---|---|---|')
        rows = [('sequential (4 routes)', le['sequential'], ld['sequential']),
                ('concurrent, 16 clients', le['concurrent'], ld['concurrent']),
                ('/openapi.json', le['openapi_json'], ld['openapi_json'])]
        rows += [(f'  {p}', le['per_route'][p], ld['per_route'][p]) for p in le['per_route']]
        for name, a, b in rows:
            lines.append(f'| {name} | {b["p50"]:.2f} ms | {a["p50"]:.2f} ms | {b["p99"]:.2f} ms | '
                         f'{a["p99"]:.2f} ms | {a["p99"] - b["p99"]:+.2f} ms |')
        lines.append(f'\nconcurrent throughput: direct {ld["concurrent"]["requests_per_second"]:.0f} req/s, '
                     f'edge {le["concurrent"]["requests_per_second"]:.0f} req/s')
    lines.append('')
    lines.append(f'GATE {"PASS" if ok else "FAIL"}')
    text = '\n'.join(lines)
    print(text)
    if args.report:
        Path(args.report).write_text(text + '\n')
    return 0 if ok else 1


def main():
    p = argparse.ArgumentParser()
    sub = p.add_subparsers(dest='cmd', required=True)
    c = sub.add_parser('collect')
    c.add_argument('--base', required=True)
    c.add_argument('--out', required=True)
    c.add_argument('--ownership-map', default=str(OWNERSHIP_MAP))
    c.add_argument('--token-password')
    c.add_argument('--latency-rounds', type=int, default=0)
    c.add_argument('--concurrent-total', type=int, default=3000)
    k = sub.add_parser('compare')
    k.add_argument('--direct-a', required=True)
    k.add_argument('--edge', required=True)
    k.add_argument('--direct-b', required=True)
    k.add_argument('--report')
    args = p.parse_args()
    if args.cmd == 'collect':
        collect(args)
        return 0
    return compare(args)


if __name__ == '__main__':
    sys.exit(main())
