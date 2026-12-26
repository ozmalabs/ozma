# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Picture evidence and optional offline sampling of trusted local media."""

from __future__ import annotations

import hashlib
import json
import math
import os
from pathlib import Path
import re
from tempfile import NamedTemporaryFile

if __package__:
    from .routing.probe import ProbeError, run_bounded_output
else:
    from routing.probe import ProbeError, run_bounded_output


def _key(value):
    return re.sub('[ _.-]', '', value.casefold()) if isinstance(value, str) else ''


def _fields(value):
    return {_key(k): v for k, v in value.items()} if isinstance(value, dict) else {}


def _rows(value):
    if isinstance(value, dict):
        value = [value]
    return [_fields(v) for v in value if isinstance(v, dict)] if isinstance(value, list) else []


def _number(*values):
    for value in values:
        if isinstance(value, bool) or not isinstance(value, (float, int, str)):
            continue
        try:
            if isinstance(value, str) and '/' in value:
                a, b = value.split('/', 1)
                n = float(a) / float(b)
            else:
                n = float(value)
            if 0 < n < 1e15:
                return int(n) if n.is_integer() else n
        except (ValueError, OverflowError, ZeroDivisionError):
            pass
    return None


def _video(root):
    result = _fields(root.get('result')) or root
    item = _fields(result.get('item') or result.get('nowplayingitem') or result.get('moviedetails')
                   or result.get('episodedetails')) or result
    sources = _rows(item.get('mediasources'))
    source = next((s for s in sources if s.get('id') == root.get('mediasourceid')),
                  sources[0] if sources else {})
    streams = _rows(source.get('mediastreams') or item.get('mediastreams') or item.get('streams'))
    videos = [s for s in streams if _key(s.get('codectype') or s.get('type')) == 'video'
              and not _fields(s.get('disposition')).get('attachedpic') and not s.get('isattachedpic')]
    details = _fields(item.get('streamdetails'))
    videos = videos or _rows(details.get('video') or result.get('currentvideostream') or item.get('video'))
    stream = next((s for s in videos if s.get('isdefault') or _fields(s.get('disposition')).get('default')),
                  videos[0] if videos else {})
    data = {**_fields(item.get('format')), **item, **source, **stream}
    if streams and not videos:
        data.pop('codec', None)
    return item, data


def _range(data, sides):
    labels = {_key(data.get(k)) for k in ('dynamicrange', 'videorangetype', 'videorange',
                                          'hdrtype', 'hdrformat', 'hdr')}
    types = [_key(s.get('sidedatatype')) for s in sides]
    if (labels & {'dv', 'dovi', 'dolbyvision', 'doviwithhdr10', 'doviwithhdr10plus',
                  'doviwithhlg', 'doviwithsdr'} or _number(data.get('dvprofile'))
            or any('dovi' in t or 'dolbyvision' in t for t in types)):
        return 'dolby_vision', 'metadata'
    if labels & {'hdr10plus', 'hdr10+'} or any('209440' in t or 'hdr10+' in t for t in types):
        return 'hdr10plus', 'metadata'
    transfer = _key(str(data.get('colortransfer') or data.get('transfercharacteristics') or data.get('transfer')))
    pq = transfer in {'pq', 'smpte2084', 'smptest2084', 'st2084', '16'}
    hlg = transfer in {'aribstdb67', 'hlg', '18'}
    sdr = transfer in {'bt709', 'gamma22', 'gamma28', 'smpte170m', 'smpte240m', 'iec6196621', 'srgb'}
    static = (any('masteringdisplay' in t or 'contentlight' in t for t in types)
              or _number(data.get('maxcll'), data.get('maxfall'), data.get('masteringpeaknits')))
    claims = labels & {'hdr10', 'hlg', 'sdr'}
    if pq:
        claims.add('hdr10')
    if hlg:
        claims.add('hlg')
    if sdr:
        claims.add('sdr')
    if len(claims) > 1 or ('sdr' in claims and ('hdr' in labels or static or data.get('hdr') is True)):
        return 'unknown', 'conflicting'
    if claims:
        value = claims.pop()
        # PQ alone cannot establish HDR10 conformance or exclude dynamic metadata.
        return value, 'metadata' if value in labels else 'transfer_inferred'
    return 'unknown', 'insufficient'


