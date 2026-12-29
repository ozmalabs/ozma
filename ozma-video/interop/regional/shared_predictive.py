"""DB: scoped fan-out of persistent predictive streams on one motion tile."""

import json
from collections import Counter
from dataclasses import dataclass
from pathlib import Path
from statistics import median
from time import perf_counter

import av

from competition import CODECS, check, expect, source
from online import psnr
from predictive import Receiver, Selector


@dataclass(frozen=True)
class Grant:
    scope: str
    codec: str
    floor: float = 32


class Fanout:
    """One pending batch. Only successful deliveries retain a sender reference."""

    def __init__(self, shared):
        self.shared = shared
        self.grants = {}
        self.history = {}
        self.pending = {}

    def withdraw(self, viewer):
        self.grants.pop(viewer, None)
        self.history.pop(viewer, None)
        self.pending.pop(viewer, None)

    def grant(self, viewer, grant):
        self.withdraw(viewer)
        self.grants[viewer] = grant

    def prepare(self, seq, data, refresh, stats):
        check(not self.pending, 'unfinished batch')
        groups = {}
        for viewer, grant in self.grants.items():
            # Object identity distinguishes diverged prediction chains even if
            # their most recent sequence numbers and modes are identical.
            prior = self.history.pop(viewer, None)
            key = grant, None if refresh else prior, None if self.shared else viewer
            groups.setdefault(key, []).append(viewer)
        tickets = {}
        for (grant, prior, _), viewers in groups.items():
            tx = prior or Selector()
            packet, winner = tx.choose(seq, data, [grant.codec], grant.floor)
            tx.acknowledge(packet, winner)
            stats['encodes'] += 1
            stats['encoded_bytes'] += len(packet.payload)
            if len(viewers) > 1:
                stats['shared_anchors' if packet.anchor else 'shared_p_packets'] += 1
            for viewer in viewers:
                ticket = tickets[viewer] = object()
                self.pending[viewer] = ticket, self.grants[viewer], tx, packet, winner
        return tickets

    def deliver(self, viewer, ticket, receive):
        pending = self.pending.get(viewer)
        if not pending or ticket is not pending[0] or self.grants.get(viewer) is not pending[1]:
            raise PermissionError('invalid delivery')
        _, grant, tx, packet, winner = self.pending.pop(viewer)
        check(packet.mode[0] == grant.codec and winner.db >= grant.floor, 'ineligible')
        decoded = receive(packet)
        if decoded is not None:
            check(decoded.yuv == winner.stream.shadow.yuv, 'YUV mismatch')
            self.history[viewer] = tx
        return packet, decoded


def exercise(shared, frames):
    pool = Fanout(shared)
    scopes = dict(a='main', b='main', c='main', d='private')
    receivers = {v: Receiver() for v in scopes}
    trace, events, times = {}, [], []
    stats = {name: Counter() for name in CODECS}
    stale = None
    for seq, data in enumerate(frames):
        start = perf_counter()
        tick = seq % 30
        codec = tuple(CODECS)[seq // 30 % len(CODECS)]
        counts = stats[codec]
        if tick == 0:
            for v, scope in scopes.items():
                pool.grant(v, Grant(scope, codec))
        if tick == 16:
            pool.grant('c', Grant(scopes['c'], codec))
        tickets = pool.prepare(seq, data, tick == 22, counts)
        def reject(v, token):
            expect(PermissionError, pool.deliver, v, token, receivers[v].accept)

        reject('d', tickets['a'])
        reject('b', tickets['a'])
        if tick == 12:
            stale = tickets.pop('c')
            pool.withdraw('c')
            receivers['c'] = Receiver()
            reject('c', stale)
            counts['withdrawals'] += 1
            events.append([seq, 'c', 'withdraw'])
        if tick == 16:
            reject('c', stale)
        check(('c' in tickets) == (not 12 <= tick < 16), 'withdrawal window')
        packets, contexts = {}, set()
        for v, ticket in sorted(tickets.items()):
            lost = v == 'b' and tick == 6
            rx = receivers[v]
            prior = rx.history
            packet, decoded = pool.deliver(v, ticket, (lambda _: None) if lost else rx.accept)
            reject(v, ticket)
            packets[v] = packet
            counts['sent_bytes'] += len(packet.payload)
            reason = ('start' if not seq else 'switch' if not tick else
                      'refresh' if tick == 22 else 'loss recovery' if v == 'b' and tick == 7 else
                      'regrant' if v == 'c' and tick == 16 else None)
            check(packet.anchor == bool(reason), (seq, v, reason))
            if lost:
                check(rx.history is prior and v not in pool.history, 'loss advanced history')
                events.append([seq, v, 'lost'])
                counts['lost'] += 1
                trace[seq, v] = packet, None
                continue
            if reason:
                events.append([seq, v, reason])
                check(not prior or decoded is not prior[1], 'anchor reused decoder')
                counts['anchors'] += 1
            else:
                check(decoded.kind == 'P' and decoded is prior[1], 'broken prediction')
                counts['p_frames'] += 1
            check(id(decoded.ctx) not in contexts, 'shared decoder')
            contexts.add(id(decoded.ctx))
            db = psnr(data, decoded.yuv[0])
            check(db >= pool.grants[v].floor, 'quality')
            counts['min_psnr_db'] = min(counts.get('min_psnr_db', db), db)
            counts['exact_yuv_matches'] += 1
            trace[seq, v] = packet, decoded.yuv
        for v, packet in packets.items():
            for other in packets:
                if other == v:
                    continue
                together = shared and 'd' not in (v, other) and (tick <= 6 or tick >= 22 or
                            (tick < 12 and 'b' not in (v, other)))
                check((packet is packets[other]) == together, (seq, v, other))
        times.append((perf_counter()-start)*1000)
    return dict(codecs=stats, encodes=sum(c['encodes'] for c in stats.values()),
                encoded_bytes=sum(c['encoded_bytes'] for c in stats.values()),
                sent_bytes=sum(c['sent_bytes'] for c in stats.values()),
                median_ms=median(times), p95_ms=sorted(times)[int(.95*len(times))-1],
                elapsed_ms=sum(times)), trace, events


def run():
    frames = [source(i, False) for i in range(180)]
    shared, trace, events = exercise(True, frames)
    repeated, baseline, transitions = exercise(False, frames)
    check(trace == baseline and events == transitions, 'baseline mismatch')
    check(shared['encodes'] < repeated['encodes'], 'no savings')
    return dict(pyav=av.__version__, frames=len(frames), viewers=4, shared=shared,
                repeated=repeated, encodes_saved=repeated['encodes']-shared['encodes'],
                identical_packet_attempts=len(trace), events=events)


if __name__ == '__main__':
    result = json.dumps(run(), indent=2, allow_nan=False)
    Path('/tmp/opencode/ov-db.json').write_text(result+'\n')
    print(result)
