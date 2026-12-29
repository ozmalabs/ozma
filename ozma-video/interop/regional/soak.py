"""EZ: bounded-state synthetic predictive fan-out soak over loopback TCP."""

import argparse
import json
import math
import multiprocessing as mp
import os
import secrets
import socket
from collections import Counter
from contextlib import ExitStack, contextmanager
from itertools import combinations
from pathlib import Path
from time import monotonic
from types import SimpleNamespace

import av

from competition import CODECS, H, W, check, expect, source
from distributed import receive, send
from predictive import Packet, Receiver
from shared_predictive import Fanout, Grant


SCOPES = dict(a='main', b='main', c='main', d='private', e='main')
DROPS = dict(a=(), b=(5, 35), c=(9, 42), d=(18,), e=(25,))


def worker(address, nonce, viewer):
    with socket.create_connection(address, timeout=30) as sock:
        send(sock, [nonce, viewer, os.getpid()])
        epoch, attempts, rx, codec = 0, 0, None, None
        while True:
            (op, *fields), body = receive(sock)
            if op == 'stop':
                send(sock, ['stopped', attempts])
                return
            target, scope, revision, *rest = fields
            bound = target == viewer and scope == SCOPES[viewer]
            if op == 'policy':
                mode, = rest
                check(bound and revision == epoch+1 and (mode is None or mode in CODECS),
                      'invalid policy')
                epoch, codec = revision, mode
                rx = Receiver() if codec else None
                send(sock, ['applied', epoch])
                continue
            check(op == 'frame', op)
            seq, generation, mode, anchor = rest
            if (not bound or revision != epoch or rx is None or mode != [codec, 24]
                    or seq <= rx.last):
                send(sock, ['denied', revision, seq])
                continue
            attempts += 1
            if seq % 60 in DROPS[viewer]:
                send(sock, ['lost', epoch, seq, rx.last])
                continue
            prior = rx.history
            video = rx.accept(Packet(seq, generation, tuple(mode), anchor, body))
            if anchor:
                check(not prior or video is not prior[1], 'anchor reused decoder')
            else:
                check(video is prior[1] and video.kind == 'P', 'decoder discontinuity')
            send(sock, ['decoded', epoch, seq], b''.join(video.yuv))


@contextmanager
def peer(viewer):
    nonce = secrets.token_hex(32)
    with socket.create_server(('127.0.0.1', 0)) as listener:
        listener.settimeout(30)
        proc = mp.get_context('spawn').Process(target=worker,
            args=(listener.getsockname(), nonce, viewer))
        proc.start()
        try:
            sock, _ = listener.accept()
            with sock:
                sock.settimeout(30)
                check(receive(sock) == ([nonce, viewer, proc.pid], b''), 'peer binding')
                yield sock, proc.pid
            proc.join(5)
            check(proc.exitcode == 0, 'worker exit')
        finally:
            if proc.is_alive():
                proc.terminate()
                proc.join()
            proc.close()