_KINDS = {'movie', 'episode', 'sport', 'animation', 'game', 'desktop', 'dashboard', 'music'}
_CODECS = {'h264', 'hevc', 'av1', 'vp8', 'vp9', 'mpeg2video', 'mpeg4', 'mjpeg', 'ffv1',
           'vc1', 'rawvideo', 'prores', 'theora', 'vvc', 'wmv3'}


def describe(metadata: dict) -> dict:
    """Return allowlisted picture fields. Bitrate is in bps; missing numbers are None."""
    root = _fields(metadata)
    item, data = _video(root)
    sides = _rows(data.get('sidedatalist'))
    for frame in _rows(root.get('frames')):
        if frame.get('streamindex') == data.get('index') and frame.get('mediatype', 'video') == 'video':
            sides.extend(_rows(frame.get('sidedatalist')))
    dynamic_range, basis = _range(data, sides)
    genres = item.get('genres') or item.get('genre') or []
    genres = {_key(g) for g in (genres if isinstance(genres, list) else [genres])}
    kind = _key(item.get('kind') or item.get('contentkind') or item.get('contenttype'))
    if not kind:
        if genres & {'sports', 'sport'}:
            kind = 'sport'
        elif 'animation' in genres:
            kind = 'animation'
        else:
            kind = _key(item.get('type') or item.get('mediatype') or item.get('dbtype'))
            if not kind and 'moviedetails' in _fields(root.get('result')):
                kind = 'movie'
            if not kind and 'episodedetails' in _fields(root.get('result')):
                kind = 'episode'
    kind = {'sports': 'sport', 'audio': 'music', 'song': 'music', 'musicvideo': 'music'}.get(kind, kind)
    codec = _key(data.get('codecname') or data.get('codec'))
    codec = {'h265': 'hevc', 'avc': 'h264', 'avc1': 'h264', 'av01': 'av1'}.get(codec, codec)

    def number(*keys):
        return _number(*(data.get(k) for k in keys))

    def light(*keys):
        return number(*keys) or _number(*(s.get(k) for s in sides for k in keys))

    return {
        'dynamic_range': dynamic_range, 'dynamic_range_basis': basis,
        'kind': kind if kind in _KINDS else 'unknown',
        'fps': number('fps', 'avgframerate', 'averageframerate', 'framerate', 'realframerate', 'rframerate'),
        'width': number('width'), 'height': number('height'),
        'codec': codec if codec in _CODECS else None,
        'bitrate': number('bitrate', 'bitratebps'), 'bit_depth': number('bitdepth', 'bitspersample', 'bitsperrawsample'),
        'max_cll': light('maxcll', 'maxcontent', 'maxcontentlightlevel'),
        'max_fall': light('maxfall', 'maxaverage', 'maxframeaveragelightlevel'),
        'mastering_peak_nits': light('masteringpeaknits', 'maxluminance', 'masteringdisplaymaxluminance'),
        'duration_s': number('durations', 'duration') or (number('runtimeticks') or 0) / 1e7 or None,
    }


_W, _H, _RATE = 64, 36, 3
_SIZE = _W * _H
_WINDOW, _COUNT = 8, 6
_INPUT = ['-v', 'error', '-protocol_whitelist', 'file', '-threads', '1']


