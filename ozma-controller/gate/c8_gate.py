#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""C8 gate driver (run by ``run_c8_gate.sh`` inside its private network
namespace only): checks one running controller.

  c8_gate.py check --base URL --expect core|legacy --instance-prefix P --out FILE

* the fake node Python zeroconf announces is in ``GET /api/v1/nodes``;
* responders: a legacy unicast query (from an ephemeral port, RFC 6762
  6.7) for ``_ozma-ctrl._tcp.local.`` PTR; every responder answers it
  directly, so the replies naming a controller instance other than the fake
  peer are the controller's responders. Exactly one is expected, signed
  (``id_sig``) with ``--expect core``, unsigned with ``--expect legacy``;
* Python zeroconf browses ``_ozma-ctrl._tcp`` and checks the identity
  signature (``zc_helper.verify_announcement``);
* the peer browser linked the fake peer (``GET /api/v1/peers``) and
  ``GET /api/v1/peers/discover`` answers it (core: through ``mdns.browse``).
"""
import argparse
import asyncio
import importlib.util
import json
import os
import socket
import sys
import time
import urllib.error
import urllib.request

from zeroconf import DNSIncoming, DNSOutgoing, DNSQuestion, const

HERE = os.path.dirname(os.path.abspath(__file__))
HELPER = os.path.join(HERE, '..', '..', 'ozma-controller-mdns', 'tests', 'support', 'zc_helper.py')
CTRL = '_ozma-ctrl._tcp.local.'
NODE = 'c8-gate-node._ozma._udp.local.'
PEER = 'peer-gate._ozma-ctrl._tcp.local.'


def helper():
    spec = importlib.util.spec_from_file_location('zc_helper', HELPER)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def get(base, path, timeout=20):
    with urllib.request.urlopen(base + path, timeout=timeout) as r:
        return r.status, json.loads(r.read() or b'null')


def responders(seconds=2.5):
    """Replies to one legacy unicast PTR query, per reply packet."""
    out = DNSOutgoing(const._FLAGS_QR_QUERY)
    out.add_question(DNSQuestion(CTRL, const._TYPE_PTR, const._CLASS_IN))
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    s.setsockopt(socket.IPPROTO_IP, socket.IP_MULTICAST_IF, socket.inet_aton('127.0.0.1'))
    s.bind(('127.0.0.1', 0))
    for packet in out.packets():
        s.sendto(packet, ('224.0.0.251', 5353))
    s.settimeout(0.2)
    replies = []
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        try:
            data, addr = s.recvfrom(9000)
        except socket.timeout:
            continue
        msg = DNSIncoming(data)
        ptrs = [r.alias for r in msg.answers() if r.type == const._TYPE_PTR and r.name.lower() == CTRL]
        txts = {r.name: r.text for r in msg.answers() if r.type == const._TYPE_TXT}
        replies.append({'from': f'{addr[0]}:{addr[1]}', 'instances': ptrs,
                        'signed': {n: b'id_sig=' in t for n, t in txts.items()}})
    s.close()
    return replies


def check(args):
    result = {'expect': args.expect, 'failures': []}

    def fail(msg):
        result['failures'].append(msg)

    # Node feed (core: the core's feed; legacy: DiscoveryService).
    node = None
    for _ in range(60):
        _, body = get(args.base, '/api/v1/nodes')
        nodes = body.get('nodes', body) if isinstance(body, dict) else body
        node = next((n for n in nodes if n.get('id') == NODE), None)
        if node:
            break
        time.sleep(0.5)
    result['node'] = node
    if node is None:
        fail(f'{NODE} not registered')

    # One responder. The core announces once the controller identity key
    # exists (main.py creates it on a first start; the core looks every 2 s).
    for _ in range(8):
        replies = responders()
        ours = [r for r in replies if any(i.lower() != PEER for i in r['instances'])]
        if len(ours) == 1 and any(ours[0]['signed'].values()) == (args.expect == 'core'):
            break
    result['replies'] = replies
    result['controller_responders'] = len(ours)
    if len(ours) != 1:
        fail(f'{len(ours)} controller responders answered (want 1): {replies}')
    else:
        inst = [i for i in ours[0]['instances'] if i.lower() != PEER]
        signed = any(ours[0]['signed'].get(i, False) for i in inst)
        result['responder_instance'] = inst
        result['responder_signed'] = signed
        if inst and not inst[0].startswith(args.instance_prefix):
            fail(f'responder instance {inst} does not start with {args.instance_prefix!r}')
        if signed != (args.expect == 'core'):
            fail(f'responder signed={signed} with --expect {args.expect}')

    # Python zeroconf browse and signature check.
    zc = helper()
    seen = asyncio.run(_browse(zc))
    result['python_browse'] = seen
    controllers = {k: v for k, v in seen.items() if k.lower() != PEER}
    if len(controllers) != 1:
        fail(f'Python sees {len(controllers)} controllers: {list(controllers)}')
    else:
        (name, info), = controllers.items()
        sig = info.get('signature')
        if args.expect == 'core' and not (sig and sig.get('ok') and sig.get('id_matches_key')):
            fail(f'signature of {name} not verified: {sig}')
        if args.expect == 'legacy' and sig is not None:
            fail(f'legacy announcement is signed: {sig}')

    # Peer browser and peers/discover.
    linked = []
    for _ in range(30):
        _, body = get(args.base, '/api/v1/peers')
        linked = [p for p in body.get('peers', []) if p.get('id') == 'peer-gate']
        if linked:
            break
        time.sleep(0.5)
    result['peers'] = linked
    if not linked:
        fail('peer browser did not link peer-gate')
    try:
        status, body = get(args.base, '/api/v1/peers/discover', timeout=30)
        result['peers_discover'] = {'status': status, 'body': body}
    except urllib.error.HTTPError as e:
        status = e.code
        result['peers_discover'] = {'status': status, 'body': e.read().decode('utf-8', 'replace')}
    if args.expect == 'core':
        ids = [c.get('id') for c in (result['peers_discover']['body'] or {}).get('controllers', [])] if status == 200 else None
        if ids != ['peer-gate']:
            fail(f'peers/discover: {result["peers_discover"]}')

    with open(args.out, 'w') as f:
        json.dump(result, f, indent=2, sort_keys=True)
    for m in result['failures']:
        print('FAIL', m)
    print(f'{args.expect}: {len(result["failures"])} failures, controller responders {result["controller_responders"]}')
    return 1 if result['failures'] else 0


async def _browse(zc):
    import contextlib
    import io
    buf = io.StringIO()
    with contextlib.redirect_stdout(buf):
        await zc.browse([CTRL], 3.0)
    return json.loads(buf.getvalue())


def main():
    p = argparse.ArgumentParser()
    sub = p.add_subparsers(dest='cmd', required=True)
    c = sub.add_parser('check')
    c.add_argument('--base', required=True)
    c.add_argument('--expect', choices=['core', 'legacy'], required=True)
    c.add_argument('--instance-prefix', default='')
    c.add_argument('--out', required=True)
    args = p.parse_args()
    sys.exit(check(args))


if __name__ == '__main__':
    main()
