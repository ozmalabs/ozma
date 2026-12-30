# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Bind a paired, view-only group to one synthetic Setup stream for the Rust test."""

import json
import os
from queue import Queue
from threading import Thread
from pathlib import Path
import sys
import time
from tempfile import TemporaryDirectory

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / 'examples/matrix-federation'))
from demo import paired, receive, send
from receiver import Receiver


def run(root, port, action):
    # Keep controller test dependencies and state out of the publisher process.
    from setup_controller import NODE_ID, TOKEN, _build_app, _client, httpx, mesh_network

    os.environ['OZMA_NODE_TOKEN_STORE'] = str(root / 'node_tokens.json')
    mesh_network.CONFIG_PATH = root / 'mesh_network.json'
    app, _ = _build_app(port, root, node_token=TOKEN)
    base = f'/api/v1/nodes/{NODE_ID}'
    origin = f'http://127.0.0.1:{port}'
    with paired(root) as (command, stream), _client(app) as client:
        bob = Receiver(root / 'bob')
        command('offer')
        offer = receive(stream)
        request = bob.review(offer)

        def permitted():
            send(stream, request)
            command('request')
            bob.apply(receive(stream))
            return bob.views() == ['window', 'camera']

        if permitted():
            raise RuntimeError('Premature view access')
        command('approve')
        if not permitted():
            raise RuntimeError('Group admission denied')
        ttl = min(8 if action == 'controller_loss' else 600, int(offer['expires_at'] - time.time()))
        if ttl < 1:
            raise RuntimeError('Insufficient offer lifetime for Setup')
        choices = dict(source='controller', control=False, audio=False, microphone=False,
                       clipboard=False, ttl_seconds=ttl,
                       quality={'max_fps': 30, 'max_bitrate_kbps': 2000})
        preview = client.post(base + '/setup-plans', json=choices).raise_for_status().json()
        plan = preview['plan']
        route, = plan['alternatives']
        if (not preview['browser'] or plan['required_grants'] != ['view']
                or route['interaction'] is not None or not permitted()):
            raise RuntimeError('Expected approved view-only route')
        url = f"{base}/setup-plans/{plan['plan_id']}/accept"
        result = client.post(url, json={'alternative_id': route['id']}).raise_for_status().json()
        sid = result['session']['id']
        session = f'{base}/sessions/{sid}'
        stopped = False
        try:
            if result['session']['state'] != 'pending_consent' or 'offer' in result:
                raise RuntimeError('Expected separate target consent')
            with httpx.Client(trust_env=False) as local:
                local.post(f'{origin}/api/v1/local/consent/{sid}/approve',
                           headers={'Origin': origin}).raise_for_status()
            if not permitted():
                raise RuntimeError('Group retired during consent')
            started = client.post(session + '/start', json={}).raise_for_status().json()
            if started['offer']['session_id'] != sid or not permitted():
                raise RuntimeError('Invalid session binding')
            # stdout is the private pipe to the Rust receiver, never a test log.
            print(json.dumps(started['offer']), flush=True)
            if action == 'controller_loss':
                if sys.stdin.readline().strip() != 'decoded':
                    raise RuntimeError('Missing receiver confirmation')
                # paired() joins the publisher; leave the node session untouched.
                return
            decoded = Queue()
            Thread(target=lambda: decoded.put(sys.stdin.readline()), daemon=True).start()
            deadline = time.monotonic() + 20
            interrupted = False
            while permitted():
                if time.monotonic() >= deadline:
                    raise RuntimeError('Timed out waiting for decode or cutoff')
                if not interrupted and not decoded.empty():
                    if decoded.get().strip() != 'decoded':
                        raise RuntimeError('Missing receiver confirmation')
                    command(action)
                    interrupted = True
                    deadline = time.monotonic() + 2
                time.sleep(0.025)
            if not interrupted:
                raise RuntimeError('Group lost before interruption')
            client.post(session + '/stop', json={}).raise_for_status()
            stopped = True
        finally:
            if not stopped and action != 'controller_loss':
                client.post(session + '/stop', json={}).raise_for_status()
        print('stopped', flush=True)


if __name__ == '__main__':
    if sys.argv[2] not in ('withdraw', 'replace', 'expire', 'controller_loss'):
        raise ValueError('Unknown cutoff scenario')
    with TemporaryDirectory() as tmp:
        run(Path(tmp), int(sys.argv[1]), sys.argv[2])
