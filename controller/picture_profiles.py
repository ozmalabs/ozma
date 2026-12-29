"""Trusted, versioned display measurements and advisory presentation choices."""
from datetime import date
from math import isfinite

CONTEXT = ('device', 'firmware', 'source', 'dynamic_range', 'mode')
RANGES = ('sdr', 'hdr10', 'hdr10plus', 'hlg', 'dolby_vision')


def _number(value, low, high):
    return type(value) in (int, float) and low <= value <= high and isfinite(value)


def _identity(context):
    if not isinstance(context, dict) or set(context) != set(CONTEXT):
        raise ValueError('Expected exactly the five display context fields')
    for value in context.values():
        if (not isinstance(value, str) or not value.isprintable() or value != value.strip()
                or value.lower() in ('', 'unknown', '*') or len(value) > 128):
            raise ValueError('Invalid display identity')
    if context['dynamic_range'] not in RANGES:
        raise ValueError('Unsupported signal range')
    return tuple(context[key] for key in CONTEXT)


def _measurements(record):
    # Meter samples are [normalised input code, measured cd/m²]. A white
    # reference must actually be sampled; do not infer it from a model name.
    samples = record.get('samples')
    if not isinstance(samples, list) or not 3 <= len(samples) <= 1024:
        raise ValueError('Expected 3..1024 luminance samples')
    previous = (-1, -1)
    for sample in samples:
        if not isinstance(sample, list) or len(sample) != 2:
            raise ValueError('Invalid sample')
        code, nits = sample
        if (not _number(code, 0, 1) or not _number(nits, 0, 10000)
                or code <= previous[0] or nits < previous[1]):
            raise ValueError('Invalid or non-monotonic luminance curve')
        previous = sample
    white = record.get('white_code')
    if not _number(white, 0, 1) or samples[0][0] != 0 or samples[-1][0] != 1:
        raise ValueError('Incomplete luminance curve')
    reference = next((n for x, n in samples if x == white), None)
    if reference is None or reference <= samples[0][1]:
        raise ValueError('Missing measured diffuse white')
    return {'black_nits': samples[0][1], 'sdr_white_nits': reference,
            'peak_nits': samples[-1][1]}


def _capabilities(caps):
    if not isinstance(caps, dict) or set(caps) - {'native_ranges', 'refresh_hz', 'bits_per_channel',
                                                 'pq_output', 'bt2020', 'hdr_signalling'}:
        raise ValueError('Unsupported capability')
    result = {}
    for key, value in caps.items():
        if key == 'native_ranges':
            if not isinstance(value, list) or not all(v in RANGES for v in value):
                raise ValueError('Invalid native ranges')
            result[key] = list(value)
        elif key == 'refresh_hz':
            if not isinstance(value, list) or not all(_number(v, 1, 1000) for v in value):
                raise ValueError('Invalid refresh rates')
            result[key] = sorted(set(value))
        elif key == 'bits_per_channel':
            if type(value) is not int or value not in (8, 10, 12, 16):
                raise ValueError('Invalid channel depth')
            result[key] = value
        elif type(value) is bool:
            result[key] = value
        else:
            raise ValueError('Expected boolean capability')
    return result


def resolve_display(live, catalog, *, today=None):
    """Bind one trusted meter record. Live path restrictions always win."""
    records = catalog.get('records')
    if type(catalog.get('version')) is not int or catalog['version'] != 1 or not isinstance(records, list):
        raise ValueError('Invalid profile catalog')
    today = today or date.today()
    index = {}
    for record in records:
        if not isinstance(record, dict):
            raise ValueError('Invalid profile')
        key = _identity(record.get('context'))
        if key in index:
            raise ValueError('Duplicate display context')
        index[key] = record
    result = dict(live)
    result['calibration'] = {'status': 'unmatched'}
    try:
        key = _identity(live.get('context'))
    except ValueError:
        return result
    record = index.get(key)
    if record is None:
        return result
    measured, expires = (date.fromisoformat(record[k]) for k in ('measured_on', 'expires_on'))
    if not measured <= today < expires:
        result['calibration']['status'] = 'outside_validity'
        return result
    caps = _capabilities(record.get('capabilities', {}))
    for name, value in caps.items():
        if name in live:
            active = live[name]
            if isinstance(value, list):
                value = [v for v in value if isinstance(active, (tuple, list)) and v in active]
            elif type(value) is bool:
                value = value and active is True
            else:
                value = min(value, active) if type(active) is int else 0
        result[name] = value
    levels = _measurements(record)
    result.update(levels)
    result['calibration'] = dict(levels, status='measured', measured_on=measured.isoformat(),
                                 expires_on=expires.isoformat())
    return result


def recommend(content, display, intent):
    """Advice only: these values cannot become adapter commands."""
    if intent == 'unprocessed':
        return {'mode': 'unchanged'}
    kind = content['kind']
    mode, priority = {
        'movie': ('cinema', 'preserve_grain'), 'episode': ('cinema', 'preserve_grain'),
        'animation': ('cinema', 'preserve_line_art'), 'sport': ('sport', 'motion_detail'),
        'game': ('game', 'low_latency'), 'desktop': ('pc', 'pixel_accuracy'),
        'dashboard': ('graphics', 'stable_white'), 'music': ('music', 'stable_white'),
    }.get(kind, ('unchanged', 'preserve_source'))
    result = {'mode': mode, 'priority': priority, 'motion_interpolation': 'off',
              'range': 'match_source', 'gamut': 'match_source', 'refresh_hz': None}
    if kind in ('desktop', 'game', 'dashboard'):
        result.update(overscan=False, chroma='4:4:4')
    if kind in ('movie', 'episode', 'animation'):
        result.update(noise_reduction='off', sharpening='neutral')
    if intent in ('night', 'high_visibility'):
        result['viewing'] = intent
    fps = content.get('fps')
    if kind in ('movie', 'episode', 'animation', 'sport') and _number(fps, 1, 240):
        # A 24 Hz clock and 24000/1001 fps differ by ~1000 ppm.
        rates = [r for r in display.get('refresh_hz', ()) if _number(r, fps * 0.9999, 1000)
                 and abs(r / fps - round(r / fps)) <= 0.0001 * round(r / fps)]
        result['refresh_hz'] = min(rates, default=None)
    return result
