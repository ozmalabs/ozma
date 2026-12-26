"""Offline reference compositor for already decoded, full-range RGB rasters.

Layers are mappings in back-to-front order. ``format`` is ``sdr`` (8-bit sRGB)
or ``hdr10`` (10-bit BT.2020 ST 2084). ``pixels`` is a rectangle of rows of
integer RGB triples, optionally with a fourth, straight alpha channel in the
same code range. Optional ``opacity`` (0..1) multiplies pixel alpha. The first
layer sets the canvas over opaque black; other layers must fit at integer
``x``, ``y`` offsets from the top left (default 0). Output is rows of RGB tuples.

>>> video = {'format': 'hdr10', 'pixels': [[(520, 520, 520), (0, 0, 0)]]}
>>> text = {'format': 'sdr', 'x': 1, 'pixels': [[(255, 255, 255)]]}
>>> compose([video, text], output='hdr10')
[[(520, 520, 520), (594, 594, 594)]]

No YCbCr/range conversion, scaling, metadata processing or dithering. HDR
clips each output channel to peak_nits. SDR uses one hard clip in linear
sRGB at diffuse white, sacrificing highlights and out-of-gamut detail.
"""

from collections.abc import Mapping


_MAX_CODE = {'sdr': 255, 'hdr10': 1023}
_TO_2020 = (
    (0.627403896, 0.329283038, 0.043313066),
    (0.069097289, 0.919540395, 0.011362316),
    (0.016391439, 0.088013308, 0.895595253),
)
_TO_SRGB = (
    (1.660491002, -0.587641139, -0.072849863),
    (-0.124550475, 1.132899897, -0.008349422),
    (-0.018150763, -0.100578898, 1.118729661),
)
_M1, _M2 = 2610 / 16384, 2523 / 32
_C1, _C2, _C3 = 3424 / 4096, 2413 / 128, 2392 / 128


def _transform(matrix, rgb):
    return tuple(sum(a * b for a, b in zip(row, rgb)) for row in matrix)


def _pq_nits(code):
    p = (code / 1023) ** (1 / _M2)
    return 10000 * (max(p - _C1, 0) / (_C2 - _C3 * p)) ** (1 / _M1)


def _pq_code(nits):
    p = (nits / 10000) ** _M1
    return round(1023 * ((_C1 + _C2 * p) / (1 + _C3 * p)) ** _M2)


def _linear(code):
    v = code / 255
    return v / 12.92 if v <= 0.04045 else ((v + 0.055) / 1.055) ** 2.4


def _srgb_code(relative):
    v = min(1, max(0, relative))
    return round(255 * (12.92 * v if v <= 0.0031308 else 1.055 * v ** (1 / 2.4) - 0.055))


def _number(value):
    return type(value) in (int, float)


def _size(rows):
    if not isinstance(rows, (list, tuple)) or not rows:
        raise ValueError('pixels must be a nonempty raster')
    if any(not isinstance(row, (list, tuple)) or not row or len(row) != len(rows[0])
           for row in rows):
        raise ValueError('pixels must be rectangular with nonempty rows')
    return len(rows[0]), len(rows)


def compose(layers, *, output, sdr_white_nits=203, peak_nits=1000):
    """Blend in absolute linear BT.2020, then encode once to 'hdr10' or 'sdr'."""
    if output not in _MAX_CODE:
        raise ValueError('unsupported output: expected sdr or hdr10')
    if not (_number(sdr_white_nits) and _number(peak_nits)
            and 0 < sdr_white_nits <= peak_nits <= 10000):
        raise ValueError('require 0 < sdr_white_nits <= peak_nits <= 10000')

    canvas = None
    for layer in layers:
        if not isinstance(layer, Mapping) or layer.get('format') not in _MAX_CODE:
            raise ValueError('unsupported layer format: expected sdr or hdr10')
        if layer.keys() - {'format', 'pixels', 'x', 'y', 'opacity'}:
            raise ValueError('unknown layer fields')
        hdr = layer['format'] == 'hdr10'
        limit = _MAX_CODE[layer['format']]
        rows = layer.get('pixels')
        w, h = _size(rows)
        x, y = layer.get('x', 0), layer.get('y', 0)
        opacity = layer.get('opacity', 1)
        if not _number(opacity) or not 0 <= opacity <= 1:
            raise ValueError('opacity must be in [0, 1]')
        if canvas is None:
            canvas = [[(0., 0., 0.)] * w for _ in range(h)]
        if not (type(x) is type(y) is int and 0 <= x <= len(canvas[0]) - w
                and 0 <= y <= len(canvas) - h):
            raise ValueError('layer must fit canvas at integer offsets')

        for j, row in enumerate(rows, y):
            for i, pixel in enumerate(row, x):
                if (not isinstance(pixel, (tuple, list)) or len(pixel) not in (3, 4)
                        or any(type(c) is not int or not 0 <= c <= limit for c in pixel)):
                    raise ValueError(f'expected RGB or RGBA integer codes in [0, {limit}]')
                alpha = opacity * (pixel[3] / limit if len(pixel) == 4 else 1)
                if alpha == 0:
                    continue
                if hdr:
                    src = tuple(_pq_nits(c) for c in pixel[:3])
                else:
                    rgb = tuple(_linear(c) * sdr_white_nits for c in pixel[:3])
                    src = _transform(_TO_2020, rgb)
                dst = canvas[j][i]
                canvas[j][i] = tuple(a * alpha + b * (1 - alpha) for a, b in zip(src, dst))

    if canvas is None:
        raise ValueError('at least one layer is required')

    def encode(rgb):
        if output == 'hdr10':
            return tuple(_pq_code(min(c, peak_nits)) for c in rgb)
        return tuple(_srgb_code(c / sdr_white_nits) for c in _transform(_TO_SRGB, rgb))

    return [[encode(pixel) for pixel in row] for row in canvas]
