# SPDX-License-Identifier: AGPL-3.0-only
"""Encode a single pass over live regional batches into independent fMP4s."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
from fractions import Fraction
from io import BytesIO

import av
from av.video.reformatter import VideoReformatter


_CLOCK = Fraction(1, 60)
_LIMIT = 16 * 1024 * 1024  # per rendition; retention policy is caller-owned
_ENCODERS = {
    'avc': ('libx264', {'preset': 'veryfast', 'crf': '20', 'tune': 'zerolatency'}),
    'hevc': ('libx265', {'preset': 'veryfast', 'crf': '23', 'tune': 'zerolatency',
                         'x265-params': 'pools=none:frame-threads=1:log-level=error'}),
    'av1': ('libaom-av1', {'cpu-used': '8', 'lag-in-frames': '0', 'crf': '28'}),
}


class _Encoder:
    def __init__(self, codec, stack):
        name, options = _ENCODERS[codec]
        self.output = BytesIO()
        self.container = stack.enter_context(av.open(
            self.output, 'w', format='mp4', options={
                'movflags': 'frag_keyframe+delay_moov', 'video_track_timescale': '60'}))
        self.stream = self.container.add_stream(name, rate=60, options=options.copy())
        ctx = self.stream.codec_context
        ctx.width, ctx.height, ctx.pix_fmt = 640, 360, 'yuv420p'
        ctx.time_base = self.stream.time_base = _CLOCK
        ctx.thread_count = 1
        ctx.gop_size = 15
        ctx.max_b_frames = 0
        if codec == 'hevc':
            ctx.codec_tag = 'hvc1'
        self.packets = 0
        self.payload = 0

    def push(self, source, pts):
        frame = None
        if source is not None:
            # PyAV may mutate frame metadata during encode. Give each worker
            # private planes while sharing the expensive scale/color conversion.
            frame = av.VideoFrame(640, 360, 'yuv420p')
            for dst, src in zip(frame.planes, source.planes):
                dst.update(src)
            frame.pts, frame.time_base = pts, _CLOCK
        for packet in self.stream.encode(frame):
            self.payload += packet.size
            if self.payload > _LIMIT:
                raise ValueError('oversized encode')
            self.container.mux(packet)
            self.packets += 1
            if self.output.tell() > _LIMIT:
                raise ValueError('oversized MP4')

    def result(self, count):
        body = self.output.getvalue()
        if self.packets != count or not 0 < len(body) <= _LIMIT:
            raise ValueError('incomplete or oversized MP4')
        return body


def encode_stream(frames, codecs, check):
    """Consume (uint64 tick, packed RGBA) pairs; MP4 time starts at tick zero.

    The caller owns timeouts for blocking input. Authorization checks run on
    the calling thread, including after finalization and before returning.
    """
    if (not isinstance(codecs, (list, tuple)) or not 1 <= len(codecs) <= len(_ENCODERS)
            or any(not isinstance(c, str) or c not in _ENCODERS for c in codecs)
            or len(set(codecs)) != len(codecs)):
        raise ValueError('expected distinct supported codecs')
    check()
    scale = VideoReformatter()
    raw = av.VideoFrame(1920, 1080, 'rgba')
    first = previous = None
    count = 0
    with ExitStack() as stack:
        encoders = {c: _Encoder(c, stack) for c in codecs}
        pool = stack.enter_context(ThreadPoolExecutor(max_workers=len(encoders)))

        def dispatch(frame, pts):
            # One frame in flight: a slow rendition backpressures the source.
            jobs = [pool.submit(e.push, frame, pts) for e in encoders.values()]
            for job in jobs:
                job.result()

        for tick, rgba in frames:
            check()
            if type(tick) is not int or not 0 <= tick < 2**64 or (
                    previous is not None and not 0 < tick - previous < 2**31):
                raise ValueError('invalid source tick or MP4 sample interval')
            if not isinstance(rgba, bytes) or len(rgba) != 1920 * 1080 * 4:
                raise ValueError('expected packed 1920x1080 RGBA')
            if first is None:
                first = tick
            previous = tick
            raw.planes[0].update(rgba)
            del rgba
            dispatch(scale.reformat(raw, 640, 360, 'yuv420p', interpolation='AREA'), tick - first)
            count += 1
            check()
        if not count:
            raise ValueError('empty stream')
        check()
        dispatch(None, None)
    outputs = {c: e.result(count) for c, e in encoders.items()}
    check()
    return outputs
