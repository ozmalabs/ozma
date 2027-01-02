"""Line-oriented driver for the Rust paired offline admission integration test."""

import json
import hashlib
import ssl
import subprocess
import threading
from unittest.mock import patch
import os
from pathlib import Path
import re
import sys

from fastapi import FastAPI
from fastapi.testclient import TestClient

sys.path.insert(0, str(Path(__file__).resolve().parents[3] / "controller"))
from federation_pair import build_router  # noqa: E402
from pair_delivery import Delivery, Link, pair  # noqa: E402


def transfer(path, action):
    """Use distinct temporary identities and the actual sender/receiver protocol."""
    root = path.parent
    if action == 'send':
        for name in ('alice', 'bob'):
            subprocess.run(['openssl','req','-x509','-newkey','ec','-pkeyopt','ec_paramgen_curve:P-256',
                            '-nodes','-subj',f'/CN={name}','-days','1','-keyout',name+'.key',
                            '-out',name+'.pem'],cwd=root,capture_output=True,check=True)
    def link(name, peer):
        ca = root / (peer+'.pem')
        pin = hashlib.sha256(ssl.PEM_cert_to_DER_cert(ca.read_text())).hexdigest()
        return Link(str(ca),str(root/(name+'.pem')),str(root/(name+'.key')),pin), pin
    offer = json.loads(path.read_text())
    cfg = {k: offer[k] for k in ('target','client','origin','recipient')}
    cfg.update(sender='alice',address='127.0.0.1',port=0)
    sender, receiver = link('alice','bob'), link('bob','alice')
    alice = Delivery(dict(cfg,role='send',peer_sha256=sender[1]),path,sender[0])
    bob = Delivery(dict(cfg,role='receive',peer_sha256=receiver[1]),root/'inbox.json',receiver[0])
    if action:
        with receiver[0].server(('127.0.0.1',0),bob.receive) as server:
            thread = threading.Thread(target=server.serve_forever,args=(0.01,))
            thread.start()
            try:
                alice.address = server.server_address
                alice.status(action,alice.status()['revision'])
                alice.dispatch()
                if alice.status()['state'] != ('delivered' if action == 'send' else 'revoked'):
                    raise RuntimeError
            finally:
                server.shutdown()
                thread.join()
    return bob


def launch_viewer(step):
    # Observe the real receiver's first decode only inside the integration test.
    # Production launches discard stdout and stderr.
    popen = subprocess.Popen
    children = []

    def capture(argv, **options):
        options['stdout'] = subprocess.PIPE
        child = popen(argv, **options)
        children.append(child)
        return child

    with patch.object(subprocess, 'Popen', capture):
        result = step('active', 'launch')
    if result['can_launch'] or len(children) != 1:
        raise RuntimeError
    if children[0].stdout.readline().strip() != b'Decoded view-only video: 640x480':
        raise RuntimeError
    print('decoded', flush=True)
    return children[0]


def main(pair_file, handoff_file, resume=None, sid=None, revision=None):
    # The isolated test node listens on an ephemeral loopback address.
    pair._mesh_origin = lambda origin: re.fullmatch(r"http://127\.0\.0\.1:[0-9]{1,5}", origin)
    inbox = transfer(Path(pair_file), 'send' if resume is None else None)
    os.environ["OZMA_FEDERATION_PAIR_FILE"] = str(inbox.slot)
    os.environ["OZMA_FEDERATION_HANDOFF_FILE"] = handoff_file
    app = FastAPI()
    app.include_router(build_router(
        lambda request: None,
        origin_allowed=pair._mesh_origin, inbox=inbox,
    ))
    base = "/api/v1/federation/pair"
    with TestClient(app) as client:
        def step(state, action=None):
            response = (client.post(f"{base}/{action}", json=body) if action else client.get(base))
            if response.status_code != 200 or response.json().get("state") != state:
                raise RuntimeError
            return response.json()

        if resume is None:
            body = {"revision": step("offered")["revision"]}
            sid = step("pending", "request")["session_id"]
            print(json.dumps({"session_id": sid}), flush=True)
            if input() != "approved":
                raise RuntimeError
            os.execv(sys.executable, [sys.executable, __file__, pair_file, handoff_file,
                                      "approved", sid, body["revision"]])
        body = {"revision": revision}
        recovered = step(resume)
        if recovered["session_id"] != sid or recovered["revision"] != revision:
            raise RuntimeError
        if resume == "approved":
            step("active", "start")
            print("started", flush=True)
            command = input()
            if command == 'launch':
                launch_viewer(step)
                command = input()
                if command == 'stop':
                    step('ended', 'stop')
                    print('stopped', flush=True)
                    return
            if command == 'revoke':
                transfer(Path(pair_file), 'revoke')
                print('revoked', flush=True)
                return
            if command != "stop":
                raise RuntimeError
            os.execv(sys.executable, [sys.executable, __file__, pair_file, handoff_file,
                                      "active", sid, revision])
        if resume != "active":
            raise RuntimeError
        step("ended", "stop")
        print("stopped", flush=True)


if __name__ == "__main__":
    try:
        main(*sys.argv[1:])
    except Exception:
        sys.exit("Pair controller integration failed")
