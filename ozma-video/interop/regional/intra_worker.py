"""Persistent all-intra PyAV contexts for the Rust ov_candidates fixture."""
from fractions import Fraction
import struct
import sys
import av

W, H = 128, 96
ENC = ('libx264', 'libx265', 'libaom-av1')
DEC = ('h264', 'hevc', 'libdav1d')
OPTIONS = [dict(preset='veryfast', tune='zerolatency', **{'x264-params':'repeat-headers=1:annexb=1'}),
           dict(preset='veryfast', tune='zerolatency', **{'x265-params':'repeat-headers=1:info=0:pools=none:frame-threads=1:log-level=error'}),
           {'usage':'realtime', 'cpu-used':'8', 'lag-in-frames':'0'}]
encoders, decoders = {}, {}


def encode(i, data):
    if i not in encoders:
        ctx = av.CodecContext.create(ENC[i], 'w')
        ctx.width, ctx.height, ctx.pix_fmt = W, H, 'yuv444p'
        ctx.thread_count, ctx.gop_size, ctx.max_b_frames, ctx.bit_rate = 1, 1, 0, 0
        ctx.time_base = Fraction(1, 60)
        ctx.options = dict(OPTIONS[i], crf='18')
        ctx.open()
        assert not ctx.options
        encoders[i] = ctx
    frame = av.VideoFrame(W,H,'yuv444p')
    for n, plane in enumerate(frame.planes):
        plane.update(data[n*W*H:(n+1)*W*H])
    packet, = encoders[i].encode(frame)
    assert packet.is_keyframe
    return bytes(packet)


def decode(i, data, fresh):
    if fresh or i not in decoders:
        ctx = av.CodecContext.create(DEC[i], 'r')
        ctx.thread_count = 1
        ctx.open()
        if not fresh:
            decoders[i] = ctx
    else:
        ctx = decoders[i]
    frame, = ctx.decode(av.Packet(data))
    assert not frame.is_corrupt and frame.format.name == 'yuv444p' and (frame.width,frame.height)==(W,H)
    return b''.join(bytes(p)[y*p.line_size:y*p.line_size+W] for p in frame.planes for y in range(H))


while header := sys.stdin.buffer.read(6):
    op, index, size = struct.unpack('>BBI',header)
    assert size <= 1024*1024 and index < 3 and op <= 2
    payload = sys.stdin.buffer.read(size)
    assert len(payload) == size
    result = encode(index,payload) if op == 0 else decode(index,payload,op == 2)
    sys.stdout.buffer.write(struct.pack('>I',len(result))+result)
    sys.stdout.buffer.flush()