def _bars(frame):
    # Fraction of the picture occupied by symmetric dark rows; ignore black frames.
    if sum(frame) < 16 * _SIZE:
        return 0
    for i in range(_H // 3):
        top, bottom = i * _W, (_H - i - 1) * _W
        if max(sum(frame[top:top + _W]), sum(frame[bottom:bottom + _W])) > 10 * _W:
            return 2 * i / _H
    return 0


def _scenes(raw, start, length):
    previous = None
    first = count = 0
    luma = motion = bars = 0.0

    def scene(end):
        return {'start_s': start + first / _RATE, 'end_s': start + end,
                'luma': luma / count, 'motion': motion / max(count - 1, 1),
                'letterbox': bars / count, 'samples': count}

    for i in range(len(raw) // _SIZE):
        if i / _RATE >= length:
            break
        frame = raw[i * _SIZE:(i + 1) * _SIZE]
        delta = 0 if previous is None else sum(abs(a - b) for a, b in zip(frame, previous)) / (255 * _SIZE)
        if delta >= 0.30:
            yield scene(i / _RATE)
            first, count = i, 0
            luma = motion = bars = 0.0
        else:
            motion += delta
        count += 1
        luma += sum(frame) / (255 * _SIZE)
        bars += _bars(frame)
        previous = frame
    if count:
        yield scene(min(length, (first + count) / _RATE))


def _sample(path):
    probe = run_bounded_output([
        'ffprobe', *_INPUT, '-select_streams', 'V:0', '-read_intervals', '%+#8',
        '-show_streams', '-show_frames', '-show_entries', 'format=duration,bit_rate',
        '-of', 'json', str(path),
    ], 10)
    result = describe(json.loads(probe))
    duration = result['duration_s']
    windows = [(0, min(duration or _WINDOW, _COUNT * _WINDOW))]
    if duration and duration > _COUNT * _WINDOW:
        windows = [(i * (duration - _WINDOW) / (_COUNT - 1), _WINDOW) for i in range(_COUNT)]
    scenes = []
    for start, length in windows:
        limit = math.ceil(length * _RATE)
        raw = run_bounded_output([
            'ffmpeg', '-nostdin', *_INPUT, '-ss', str(start), '-i', str(path),
            '-map', '0:V:0', '-t', str(length), '-frames:v', str(limit), '-filter_threads', '1',
            '-vf', f'fps={_RATE}:round=up,scale={_W}:{_H}:flags=area,format=gray',
            '-f', 'rawvideo', 'pipe:1',
        ], 20, max_output_bytes=limit * _SIZE)
        scenes.extend(_scenes(raw, start, length))
    if not scenes:
        raise ProbeError('No video samples available.')
    return {**result, 'scenes': scenes, 'sample_fps': _RATE,
            'sampled_s': sum(s['end_s'] - s['start_s'] for s in scenes)}


def _revision(path):
    stat = path.stat()
    identity = ('picture-v1', stat.st_dev, stat.st_ino, stat.st_size, stat.st_mtime_ns, stat.st_ctime_ns)
    return hashlib.sha256(repr(identity).encode()).hexdigest()


def analyse(path, cache_dir) -> dict:
    """Sample trusted regular files only. Cache directory must also be trusted.

    Scene times are approximate and may have gaps. Luma measures gray code values,
    not display nits. Motion is frame difference excluding cuts, not optical flow.
    """
    source = Path(path).absolute()
    if not source.is_file():
        raise ValueError('Expected a local regular media file.')
    revision = _revision(source)
    cache = Path(cache_dir)
    cache.mkdir(mode=0o700, parents=True, exist_ok=True)
    target = cache / f'{revision}.json'
    try:
        cached = json.loads(target.read_bytes())
        if isinstance(cached, dict) and cached.get('scenes'):
            return cached
    except (FileNotFoundError, ValueError):
        pass
    result = _sample(source)
    if revision != _revision(source):
        raise ValueError('Media changed during picture analysis.')
    tmp = NamedTemporaryFile(dir=cache, mode='w', delete=False)
    try:
        with tmp:
            json.dump(result, tmp, allow_nan=False)
        os.replace(tmp.name, target)
    finally:
        Path(tmp.name).unlink(missing_ok=True)
    return result