def run(sockets, frames, seconds):
    pool = Fanout(True)
    stats = {name: Counter() for name in CODECS}
    viewers = {v: Counter() for v in sockets}
    epochs, population = Counter(), Counter()
    stale, repairs = {}, set()
    seq = 0
    start = monotonic()
    while True:
        if seconds is None and seq >= frames:
            break
        if seconds is not None and seq and monotonic()-start >= seconds:
            break
        tick = seq % 60
        codec = tuple(CODECS)[seq//120 % len(CODECS)]
        counts = stats[codec]

        def deny(v, target, scope, epoch):
            send(sockets[v], ['frame', target, scope, epoch, seq, seq, [codec, 24], True])
            check(receive(sockets[v]) == (['denied', epoch, seq], b''), 'policy bypass')
            counts['wire_denials'] += 1

        def reject(v, ticket):
            expect(PermissionError, pool.deliver, v, ticket, None)
            counts['ticket_denials'] += 1

        def policy(v, mode):
            epochs[v] += 1
            if mode:
                pool.grant(v, Grant(SCOPES[v], mode))
            else:
                pool.withdraw(v)
            send(sockets[v], ['policy', v, SCOPES[v], epochs[v], mode])
            check(receive(sockets[v]) == (['applied', epochs[v]], b''), 'policy ack')
            if v in stale:
                ticket, old = stale[v]
                reject(v, ticket)
                deny(v, v, SCOPES[v], old)
                if mode:
                    del stale[v]
                    counts['rejoins'] += 1
                else:
                    deny(v, v, SCOPES[v], epochs[v])
                    counts['withdrawals'] += 1

        if seq % 120 == 0:
            for v in 'abcd':
                policy(v, codec)
        if tick == 20:
            policy('e', codec)
        if tick == 32:
            policy('c', codec)
        refresh = seq % 30 == 0
        previous = dict(pool.history)
        streams = {v: tx.history[2] for v, tx in previous.items()}
        tickets = pool.prepare(seq, source(seq % 180, False), refresh, counts)
        if tick in (13, 50):
            v = 'c' if tick == 13 else 'e'
            stale[v] = tickets.pop(v), epochs[v]
            policy(v, None)
        active = set('abd')
        if not 13 <= tick < 32:
            active.add('c')
        if 20 <= tick < 50:
            active.add('e')
        check(tickets.keys() == pool.grants.keys() == active, 'population')
        population[len(active)] += 1
        reject('b', tickets['a'])
        reject('d', tickets['a'])
        deny('a', 'b', 'main', epochs['a'])
        deny('d', 'd', 'main', epochs['d'])
        lost = set()
        for v, ticket in tickets.items():
            def deliver(packet):
                check(packet.anchor == (refresh or v not in previous), (v, seq, 'restart'))
                check(pool.grants[v] == Grant(SCOPES[v], codec), 'scope or codec')
                send(sockets[v], ['frame', v, SCOPES[v], epochs[v], seq,
                                  packet.generation, packet.mode, packet.anchor], packet.payload)
                viewers[v]['attempts'] += 1
                counts['sent_bytes'] += len(packet.payload)
                reply, planes = receive(sockets[v])
                if reply == ['lost', epochs[v], seq, seq-1]:
                    check(not planes and not packet.anchor, 'invalid loss feedback')
                    lost.add(v)
                    viewers[v]['lost'] += 1
                    counts['lost'] += 1
                    return None
                check(reply == ['decoded', epochs[v], seq] and len(planes) == W*H*3//2,
                      'invalid decode reply')
                if v in repairs:
                    check(packet.anchor and not refresh, 'missing isolated repair')
                    counts['isolated_repairs'] += 1
                    viewers[v]['repairs'] += 1
                counts['anchors' if packet.anchor else 'p_frames'] += 1
                y = W*H
                # Fanout.deliver compares all planes with the live encoder shadow.
                return SimpleNamespace(yuv=(planes[:y], planes[y:y+y//4], planes[y+y//4:]))

            packet, decoded = pool.deliver(v, ticket, deliver)
            reject(v, ticket)
            if decoded is not None:
                counts['exact_yuv_matches'] += 1
                if not packet.anchor:
                    check(pool.history[v] is previous[v] and pool.history[v].history[2] is streams[v],
                          'sender discontinuity')
        check(lost == {v for v in active if tick in DROPS[v]}, 'loss feedback')
        check(not pool.pending and pool.history.keys() == active-lost, 'ack state')
        for a, b in combinations(pool.history, 2):
            shared = SCOPES[a] == SCOPES[b] and (refresh or previous.get(a) is previous.get(b))
            check((pool.history[a] is pool.history[b]) == shared, 'chain isolation')
        repairs = lost
        seq += 1
    elapsed = monotonic()-start
    for v, sock in sockets.items():
        send(sock, ['stop'])
        check(receive(sock) == (['stopped', viewers[v]['attempts']], b''), 'attempt count')
        check(viewers[v]['lost'] == viewers[v]['repairs'] + (v in repairs), 'repair count')
    totals = sum(stats.values(), Counter())
    check(sum(c['attempts'] for c in viewers.values()) ==
          totals['exact_yuv_matches'] + totals['lost'], 'delivery count')
    return dict(frames=seq, elapsed_seconds=elapsed, frames_per_second=seq/elapsed,
                requested_seconds=seconds, population_frames=population, viewers=viewers,
                epochs=epochs, pending_repairs=sorted(repairs), codecs=stats, totals=totals)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    limit = parser.add_mutually_exclusive_group()
    limit.add_argument('--frames', type=int, default=1800)
    limit.add_argument('--seconds', type=float)
    parser.add_argument('--output', type=Path, default=Path('/tmp/opencode/ov-ez.json'))
    args = parser.parse_args()
    if args.frames <= 0 or (args.seconds is not None and
                            (not math.isfinite(args.seconds) or args.seconds <= 0)):
        parser.error('limit must be positive and finite')
    with ExitStack() as stack:
        peers = {v: stack.enter_context(peer(v)) for v in SCOPES}
        pids = {v: pid for v, (_, pid) in peers.items()}
        check(len(set(pids.values()) | {os.getpid()}) == len(peers)+1, 'process isolation')
        result = run({v: sock for v, (sock, _) in peers.items()}, args.frames, args.seconds)
    result.update(pyav=av.__version__, transport='TCP 127.0.0.1', receiver_pids=pids)
    text = json.dumps(result, indent=2, allow_nan=False)
    args.output.write_text(text+'\n')
    print(text)
