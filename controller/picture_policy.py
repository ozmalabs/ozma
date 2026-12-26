"""Plan picture treatment from evidence. No I/O, controller grants or TV writes here."""
from __future__ import annotations

from graphlib import TopologicalSorter
from math import isfinite

if __package__:
    from .picture_analysis import describe
    from .picture_display import display_output
    from .picture_profiles import CONTEXT, recommend, resolve_display
else:
    from picture_analysis import describe
    from picture_display import display_output
    from picture_profiles import CONTEXT, recommend, resolve_display


DEPENDENCIES = {
    'content': (), 'display': (), 'viewing': (),
    'intent': ('content', 'viewing'),
    'output': ('content', 'display', 'intent'),
    'settings': ('output', 'display', 'intent'),
    'timeline': ('output', 'content'),
    'recommendation': ('content', 'display', 'intent'),
    'plan': ('settings', 'timeline', 'recommendation'),
}
ORDER = tuple(TopologicalSorter(DEPENDENCIES).static_order())
PREFERENCES = ('reference', 'adaptive', 'cinema', 'night', 'high_visibility', 'personalised', 'unprocessed')
HDR = ('hdr10', 'hdr10plus', 'hlg', 'dolby_vision')
CONTROLS = ('motion_interpolation', 'noise_reduction', 'sharpness', 'local_dimming',
            'backlight', 'adaptive_contrast', 'overscan', 'game_mode')


def _number(value, lo, hi):
    return type(value) in (float, int) and lo <= value <= hi and isfinite(value)


def _viewing(preference, lux):
    if preference not in PREFERENCES:
        raise ValueError('Unsupported picture preference')
    if lux is not None and not _number(lux, 0, 200000):
        raise ValueError('Invalid ambient light reading')
    return {'preference': preference, 'ambient_lux': lux}


def _intent(content, viewing):
    pref, lux = viewing['preference'], viewing['ambient_lux']
    kind = content.get('kind')
    if pref in ('unprocessed', 'reference'):
        return pref
    if kind in ('desktop', 'game', 'dashboard'):
        return kind
    if pref != 'adaptive':
        return pref
    if kind == 'sport':
        return 'sport'
    if kind == 'animation':
        return 'animation'
    if kind == 'music':
        return 'music'
    if kind in ('movie', 'episode'):
        if lux is not None and lux < 15:
            return 'night'
        return 'high_visibility' if lux is not None and lux >= 250 else 'cinema'
    return 'reference'


def _output(content, display, intent):
    dr = content.get('dynamic_range')
    output = {'owner': 'none', 'effect': 'passthrough', 'gain': 1.0}
    if intent == 'unprocessed':
        return dict(output, reason='explicit_bypass')
    if display.get('layer_formats') and display.get('owns_pixels') is True:
        formats = {dr, *display['layer_formats']}
        if formats == {'sdr','hdr10'}:
            if display.get('tone_mapped') is not False or display.get('linear_compositor') is not True:
                return dict(output, reason='mixed_path_unverified', requires='qualified_compositor')
            return dict(output,owner='compositor',effect='linear_mix',reason='mixed_dynamic_range',
                        composition=display_output(formats,display))
        if len(formats)>1:
            return dict(output,reason='unsupported_layer_format',requires='qualified_compositor')
    if dr in HDR:
        if display.get('tone_mapped') is True:
            return dict(output, reason='already_tone_mapped')
        if dr in display.get('native_ranges', ()):
            return dict(output, reason='preserve_native_metadata')
        if (dr == 'hdr10' and display.get('native_sdr_preview') is True
                and display.get('tone_mapped') is False and display.get('owns_pixels') is True
                and display.get('context', {}).get('dynamic_range') == 'sdr'):
            return dict(output, owner='receiver', effect='pq_to_sdr', reason='explicit_sdr_preview',
                        composition=display_output([dr], {}))
        if (dr == 'hdr10' and display.get('tone_mapped') is False
                and display.get('owns_pixels') is True and display.get('linear_compositor') is True):
            options = display_output([dr], display)
            if options['output'] == 'sdr':
                return dict(output, owner='compositor', effect='tone_map', reason='pq_to_sdr',
                            composition=options)
        return dict(output, reason='hdr_path_unverified', requires='qualified_hdr_route')
    if dr != 'sdr':
        return dict(output, reason='unknown_transfer')
    if display.get('tone_mapped') is not False:
        return dict(output, reason='processing_chain_unverified')
    if (intent == 'night' and display.get('owns_pixels') is True
            and display.get('sdr_gain') is True and display.get('context', {}).get('dynamic_range') == 'sdr'):
        return {'owner':'receiver','effect':'sdr_gain','gain':0.85,'reason':'night_viewing'}
    return dict(output, reason='preserve_source')


