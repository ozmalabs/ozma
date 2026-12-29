"""BO/BP: synchronous one-picture regional competition. See ONLINE.md."""

import json
import math
import argparse
import secrets
import zlib
from collections import Counter
from dataclasses import dataclass, field
from fractions import Fraction
from pathlib import Path
from statistics import median
from time import perf_counter

import av

from competition import (CODECS, H, LENGTH, OPTIONS, RECT, W, check, display,
                         expect, join, source)


ALL = frozenset(CODECS) | {'exact'}
BUDGET_MS = 100
LOW_DELAY = {
    'avc': {'tune': 'zerolatency'},
    'hevc': {'tune': 'zerolatency', 'preset': 'veryfast',
             'x265-params': 'pools=none:frame-threads=1:log-level=error:repeat-headers=1'},
    'av1': {'lag-in-frames': '0'},
}


def psnr(ref, actual):
    if ref == actual:
        return math.inf
    error = sum((a-b)**2 for a, b in zip(ref, actual, strict=True))
    return 10*math.log10(255**2 * len(ref) / error)


def patch(prev, data):
    x, y, w, h = 0, 0, W, H
    if prev is not None:
        if prev == data:
            return RECT.pack(0, 0, 0, 0)
        diff = [i for i, (a, b) in enumerate(zip(prev, data)) if a != b]
        x = min(i % W for i in diff)
        y = diff[0] // W
        w = max(i % W for i in diff) - x + 1
        h = diff[-1] // W - y + 1
    raw = b''.join(data[r*W+x:r*W+x+w] for r in range(y, y+h))
    return RECT.pack(x, y, w, h) + zlib.compress(raw)


class Decoder:
    def __init__(self, name):
        self.ctx = self.canvas = None
        if name != 'exact':
            self.ctx = av.CodecContext.create(CODECS[name][1], 'r')
            self.ctx.thread_count = 1

    def read(self, payload):
        if self.ctx is None:
            x, y, w, h = RECT.unpack_from(payload)
            if self.canvas is None:
                check((x, y, w, h) == (0, 0, W, H), 'missing refresh')
                self.canvas = bytearray(W*H)
            check(x+w <= W and y+h <= H, 'bounds')
            data = zlib.decompress(payload[RECT.size:]) if w else b''
            check(len(data) == w*h, 'patch length')
            for row in range(h):
                pos = (y+row)*W+x
                self.canvas[pos:pos+w] = data[row*w:(row+1)*w]
            return bytes(self.canvas)
        frame, = self.ctx.decode(av.Packet(payload))
        check((frame.width, frame.height) == (W, H), 'dimensions')
        plane = frame.planes[0]
        raw, stride = bytes(plane), plane.line_size
        return b''.join(raw[i*stride:i*stride+W] for i in range(H))


class Stream:
    """Only selected streams survive to compete on the next picture."""
    def __init__(self, mode):
        self.mode = mode
        name, crf = mode
        self.shadow = Decoder(name)
        self.encoder = self.prev = None
        self.position = 0
        if name != 'exact':
            codec, _, options = CODECS[name]
            ctx = self.encoder = av.CodecContext.create(codec, 'w')
            ctx.width, ctx.height, ctx.pix_fmt = W, H, 'yuv420p'
            ctx.thread_count, ctx.bit_rate, ctx.max_b_frames = 1, 0, 0
            ctx.time_base, ctx.framerate = Fraction(1, 30), Fraction(30)
            ctx.options = options | LOW_DELAY[name] | {'crf': str(crf)}
            ctx.open()
            check(not ctx.options, ctx.options)

    def push(self, data):
        if self.encoder is None:
            payload = patch(self.prev, data)
            self.prev = data
            independent = self.position == 0
        else:
            frame = av.VideoFrame(W, H, 'yuv420p')
            frame.pts = self.position
            frame.planes[0].update(data)
            for p in frame.planes[1:]:
                p.update(bytes([128])*p.buffer_size)
            packet, = self.encoder.encode(frame)
            independent = packet.is_keyframe
            check(packet.pts == self.position and (self.position or independent), 'delay')
            payload = bytes(packet)
        self.position += 1
        pixels = self.shadow.read(payload)
        db = psnr(data, pixels)
        check(self.encoder is not None or pixels == data, 'exact mismatch')
        return Candidate(self, payload, pixels, db, independent)


@dataclass(frozen=True, eq=False)
class Candidate:
    stream: Stream
    payload: bytes
    pixels: bytes
    db: float
    independent: bool

    @property
    def size(self):
        return LENGTH.size + len(self.payload)


@dataclass
class Viewer:
    scope: str
    modes: frozenset
    floor: float
    token: bytes = field(default_factory=lambda: secrets.token_bytes(32))
    history: dict = field(default_factory=dict)


