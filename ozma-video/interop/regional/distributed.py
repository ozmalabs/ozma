"""DL: shared predictive fan-out to independent loopback TCP receivers."""

import json
import multiprocessing as mp
import os
import secrets
import socket
import struct
from collections import Counter
from contextlib import ExitStack, contextmanager
from itertools import combinations
from pathlib import Path
from types import SimpleNamespace

import av

from competition import CODECS, check, expect, source
from predictive import Packet, Receiver
from shared_predictive import Fanout, Grant, exercise


SCOPES = dict(a='main', b='main', c='main', d='private')


def send(sock, header, body=b''):
    raw = json.dumps(header).encode()
    sock.sendall(struct.pack('!II', len(raw), len(body)) + raw + body)


def read_exact(sock, size):
    data = bytearray()
    while len(data) < size:
        chunk = sock.recv(size-len(data))
        if not chunk:
            raise EOFError('peer closed')
        data.extend(chunk)
    return bytes(data)


def receive(sock):
    n, m = struct.unpack('!II', read_exact(sock, 8))
    check(0 < n <= 4096 and m <= 1024*1024, 'record size')
    return json.loads(read_exact(sock, n)), read_exact(sock, m)


def worker(address, nonce, viewer, scope):
    with socket.create_connection(address, timeout=30) as sock:
        send(sock, [nonce, viewer, os.getpid()])
        epoch, codec, rx = -1, None, None
        attempts = 0
        while True:
            (op, *fields), body = receive(sock)
            if op == 'stop':
                send(sock, ['stopped', attempts])
                return
            if op == 'policy':
                target, domain, revision, mode = fields
                check(target == viewer and domain == scope and revision > epoch
                      and (mode is None or mode in CODECS), 'policy')
                epoch, codec = revision, mode
                rx = Receiver() if codec else None
                send(sock, ['applied', epoch])
                continue
            check(op == 'frame', op)
            target, domain, revision, seq, gen, mode, anchor = fields
            if (rx is None or target != viewer or domain != scope or revision != epoch
                    or mode != [codec, 24] or seq <= rx.last):
                send(sock, ['denied', revision, seq])
                continue
            attempts += 1
            if viewer == 'b' and seq % 30 == 6:
                send(sock, ['lost', epoch, seq, rx.last])
                continue
            prior = rx.history
            video = rx.accept(Packet(seq, gen, tuple(mode), anchor, body))
            if anchor:
                check(not prior or video is not prior[1], 'decoder reuse')
            else:
                check(video is prior[1] and video.kind == 'P', 'broken prediction')
            send(sock, ['decoded', epoch, seq], b''.join(video.yuv))


@contextmanager
def peer(viewer, scope):
    nonce = secrets.token_hex(32)
    with socket.create_server(('127.0.0.1', 0)) as listener:
        listener.settimeout(30)
        proc = mp.get_context('spawn').Process(
            target=worker, args=(listener.getsockname(), nonce, viewer, scope))
        proc.start()
        try:
            sock, _ = listener.accept()
            with sock:
                sock.settimeout(30)
                check(receive(sock) == ([nonce, viewer, proc.pid], b''), 'peer binding')
                yield sock, proc.pid
            proc.join(5)
            check(proc.exitcode == 0, 'receiver failed')
        finally:
            if proc.is_alive():
                proc.terminate()
                proc.join()
            proc.close()


