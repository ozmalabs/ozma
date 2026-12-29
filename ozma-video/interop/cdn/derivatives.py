# SPDX-License-Identifier: AGPL-3.0-only
"""Encode the fixed two-second origin fixture as a standalone fragmented MP4."""
import subprocess


_ENCODERS = {
    'avc': ['-c:v', 'libx264', '-crf', '23'],
    'hevc': ['-c:v', 'libx265', '-crf', '26', '-tag:v', 'hvc1',
             '-x265-params', 'pools=none:frame-threads=1:log-level=error'],
    'av1': ['-c:v', 'libaom-av1', '-cpu-used', '6', '-crf', '32', '-b:v', '0'],
}
_LIMIT = 1_000_000


def derive(parts: list[bytes], codec: str) -> bytes:
    """Take init.mp4, part1.m4s and part2.m4s in playback order."""
    if codec not in _ENCODERS:
        raise ValueError('unsupported codec')
    if len(parts) != 3 or not all(parts) or sum(map(len, parts)) > _LIMIT:
        raise ValueError('invalid fixture fragments')
    result = subprocess.run([
        'ffmpeg', '-nostdin', '-v', 'error', '-xerror', '-progress', 'pipe:2',
        '-filter_threads', '1', '-threads', '1', '-protocol_whitelist', 'pipe',
        '-f', 'mov', '-i', 'pipe:0', '-map', '0:v:0', '-map_metadata', '-1',
        '-vf', 'scale=160:90:flags=area', '-pix_fmt', 'yuv420p',
        '-fps_mode', 'passthrough', '-frames:v', '50', *_ENCODERS[codec],
        '-threads', '1', '-fs', str(_LIMIT), '-movflags', '+frag_keyframe+delay_moov',
        '-f', 'mp4', 'pipe:1',
    ], input=b''.join(parts), capture_output=True, timeout=5, check=True)
    # A clean EOF after just one segment can still produce a successful exit.
    if not 0 < len(result.stdout) <= _LIMIT or b'frame=50' not in result.stderr.splitlines():
        raise ValueError('incomplete or oversized derivative')
    return result.stdout