class Online:
    def __init__(self, clock=perf_counter, bounded=False):
        self.clock = clock
        self.bounded = bounded
        self.viewers = {}
        self.stats = Counter()
        self.seq = -1
        self.pending = {}
        self.cache = {}
        self.pictures = {}

    def grant(self, viewer, scope, modes=ALL, floor=32):
        if viewer in self.viewers or len(self.viewers) >= 4:
            raise BufferError('viewer slots')
        v = self.viewers[viewer] = Viewer(scope, frozenset(modes), floor)
        return v.token

    def revoke(self, viewer):
        scope = self.viewers.pop(viewer).scope
        self.pending.pop(viewer, None)
        if not any(v.scope == scope for v in self.viewers.values()):
            self.pictures.pop(scope, None)
            self.cache = {k: o for k, o in self.cache.items() if k[0] != scope}

    def authenticate(self, viewer, token, scope):
        v = self.viewers.get(viewer)
        if not v or not secrets.compare_digest(v.token, token) or scope != v.scope:
            raise PermissionError(viewer)
        return v

    def begin(self, seq, pictures, deadline):
        # Trusted producer binds a single immutable input per scope for this tick.
        check(seq == self.seq+1 and math.isfinite(deadline), 'clock or sequence')
        for tiles, ui in pictures.values():
            check(ui in (0, 1) and len(tiles) == 2 and
                  all(type(t) is bytes and len(t) == W*H for t in tiles), 'input')
        self.pending.clear()
        self.cache = {}
        self.seq, self.deadline = seq, deadline
        self.pictures = {s: (tuple(tiles), ui) for s, (tiles, ui) in pictures.items()}
        for v in self.viewers.values():
            if any(last != seq-1 for last, _, _ in v.history.values()):
                v.history.clear()

    def on_time(self):
        if self.clock() >= self.deadline:
            raise TimeoutError('picture expired')

    def plan(self, viewer, token, scope):
        v = self.authenticate(viewer, token, scope)
        if viewer in self.pending or any(last == self.seq for last, _, _ in v.history.values()):
            raise PermissionError('duplicate')
        tiles, ui = self.pictures[scope]
        winners = []
        for j, data in enumerate(tiles):
            choices = []
            prev = v.history[j][1] if j in v.history else None
            modes = OPTIONS
            if self.bounded and j != ui:
                # Keep a verified incumbent. Challenge it periodically with
                # one alternative, rotating through the available providers.
                options = [m for m in OPTIONS if m[0] in v.modes and m[0] != 'exact']
                incumbent = prev.mode if prev and prev.mode in options else ('avc', 24)
                modes = [incumbent] if incumbent in options else options[:1]
                if options and self.seq % 6 == 0 and self.deadline-self.clock() > .008:
                    challenger = options[(self.seq//6) % len(options)]
                    if challenger not in modes:
                        modes.append(challenger)
                modes.append(('exact',0))
            for mode in modes:
                name, _ = mode
                if self.bounded and choices and name=='exact':
                    break
                if name not in v.modes or (j == ui and name != 'exact'):
                    continue
                self.on_time()
                base = prev if prev and prev.mode == mode else None
                key = scope, j, mode, base
                if key in self.cache:
                    self.stats['candidate_hits'] += 1
                else:
                    self.cache[key] = (base or Stream(mode)).push(data)
                    self.stats['encodes_'+name] += 1
                out = self.cache[key]
                if out.db >= (math.inf if j == ui else v.floor):
                    choices.append(out)
                else:
                    self.stats['quality_rejections'] += 1
            if not choices:
                raise ValueError('quality or capability')
            winners.append(min(choices, key=lambda o: o.size))
        self.on_time()
        ticket = object()
        self.pending[viewer] = ticket, winners
        return ticket

    def deliver(self, viewer, token, scope, ticket):
        v = self.authenticate(viewer, token, scope)
        if viewer not in self.pending or self.pending[viewer][0] is not ticket:
            raise PermissionError('invalid ticket')
        _, winners = self.pending.pop(viewer)
        old, v.history = v.history, {}  # failure invalidates even partially advanced decoders
        self.on_time()
        tiles, ui = self.pictures[scope]
        history, decoded = {}, []
        for j, out in enumerate(winners):
            stream = out.stream
            if stream.position == 1:
                decoder = Decoder(stream.mode[0])
            else:
                last, prior, decoder = old[j]
                check(last == self.seq-1 and prior is stream, 'reference discontinuity')
            pixels = decoder.read(out.payload)
            check(pixels == out.pixels and stream.mode[0] in v.modes, 'receiver mismatch')
            check(pixels == tiles[j] if j == ui else out.db >= v.floor, 'quality')
            decoded.append(pixels)
            history[j] = self.seq, stream, decoder
        picture, = join([[p] for p in decoded])
        self.on_time()
        v.history = history
        return winners, picture


def probes():
    now = [0]
    pool = Online(lambda: now[0])
    a = ('a', pool.grant('a', 'main'), 'main')
    b = ('b', pool.grant('b', 'main'), 'main')
    c = ('c', pool.grant('c', 'main', {'exact', 'avc'}, 100), 'main')
    d = ('d', pool.grant('d', 'private'), 'private')
    expect(BufferError, pool.grant, 'e', 'main')
    inputs = ((source(0, True), source(0, False)), 0)
    pictures = dict(main=inputs, private=inputs)
    pool.begin(0, pictures, 1)
    expect(PermissionError, pool.plan, 'a', b[1], 'main')
    expect(PermissionError, pool.plan, 'a', a[1], 'private')
    ta, tb, td = map(lambda args: pool.plan(*args), (a, b, d))
    expect(PermissionError, pool.deliver, *d, ta)
    expect(PermissionError, pool.deliver, *b, ta)
    expect(PermissionError, pool.deliver, 'a', b[1], 'main', ta)
    pool.revoke('b')
    expect(PermissionError, pool.deliver, *b, tb)
    new = ('b', pool.grant('b', 'main'), 'main')
    expect(PermissionError, pool.plan, *b)
    expect(PermissionError, pool.deliver, *new, tb)
    pool.deliver(*a, ta)
    expect(PermissionError, pool.deliver, *a, ta)
    pool.deliver(*new, pool.plan(*new))
    check(pool.deliver(*c, pool.plan(*c))[0][1].db == math.inf, 'quality fallback')
    now[0] = 1
    expect(TimeoutError, pool.deliver, *d, td)
    pool.revoke('d')
    check('private' not in pool.pictures and all(k[0] == 'main' for k in pool.cache), 'eviction')
    e = ('e', pool.grant('e', 'main', {'avc'}), 'main')
    pool.begin(1, pictures, 2)
    expect(ValueError, pool.plan, *e)
    pool.deliver(*a, pool.plan(*a))
    late = pool.plan(*new)
    now[0] = 2
    expect(TimeoutError, pool.deliver, *new, late)
    expect(TimeoutError, pool.plan, *c)
    pool.begin(2, pictures, 3)
    continued = pool.deliver(*a, pool.plan(*a))[0]
    fresh = pool.deliver(*new, pool.plan(*new))[0]
    check(continued[0].stream.position == 3 and all(o.stream.position == 1 for o in fresh),
          'independent recovery')


def run(bounded=False, frames=36):
    probes()
    pool = Online(bounded=bounded)
    auth = {v: (v, pool.grant(v, scope, modes, floor), scope)
            for v, scope, modes, floor in [('a', 'main', ALL, 32), ('b', 'main', ALL, 32),
                                           ('c', 'main', {'avc', 'exact'}, 35),
                                           ('d', 'private', ALL, 32)]}
    rows = []
    pool.stats['viewer_deadline_drops'] = 0
    for t in range(frames):
        ui = (t//9) % 2
        tiles = tuple(source(t, j == ui) for j in range(2))
        start = perf_counter()
        pool.begin(t, dict(main=(tiles, ui), private=(tiles, ui)), start+BUDGET_MS/1000)
        received = {}
        for v, args in auth.items():
            try:
                received[v] = pool.deliver(*args, pool.plan(*args))
            except TimeoutError:
                pool.stats['viewer_deadline_drops'] += 1
        elapsed = (perf_counter()-start)*1000
        viewers = {}
        unique = set()
        ref, = join([[p] for p in tiles])
        for v, (outputs, picture) in received.items():
            for j, o in enumerate(outputs):
                pool.stats['delivered_bytes'] += o.size
                if o in unique:
                    pool.stats['shared_winners'] += 1
                    pool.stats['reused_bytes'] += o.size
                unique.add(o)
                if not o.independent:
                    pool.stats['dependent_'+o.stream.mode[0]] += 1
                for other in viewers:
                    check(pool.viewers[v].history[j][2] is not pool.viewers[other].history[j][2],
                          'shared receiver')
                    if v == 'd':
                        check(o is not received[other][0][j], 'scope leak')
            viewers[v] = dict(modes=[o.stream.mode for o in outputs],
                              positions=[o.stream.position for o in outputs],
                              bytes=sum(o.size for o in outputs), ui_exact=True,
                              motion_db=display(outputs[1-ui].db), picture_db=display(psnr(ref, picture)))
        rows.append(dict(seq=t, ui=ui, ms=round(elapsed, 3), viewers=viewers))
    times = sorted(row['ms'] for row in rows)
    check(pool.stats['shared_winners'] and (bounded or pool.stats['quality_rejections']) and
          any(pool.stats['dependent_'+name] for name in CODECS), 'insufficient coverage')
    return dict(pyav=av.__version__, budget_ms=BUDGET_MS, stats=pool.stats,
                median_ms=round(median(times), 3), p95_ms=times[math.ceil(.95*len(times))-1],
                max_ms=max(times), over_30fps_budget=sum(ms > 1000/30 for ms in times),
                pictures=rows)


if __name__ == '__main__':
    parser=argparse.ArgumentParser()
    parser.add_argument('--bounded',action='store_true')
    parser.add_argument('--frames',type=int,default=36,choices=range(36,2401),metavar='36..2400')
    args=parser.parse_args()
    result = run(args.bounded,args.frames)
    name='ov-online-bounded' if args.bounded else 'ov-online-results'
    Path(f'/tmp/opencode/{name}.json').write_text(json.dumps(result, indent=2)+'\n')
    print({k: v for k, v in result.items() if k != 'pictures'})