def distribute(sockets, frames, baseline):
    pool = Fanout(True)
    stats = {name: Counter() for name in CODECS}
    epochs, attempts = Counter(), Counter()
    events = []

    def policy(v, codec):
        epochs[v] += 1
        if codec:
            pool.grant(v, Grant(SCOPES[v], codec))
        else:
            pool.withdraw(v)
        send(sockets[v], ['policy', v, SCOPES[v], epochs[v], codec])
        check(receive(sockets[v]) == (['applied', epochs[v]], b''), 'policy ack')

    for seq, data in enumerate(frames):
        tick = seq % 30
        codec = tuple(CODECS)[seq // 30 % len(CODECS)]
        counts = stats[codec]
        if not tick:
            for v in sockets:
                policy(v, codec)
        if tick == 16:
            policy('c', codec)
        tickets = pool.prepare(seq, data, tick == 22, counts)

        def reject(v, ticket):
            expect(PermissionError, pool.deliver, v, ticket, None)
            counts['ticket_denials'] += 1

        reject('b', tickets['a'])
        reject('d', tickets['a'])
        if tick == 12:
            stale = tickets.pop('c')
            policy('c', None)
            reject('c', stale)
            events.append([seq, 'c', 'withdraw'])
            counts['withdrawals'] += 1
        if tick == 16:
            reject('c', stale)

        # Invalid headers carry no media. A denial must leave prediction intact.
        probes = [('a', 'b', 'main', epochs['a']), ('d', 'd', 'main', epochs['d'])]
        if tick in (12, 16):
            probes.append(('c', 'c', 'main', epochs['c']-(2 if tick == 16 else 0)))
        for v, target, scope, epoch in probes:
            send(sockets[v], ['frame', target, scope, epoch, seq, seq, [codec, 24], True])
            check(receive(sockets[v]) == (['denied', epoch, seq], b''), 'authorization')
            counts['wire_denials'] += 1

        for v, ticket in tickets.items():
            def deliver(packet):
                grant = pool.grants[v]
                check(grant.scope == SCOPES[v], 'scope binding')
                send(sockets[v], ['frame', v, grant.scope, epochs[v], seq, packet.generation,
                                  packet.mode, packet.anchor], packet.payload)
                attempts[v] += 1
                counts['sent_bytes'] += len(packet.payload)
                reply, planes = receive(sockets[v])
                reference, expected = baseline[seq, v]
                check(reference == packet, 'packet mismatch')
                if reply == ['lost', epochs[v], seq, seq-1]:
                    check(expected is None and not planes, 'unexpected loss')
                    counts['lost'] += 1
                    events.append([seq, v, 'lost'])
                    return None
                check(reply == ['decoded', epochs[v], seq] and expected is not None
                      and planes == b''.join(expected), 'decode mismatch')
                counts['exact_yuv_matches'] += 1
                counts['anchors' if packet.anchor else 'p_frames'] += 1
                if tick == 7:
                    check(packet.anchor == (v == 'b'), 'repair isolation')
                    counts['isolated_repairs'] += int(packet.anchor)
                if packet.anchor:
                    events.append([seq, v, 'anchor'])
                # Fanout also compares all three returned planes to its own shadow.
                y, u, _ = map(len, expected)
                return SimpleNamespace(yuv=(planes[:y], planes[y:y+u], planes[y+u:]))

            pool.deliver(v, ticket, deliver)
            reject(v, ticket)
            check((v in pool.history) == (baseline[seq, v][1] is not None), 'ack state')
        check(not pool.pending, 'pending delivery')
        for left, right in combinations(pool.history, 2):
            pair = {left, right}
            shared = 'd' not in pair and (tick < 6 or tick >= 22 or
                                           (tick < 12 and 'b' not in pair))
            check((pool.history[left] is pool.history[right]) == shared,
                  (seq, pair, 'encoder isolation'))
    for v, sock in sockets.items():
        send(sock, ['stop'])
        check(receive(sock) == (['stopped', attempts[v]], b''), 'attempt count')
    check(sum(attempts.values()) == len(baseline), 'missing attempts')
    return stats, attempts, events


def run():
    frames = [source(i, False) for i in range(180)]
    repeated, baseline, _ = exercise(False, frames)
    with ExitStack() as stack:
        peers = {v: stack.enter_context(peer(v, scope)) for v, scope in SCOPES.items()}
        pids = {v: pid for v, (_, pid) in peers.items()}
        check(len(set(pids.values()) | {os.getpid()}) == 5, 'process isolation')
        stats, attempts, events = distribute({v: s for v, (s, _) in peers.items()},
                                             frames, baseline)
    totals = sum(stats.values(), Counter())
    for codec, counts in stats.items():
        check(counts['shared_p_packets'] and counts['shared_anchors']
              and counts['isolated_repairs'] == counts['lost'] == counts['withdrawals'] == 2
              and counts['encodes'] < repeated['codecs'][codec]['encodes'], codec)
    check(totals['sent_bytes'] == repeated['sent_bytes'], 'payload total')
    return dict(pyav=av.__version__, transport='TCP 127.0.0.1', frames=len(frames),
                receiver_pids=pids, attempts=attempts, codecs=stats, totals=totals,
                local_unshared=repeated, encodes_saved=repeated['encodes']-totals['encodes'],
                events=events)


if __name__ == '__main__':
    result = json.dumps(run(), indent=2, allow_nan=False)
    Path('/tmp/opencode/ov-dl.json').write_text(result+'\n')
    print(result)
