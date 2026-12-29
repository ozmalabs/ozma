"""CQ: bounded one-tile prediction with an independent packet receiver."""

import json
import math
from collections import Counter
from dataclasses import dataclass
from pathlib import Path
from statistics import median
from time import perf_counter

import av

from competition import CODECS, H, W, check, expect, source
from online import Decoder, Stream, psnr


class Video(Decoder):
    def read(self, payload):
        frame, = self.ctx.decode(av.Packet(payload))
        check(not frame.is_corrupt and (frame.width, frame.height, frame.format.name)
              == (W, H, 'yuv420p'), 'invalid decode')
        self.key = frame.key_frame
        self.kind = av.video.frame.PictureType(frame.pict_type).name
        planes = []
        for plane in frame.planes:
            raw = memoryview(plane)
            planes.append(b''.join(raw[i*plane.line_size:i*plane.line_size+plane.width]
                                   for i in range(plane.height)))
        self.yuv = tuple(planes)
        return self.yuv[0]


@dataclass(frozen=True)
class Packet:
    seq: int
    generation: int
    mode: tuple
    anchor: bool
    payload: bytes


class Receiver:
    def __init__(self):
        self.last = -1
        self.history = None

    def accept(self, packet):
        prior, self.history = self.history, None
        identity = packet.generation, packet.mode
        if packet.seq <= self.last:
            raise ValueError('stale')
        if packet.anchor:
            if packet.generation != packet.seq:
                raise ValueError('invalid generation')
            decoder = Video(packet.mode[0])
        else:
            if not prior or packet.seq != self.last+1 or identity != prior[0]:
                raise ValueError('missing reference')
            decoder = prior[1]
        decoder.read(packet.payload)
        check(decoder.key == packet.anchor, 'incorrect anchor flag')
        self.last, self.history = packet.seq, (identity, decoder)
        return decoder


class Selector:
    def __init__(self):
        self.history = None
        self.encodes = Counter()
        self.rejected = 0

    def choose(self, seq, data, allowed, floor):
        prior, self.history = self.history, None
        if prior and prior[0] != seq-1:
            prior = None
        modes = [(name, 24) for name in CODECS if name in allowed]
        if prior and prior[2].mode in modes:
            incumbent = prior[2].mode
            others = [m for m in modes if m != incumbent]
            modes = [incumbent]
            if others and seq % 5 == 0:
                modes.append(others[(seq//5) % len(others)])
        best = None
        for mode in modes[:2]:
            if prior and prior[2].mode == mode:
                _, generation, stream = prior
            else:
                generation, stream = seq, Stream(mode)
                stream.shadow = Video(mode[0])
            candidate = stream.push(data)
            self.encodes[mode[0]] += 1
            check(candidate.independent == stream.shadow.key, 'encoder key flag')
            if candidate.db < floor:
                self.rejected += 1
                continue
            if best is None or candidate.size < best[0].size:
                best = candidate, generation
        if best is None:
            raise ValueError('no eligible packet')
        winner, generation = best
        if winner.independent:
            generation = seq
        return Packet(seq, generation, winner.stream.mode, winner.independent,
                      winner.payload), winner

    def acknowledge(self, packet, winner):
        self.history = packet.seq, packet.generation, winner.stream


def probes():
    tx, rx = Selector(), Receiver()
    for i in range(3):
        packet, winner = tx.choose(i, source(i, False), ['avc'], 32)
        tx.acknowledge(packet, winner)
        if i == 0:
            rx.accept(packet)
    check(not packet.anchor, 'gap probe needs prediction')
    expect(ValueError, rx.accept, packet)
    expect(ValueError, tx.choose, 3, source(3, False), ['avc'], 100)
    packet, winner = tx.choose(4, source(4, False), ['avc'], 32)
    check(packet.anchor and rx.accept(packet).yuv == winner.stream.shadow.yuv,
          'recovery after rejection')


def run():
    probes()
    tx, rx = Selector(), Receiver()
    stats = {name: Counter() for name in CODECS}
    quality = {name: [] for name in CODECS}
    times, events = [], []
    last = None
    for seq in range(180):
        data = source(seq, False)
        # A capability change exercises each codec; reopen competition next tick.
        allowed = [tuple(CODECS)[seq//30 % 3]] if seq % 30 == 0 else CODECS
        start = perf_counter()
        packet, winner = tx.choose(seq, data, allowed, 32)
        name = packet.mode[0]
        counts = stats[name]
        counts['sent_bytes'] += len(packet.payload)
        if seq % 30 == 15:
            counts['lost'] += 1
            events.append([seq, name, 'lost'])
            continue  # no acknowledgment; leave receiver at its old reference
        reason = ('start' if last is None else 'loss' if last.seq != seq-1 else
                  'switch' if last.mode != packet.mode else None)
        if reason:
            check(packet.anchor, 'dependent restart')
        decoded = rx.accept(packet)
        check(decoded.yuv == winner.stream.shadow.yuv, 'YUV mismatch')
        db = psnr(data, decoded.yuv[0])
        check(db == winner.db and db >= 32, 'receiver quality')
        tx.acknowledge(packet, winner)
        times.append((perf_counter()-start)*1000)
        quality[name].append(db)
        counts['exact_yuv_matches'] += 1
        if packet.anchor:
            counts['fresh_decoder_anchors'] += 1
            events.append([seq, name, reason or 'key'])
        else:
            check(decoded.kind == 'P', decoded.kind)
            counts['p_frames'] += 1
            counts['p_bytes'] += len(packet.payload)
        last = packet
    for name, counts in stats.items():
        check(counts['p_frames'] and counts['fresh_decoder_anchors'], name)
        counts['min_psnr_db'] = min(quality[name])
        counts['median_psnr_db'] = median(quality[name])
    check(sum(e[2] == 'loss' for e in events) == 6 and
          any(e[2] == 'switch' for e in events), 'restart coverage')
    return dict(pyav=av.__version__, frames=180, delivered=len(times), codecs=stats,
                encodes=tx.encodes, quality_rejections=tx.rejected, events=events,
                median_ms=median(times), p95_ms=sorted(times)[math.ceil(.95*len(times))-1],
                max_ms=max(times), over_30fps_budget=sum(t > 1000/30 for t in times))


if __name__ == '__main__':
    result = json.dumps(run(), indent=2, allow_nan=False)
    Path('/tmp/opencode/ov-cq.json').write_text(result+'\n')
    print(result)
