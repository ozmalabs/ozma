"""Two real target admissions and viewer launches in one receiving app."""
import hashlib
import json
import os
import ssl
import subprocess
import sys
from concurrent.futures import ThreadPoolExecutor
from unittest.mock import patch
from pathlib import Path

from fastapi import FastAPI
from fastapi.testclient import TestClient

from pair_controller import Delivery, Link, launch_viewer, pair
import pair_delivery


def setup(root):
    pins = {}
    for name in ('alice', 'bob', 'carol'):
        subprocess.run(['openssl', 'req', '-x509', '-newkey', 'ec', '-pkeyopt', 'ec_paramgen_curve:P-256',
                        '-nodes', '-subj', f'/CN={name}', '-days', '1', '-keyout', name+'.key',
                        '-out', name+'.pem'], cwd=root, capture_output=True, check=True)
        leaf = ssl.PEM_cert_to_DER_cert((root / (name+'.pem')).read_text())
        pins[name] = hashlib.sha256(leaf).hexdigest()
    ca = root/'trusted.pem'
    ca.write_bytes(b''.join((root/(name+'.pem')).read_bytes() for name in pins))
    senders, entries = {}, []
    for port, name in enumerate(('alice', 'carol'), 17401):
        path = root/name/'offer'
        offer = json.loads(path.read_bytes())
        assert offer['origin'].startswith('http://127.0.0.1:')
        common = {k: offer[k] for k in ('client', 'target', 'origin')}
        entries.append(dict(common, sender=name, port=port, peer_sha256=pins[name]))
        cfg = dict(common, role='send', sender=name, recipient='bob', peer_sha256=pins['bob'],
                   address='127.0.0.1', port=0)
        link = Link(str(ca), str(root/(name+'.pem')), str(root/(name+'.key')), pins['bob'])
        senders[name] = Delivery(cfg, path, link)
    cfg = dict(directory=str(root), recipient='bob', address='10.0.0.1', senders=entries,
               ca=str(ca), cert=str(root/'bob.pem'), key=str(root/'bob.key'))
    pair._save(root/'config', cfg)
    os.environ['OZMA_PAIR_INBOX_CONFIG'] = str(root/'config')
    services = pair_delivery.configured_inboxes()
    for service in services.values():
        service.address = ('127.0.0.1', 0)
    return senders, services


def exercise(root):
    app = FastAPI()
    names = ('alice', 'carol')
    revisions = {}
    senders, services = setup(root)
    base = '/api/v1/federation/pair/inbox/'
    with patch.object(pair_delivery, 'configured_inboxes', return_value=services):
        pair_delivery.install_receiving(app, lambda _: None, origin_allowed=pair._mesh_origin)
    with TestClient(app) as client:
        def send(name):
            sender = senders[name]
            sender.address = services[name].server.server_address
            sender.status('send', sender.status()['revision'])
            sender.dispatch()
            assert sender.status()['state'] == 'delivered'

        with ThreadPoolExecutor(2) as pool:
            list(pool.map(send, names))

        def step(state, action=None):
            url = base + name
            response = (client.post(url+'/'+action, json={'revision': revisions[name]})
                        if action else client.get(url))
            result = response.json()
            assert response.status_code == 200 and result['state'] == state
            return result

        for name in names:
            revisions[name] = step('offered')['revision']
            print(step('pending', 'request')['session_id'], flush=True)
        assert input() == 'approved'
        children = {}
        for name in names:
            step('approved')
            step('active', 'start')
            children[name] = launch_viewer(step)
        assert all(child.poll() is None for child in children.values())
        for name in names:
            assert input() == 'stop'
            step('ended', 'stop')
            children[name].wait(timeout=4)
            if name == 'alice':
                assert children['carol'].poll() is None
                assert client.get(base+'carol').json()['state'] == 'active'
            print('stopped', flush=True)


if __name__ == '__main__':
    pair._mesh_origin = lambda origin: origin.startswith('http://127.0.0.1:')
    exercise(Path(sys.argv[1]))
