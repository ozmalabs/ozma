# SPDX-License-Identifier: AGPL-3.0-only
"""Stream a bounded regional reconstruction into one fragmented MP4."""
import subprocess
import tempfile
import threading
from collections.abc import Iterable


_FRAME = 1920 * 1080 * 4
_LIMIT = 16 * 1024 * 1024
_SECONDS = 30
_ENCODERS = {
    'avc': ['-c:v', 'libx264', '-preset', 'veryfast', '-crf', '20',
            '-tune', 'zerolatency'],
    'hevc': ['-c:v', 'libx265', '-preset', 'veryfast', '-crf', '23',
             '-tune', 'zerolatency', '-tag:v', 'hvc1', '-x265-params',
             'pools=none:frame-threads=1:log-level=error'],
    'av1': ['-c:v', 'libaom-av1', '-cpu-used', '8', '-lag-in-frames', '0',
            '-crf', '28', '-b:v', '0'],
}


def encode(frames: Iterable[bytes], codec: str, count: int, *, ticks=None) -> bytes:
    """Encode opaque RGBA frames at 30 fps or at the supplied 60 Hz source ticks.

    The watchdog bounds FFmpeg, including blocked pipe writes. The caller
    must bound any blocking work inside its own iterator.
    """
    if not isinstance(codec, str) or codec not in _ENCODERS:
        raise ValueError('unsupported codec')
    if type(count) is not int or not 16 <= count <= 60:
        raise ValueError('expected 16 to 60 frames')
    filters = 'scale=640:360:flags=area'
    rate='30'
    if ticks is not None:
        if (not isinstance(ticks,(list,tuple)) or len(ticks)!=count or
                any(type(t) is not int or not 0<t<2**64 for t in ticks) or
                any(a>=b for a,b in zip(ticks,ticks[1:])) or ticks[-1]-ticks[0]>3600):
            raise ValueError('invalid source ticks')
        rate='60'
        pts='+'.join(f'{b-a}*gte(N\\,{i})' for i,(a,b) in enumerate(zip(ticks,ticks[1:]),1))
        filters+=',setpts='+pts
    command = [
        'ffmpeg', '-nostdin', '-v', 'error', '-xerror', '-progress', 'pipe:2',
        '-filter_threads', '1', '-threads', '1', '-protocol_whitelist', 'pipe',
        '-f', 'rawvideo', '-pixel_format', 'rgba', '-video_size', '1920x1080',
        '-framerate', rate, '-i', 'pipe:0', '-vf', filters, '-enc_time_base', '1:'+rate,
        '-pix_fmt', 'yuv420p', '-fps_mode', 'passthrough', *_ENCODERS[codec],
        '-threads', '1', '-g', '15', '-fs', str(_LIMIT),
        '-movflags', '+frag_keyframe+delay_moov', '-f', 'mp4', 'pipe:1',
    ]
    # Seekable backing files avoid pipe backpressure while feeding full HD
    # frames. Only the bounded finished clip is loaded into Python memory.
    with tempfile.TemporaryFile() as output, tempfile.TemporaryFile() as log, \
            subprocess.Popen(command, stdin=subprocess.PIPE, stdout=output, stderr=log) as proc:
        expired = threading.Event()

        def expire():
            expired.set()
            proc.kill()

        timer = threading.Timer(_SECONDS, expire)
        timer.start()
        try:
            with proc.stdin as stream:
                seen = 0
                for frame in frames:
                    if seen == count:
                        raise ValueError('too many frames')
                    if not isinstance(frame, (bytes, bytearray, memoryview)):
                        raise ValueError('expected packed 1920x1080 RGBA')
                    with memoryview(frame) as view:
                        if not view.c_contiguous or view.nbytes != _FRAME:
                            raise ValueError('expected packed 1920x1080 RGBA')
                        stream.write(view)
                    seen += 1
                    del frame
                if seen != count:
                    raise ValueError('too few frames')
            proc.wait()
        except BrokenPipeError:
            # An early encoder exit can close stdin before the last write.
            # Preserve its diagnostics, or propagate an iterator's own error.
            if proc.poll() is None:
                raise
            if not proc.returncode:
                raise ValueError('encoder closed input early')
        finally:
            timer.cancel()
            timer.join()
            if proc.poll() is None:
                proc.kill()
            if expired.is_set():
                raise subprocess.TimeoutExpired(command, _SECONDS)

        log.seek(0)
        progress = log.read(65536)
        if proc.returncode:
            raise subprocess.CalledProcessError(proc.returncode, command, stderr=progress)
        output.seek(0)
        body = output.read(_LIMIT + 1)
        if (not 0 < len(body) <= _LIMIT or not progress.endswith(b'progress=end\n')
                or f'frame={count}'.encode() not in progress.splitlines()):
            raise ValueError('incomplete or oversized regional encode')
        return body
