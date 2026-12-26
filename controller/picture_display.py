"""Display-wide policy for mixed decoded images, UI, subtitles and video."""
if __package__:
    from .picture_mix import compose
else:
    from picture_mix import compose


def display_output(formats, display):
    kinds = set(formats)
    if not kinds or not kinds <= {'sdr','hdr10'}:
        raise ValueError('Only decoded sRGB and BT.2020 PQ layers are supported')
    depth=display.get('bits_per_channel')
    hdr = ('hdr10' in kinds and display.get('pq_output') is True
           and display.get('bt2020') is True and type(depth) is int and depth >= 10
           and display.get('hdr_signalling') is True)
    white = display.get('sdr_white_nits',203)
    peak = display.get('peak_nits',1000)
    if not all(type(v) in (int,float) for v in (white,peak)) or not 0 < white <= peak <= 10000:
        raise ValueError('Invalid reference white or peak')
    options = {'output':'hdr10' if hdr else 'sdr','sdr_white_nits':white,'peak_nits':peak}
    if 'hdr10' in kinds and not hdr:
        if display.get('tone_mapped') is True:
            raise ValueError('Refusing a second HDR to SDR mapping')
        options['tone_map'] = 'shoulder'
    return options


def composite(layers, display):
    """Reference implementation for offline rasters; never implies display signalling."""
    options=display_output([layer['format'] for layer in layers],display)
    return {**options,'pixels':compose(layers,**options)}