def _settings(display, content, intent, output):
    # The qualification is supplied by a trusted deployment, never a media file.
    # Only physical settings measured on this exact path may be requested.
    context = display.get('context', {})
    qualified = display.get('qualification', {})
    if intent in ('unprocessed','reference') or output['owner'] != 'none':
        return {}, 'no_display_processing'
    if (not all(isinstance(context.get(k), str) and context[k] and context[k] != 'unknown' for k in CONTEXT)
            or context.get('dynamic_range') != content.get('dynamic_range')
            or context != qualified.get('context') or output.get('requires')
            or display.get('tone_mapped') is not False):
        return {}, 'unqualified_context'
    requested = qualified.get('profiles', {}).get(intent, {})
    approved = qualified.get('verified_values', {})
    settings = {}
    for key in CONTROLS:
        if key not in requested:
            continue
        value = requested[key]
        if type(value) not in (int, str, bool):
            continue
        if any(type(v) is type(value) and v == value for v in approved.get(key, [])):
            settings[key] = value
    return settings, 'qualified_profile' if settings else 'no_verified_values'


def _timeline(scenes, output):
    if output['effect'] != 'sdr_gain':
        return []
    result = []
    last = 0
    for scene in scenes[:4096]:
        start, end, luma = (scene.get(k) for k in ('start_s','end_s','luma'))
        if not (_number(start,last,86400) and _number(end,start,86400) and _number(luma,0,1)):
            continue
        last = end
        if end-start < 1:
            continue
        # Preserve shadow detail. Limit modulation around the session baseline.
        gain = 0.90 if luma < 0.2 else 0.80 if luma > 0.7 else output['gain']
        if result and result[-1]['end_s'] == start and result[-1]['gain'] == gain:
            result[-1]['end_s'] = end
        else:
            result.append({'start_s':start,'end_s':end,'gain':gain})
    return result


def plan(metadata, display=None, *, preference='reference', lux=None, analysis=None):
    """Execute the picture DAG. Only trusted offline analysis contributes scene data."""
    nodes = {}
    for step in ORDER:
        if step == 'content':
            content = describe(metadata)
            if analysis is not None:
                for key in ('dynamic_range','dynamic_range_basis','fps','width','height','codec','bitrate','bit_depth','duration_s','max_cll','max_fall',
                            'mastering_peak_nits','size_bytes','mtime_ns'):
                    if key in analysis:
                        content[key] = analysis[key]
            nodes[step] = content
        elif step == 'display':
            active = dict(display or {})
            catalog = active.pop('profile_catalog', None)
            nodes[step] = resolve_display(active, catalog) if catalog is not None else active
        elif step == 'viewing':
            nodes[step] = _viewing(preference, lux)
        elif step == 'intent':
            nodes[step] = _intent(content, nodes['viewing'])
        elif step == 'output':
            nodes[step] = _output(content, nodes['display'], nodes['intent'])
        elif step == 'settings':
            nodes[step], reason = _settings(nodes['display'],content,nodes['intent'],nodes['output'])
        elif step == 'timeline':
            nodes[step] = _timeline((analysis or {}).get('scenes', []),nodes['output'])
        elif step == 'recommendation':
            nodes[step] = recommend(content, nodes['display'], nodes['intent'])
        elif step == 'plan':
            active = nodes.pop('display')
            context = active.get('context', {})
            if catalog is not None:
                nodes['calibration'] = active['calibration']
            return dict(nodes, version=1, context={k:context[k] for k in CONTEXT if k in context},
                        settings_reason=reason, stages=list(ORDER))
    raise RuntimeError('Incomplete picture DAG')


def local_plan(path, cache_dir, *, kind='movie', preference='reference', lux=None, sdr_preview=False):
    """Trusted local receiver only. The 8-bit backend cannot signal native HDR."""
    from pathlib import Path
    if __package__:
        from .picture_analysis import analyse
    else:
        from picture_analysis import analyse
    path = Path(path)
    before = path.stat()
    analysis = analyse(path,cache_dir)
    after = path.stat()
    for attr in ('st_dev','st_ino','st_size','st_mtime_ns','st_ctime_ns'):
        if getattr(before,attr)!=getattr(after,attr):
            raise ValueError('Source changed during planning')
    analysis.update(size_bytes=after.st_size,mtime_ns=after.st_mtime_ns)
    display={'owns_pixels':True,'tone_mapped':False,'sdr_gain':True,'native_sdr_preview':sdr_preview,
             'context':{'device':'local-argb8888','dynamic_range':'sdr'}}
    return plan({'kind':kind},display,analysis=analysis,preference=preference,lux=lux)


if __name__ == '__main__':
    import argparse
    import json
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('path')
    parser.add_argument('--cache-dir',required=True)
    parser.add_argument('--kind',default='movie',choices=['movie','episode','animation','sport','music','unknown'])
    parser.add_argument('--preference',choices=PREFERENCES,default='reference')
    parser.add_argument('--lux',type=float)
    parser.add_argument('--sdr-preview', action='store_true', help='Allow native HDR10 conversion to SDR')
    print(json.dumps(local_plan(**vars(parser.parse_args())),indent=2,allow_nan=False))
