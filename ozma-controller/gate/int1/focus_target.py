#!/usr/bin/python3
# SPDX-License-Identifier: AGPL-3.0-only
"""INT-1 adapter for the isolated focus replay only."""

import json
import os
from pathlib import Path
import shlex
import socket
import subprocess
import sys


def main():
    # target.sh starts GATE_EDGE with a cleared environment. The verifier
    # copies this launcher beside the private Rust test executable.
    if sys.argv[1] == '--listen':
        binary = str(Path(__file__).with_name('focus-test'))
        os.environ['INT1_FOCUS_ARGS'] = json.dumps(sys.argv)
        os.execv(binary, [binary, '--ignored', '--exact', '--nocapture',
                          'server::focus_replay::integrated_controller'])

    gate = Path(os.environ['GATE_DIR'])
    target = Path(__file__).with_name('target.sh')
    if sys.argv[1] == 'config':
        def cmd(action):
            return shlex.join([str(target), action])

        profile = dict(base_url='http://127.0.0.1:' + os.environ['GATE_PORT'],
                       reset_cmd=cmd('reset'), restart_cmd=cmd('restart'),
                       state_export_cmd=cmd('export'), ready_timeout=90,
                       internal_cmd=shlex.join([sys.executable, __file__, 'internal']),
                       timeout=30, event_settle_seconds=0.5)
        print(json.dumps({'profiles': {'open': profile}}))
        return

    request = sys.stdin.buffer.read()
    if json.loads(request) != {'op': 'focus_latency'}:
        subprocess.run([target, 'internal'], input=request, check=True)
        return
    if os.environ['GATE_MODE'] != 'edge' or os.environ['OZMA_REPLAY_PROFILE'] != 'open':
        sys.exit('expected open integrated target')
    with socket.socket(socket.AF_UNIX) as client:
        client.settimeout(5)
        client.connect(str(gate / 'run-edge-open' / 'focus.sock'))
        with client.makefile('rb') as stream:
            print(json.dumps(json.load(stream)))


if __name__ == '__main__':
    main()
