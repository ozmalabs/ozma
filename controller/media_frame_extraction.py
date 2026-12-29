# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Optional host-side reader for reviewed temporal artwork. Linux, software only."""
from datetime import datetime, timezone
from decimal import Decimal
from io import BytesIO, FileIO
import json
import os
from pathlib import Path
import stat
from tempfile import TemporaryDirectory
from threading import Lock
from time import monotonic

from PIL import Image

from .media_presentation import _preview
from .routing.probe import ProbeError, parse_ffprobe_document, run_bounded_output


MAX_BYTES = 16 * 1024**2
MAX_MS = 30_000
MAX_FRAMES = 900
_busy = Lock()


def _snapshot(source):
    if type(source) is bytes:
        return source if 0 < len(source) <= MAX_BYTES else None
    # Only the host opens and verifies local fixtures. Never open a supplied name.
    if type(source) is FileIO and source.mode == 'rb':
        fd = source.fileno()
        info = os.fstat(fd)
        if stat.S_ISREG(info.st_mode) and 0 < info.st_size <= MAX_BYTES:
            data = os.pread(fd, info.st_size + 1, 0)
            if len(data) == info.st_size:
                return data
    return None


def _run(binary, args, deadline, limit):
    remaining = deadline - monotonic()
    if remaining <= 0:
        raise ProbeError('Preview deadline exceeded')
    return run_bounded_output([
        '/usr/bin/env', '-i', 'LANG=C', 'OPENBLAS_NUM_THREADS=1',
        '/usr/bin/nice', '-n', '10', '/usr/bin/prlimit', '--cpu=3', '--as=1073741824',
        '--core=0', '--nofile=32', '--', '/usr/bin/' + binary,
        '-v', 'error', '-cpucount', '1', '-max_alloc', '67108864', *args,
    ], remaining, max_output_bytes=limit)


def _frame_index(doc, revision, at_ms):
    stream, = doc['streams']
    frames = doc['frames']
    if not 1 <= len(frames) <= MAX_FRAMES or stream['codec_name'] != 'ffv1':
        return None
    video = parse_ffprobe_document(doc, source_revision=revision,
                                   observed_at=datetime.now(timezone.utc)).video
    if (not video or video.hdr is not False or video.bit_depth != 8
            or not 0 < video.width <= 1920 or not 0 < video.height <= 1080):
        return None
    # Stream tags alone cannot qualify mixed or dynamically signalled content.
    for item in (stream, *frames):
        if (item.get('side_data_list') or item['pix_fmt'] != 'yuv420p'
                or item['width'] != video.width or item['height'] != video.height
                or item['color_transfer'] != 'bt709' or item['color_space'] != 'bt709'
                or item['color_primaries'] != 'bt709'):
            return None
    duration = Decimal(doc['format']['duration']) * 1000
    if not at_ms < duration <= MAX_MS:
        return None
    previous = -1
    selected = None
    for index, frame in enumerate(frames):
        pts = Decimal(frame['best_effort_timestamp_time']) * 1000
        if not previous < pts < duration or pts < 0:
            return None
        if pts <= at_ms:
            selected = index
        previous = pts
    return selected


def _extract(data, revision, at_ms, current, deadline):
    with TemporaryDirectory() as root:
        path = Path(root) / 'clip.mkv'
        path.write_bytes(data)
        # Force a self-contained demuxer and a single software decoder even
        # during probing. Neither command receives a host-provided locator.
        source = ['-protocol_whitelist', 'file', '-f', 'matroska', '-max_streams', '1',
                  '-codec_whitelist', 'ffv1', '-max_pixels', '2073600', '-threads', '1',
                  '-i', str(path)]
        doc = json.loads(_run('ffprobe', [*source, '-show_streams', '-show_frames',
                                          '-show_format', '-of', 'json'], deadline, 2 * 1024**2))
        index = _frame_index(doc, revision, at_ms)
        if index is None or not current():
            return None
        stream = doc['streams'][0]
        w, h = stream['width'], stream['height']
        scale = min(640 / w, 360 / h, 1)
        width, height = max(1, round(w * scale)), max(1, round(h * scale))
        size = width * height * 3
        pixels = _run('ffmpeg', [
            '-nostdin', '-xerror', '-hwaccel', 'none', '-c:v', 'ffv1', *source,
            '-map', '0:v:0', '-an', '-sn', '-dn', '-map_metadata', '-1',
            '-filter_threads', '1', '-vf', f'select=eq(n\\,{index}),'
            f'scale={width}:{height}',
            '-frames:v', '1', '-threads', '1', '-pix_fmt', 'rgb24', '-c:v', 'rawvideo',
            '-f', 'rawvideo', 'pipe:1',
        ], deadline, size)
    if len(pixels) != size:
        return None
    out = BytesIO()
    Image.frombytes('RGB', (width, height), pixels).save(out, 'PNG')
    preview = _preview(out.getvalue(), 'backdrop')
    return preview[0] if preview else None


class MediaFrameExtraction:
    """Pass ``authorize`` and ``read_asset`` to MediaPreviewAssets.

    All three trusted, synchronous callbacks receive its five arguments. The
    reviewed image revision must pin both clip revision and sample time;
    current_revision returns the live equivalent. read_source returns
    (bytes or host-owned verified open FileIO, integer milliseconds in clip).
    Callbacks must be bounded locally. Run on a worker; busy requests miss.
    """

    def __init__(self, *, authorize, current_revision, read_source):
        self._grant = authorize
        self._revision = current_revision
        self._read = read_source

    def authorize(self, scope, subject, chapter, image, revision):
        args = scope, subject, chapter, image, revision
        try:
            return (type(scope) is str and bool(scope.strip()) and type(revision) is str
                    and bool(revision.strip()) and self._grant(*args) is True
                    and self._revision(*args) == revision)
        except Exception:
            return False

    def read_asset(self, scope, subject, chapter, image, revision):
        args = scope, subject, chapter, image, revision
        if not _busy.acquire(blocking=False):
            return None
        try:
            deadline = monotonic() + 5

            def current():
                return self.authorize(*args) and monotonic() < deadline

            if not current():
                return None
            source, at_ms = self._read(*args)
            if type(at_ms) is not int or not 0 <= at_ms < MAX_MS:
                return None
            data = _snapshot(source)
            if not data or not data.startswith(b'\x1aE\xdf\xa3') or not current():
                return None
            png = _extract(data, revision, at_ms, current, deadline)
            return png if png and current() else None
        except Exception:
            # A failed provider or transform is a miss; never expose diagnostics.
            return None
        finally:
            _busy.release()
