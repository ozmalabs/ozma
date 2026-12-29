#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""Exercise the compiled CLI over real loopback QUIC, with no shared registry."""
import json
import os
from pathlib import Path
import select
import subprocess as sp
import sys
import tempfile
import time

binary = Path(sys.argv[1]).resolve()


def line(proc):
    if not select.select([proc.stdout], [], [], 10)[0]:
        raise TimeoutError("missing collector output")
    return proc.stdout.readline().strip()


def exercise(proc):
    addr = line(proc)
    assert addr.startswith('127.0.0.1:'), addr

    def submit(site, rev, *, reject=False, reuse=False, identity=None, node='hub',
               key='key', grant=42, publish=None, withdraw=False, offset=0, ttl=20000,
               pin='pin'):
        if not reuse:
            token = sp.check_output([binary, 'issue', 'pin', key, node, str(grant),
                                     str(identity or site)], timeout=5)
            Path('token').write_bytes(token)
        now = time.time_ns() // 1000000 + offset
        links = [dict(to=2, free_bps=5000, cost=1, encrypted=True)] if site == 1 else []
        update = dict(ingress_bps=5000, egress_bps=5000, links=links, view=site == 2,
                      publish=site == 1 if publish is None else publish,
                      relay=False, opaque_forward=False)
        snapshot = dict(site=site, grant=grant, revision=rev, observed_ms=now,
                        expires_ms=now + ttl, action='withdraw' if withdraw else {'update': update})
        Path('snapshot').write_text(json.dumps(snapshot))
        result = sp.run([binary, 'send', addr, pin, 'token', 'snapshot'],
                        capture_output=True, timeout=15)
        if reject:
            assert result.returncode != 0, snapshot
            if pin == 'pin':
                assert b'advertisement rejected' in result.stderr, result.stderr
            return
        assert result.returncode == 0, result.stderr
        event = json.loads(line(proc))
        assert (event['site'], event['revision']) == (site, rev), event
        assert event['reserved_edges'] == len(event['parent']), event
        return event['parent']

    submit(1, 100, pin='wrong.der', reject=True)
    submit(1, 100, key='other', reject=True)
    submit(1, 100, node='elsewhere', reject=True)
    submit(1, 100, grant=43, reject=True)
    submit(1, 100, identity=2, reject=True)
    submit(2, 100, publish=True, reject=True)
    submit(1, 100, offset=-21000, reject=True)
    submit(1, 100, offset=10000, reject=True)
    submit(1, 100, ttl=31000, reject=True)
    assert submit(1, 5) == {}
    submit(1, 6, reuse=True, reject=True)
    submit(1, 5, reject=True)
    submit(1, 4, reject=True)
    assert submit(2, 1) == {'2': 1}
    assert submit(1, 6, withdraw=True) == {}
    submit(1, 5, reject=True)
    assert submit(1, 7, ttl=1500) == {'2': 1}
    time.sleep(1.6)  # Cross the accepted report's expiry before the next plan.
    assert submit(2, 2) == {}
    submit(1, 7, reject=True)
    print('PASS: pinned QUIC, authority, replay, revisions, route, withdrawal, expiry')


with tempfile.TemporaryDirectory() as directory:
    os.chdir(directory)
    for name in ('key', 'other'):
        Path(name).write_bytes(os.urandom(32))
    Path('config').write_text(json.dumps(dict(node='hub', grant=42, source=1, bps=4000,
        sites={1: dict(view=False, relay=False), 2: dict(view=True, relay=False)})))
    for cert in ('wrong.der', 'pin'):
        with sp.Popen([binary, 'listen', '127.0.0.1:0', cert, 'key', 'config'],
                      stdout=sp.PIPE, text=True) as proc:
            try:
                if cert == 'pin':
                    exercise(proc)
                else:
                    assert line(proc).startswith('127.0.0.1:')
            finally:
                proc.terminate()
