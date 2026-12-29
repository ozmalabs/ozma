from copy import deepcopy
from datetime import date

import pytest

from controller.picture_display import composite
from controller.picture_policy import plan
from controller.picture_profiles import resolve_display


CONTEXT = dict(device='fixture', firmware='v1', source='hdmi1', mode='film', dynamic_range='hdr10')
RECORD = dict(context=CONTEXT, measured_on='2025-01-01', expires_on='2099-01-01',
              samples=[[0, 0.01], [0.58, 190], [1, 820]], white_code=0.58,
              capabilities=dict(pq_output=True, hdr_signalling=True, bt2020=True,
                                bits_per_channel=10, native_ranges=['hdr10'],
                                refresh_hz=[24, 60, 119.88]))
CATALOG = dict(version=1, records=[RECORD])
LIVE = dict(context=CONTEXT, owns_pixels=True, tone_mapped=False,
            linear_compositor=True, layer_formats=['sdr'])


def test_meter_data_reaches_compositor_without_write_authority():
    result = plan(dict(dynamic_range='hdr10', kind='movie', fps='24000/1001'),
                  dict(LIVE, profile_catalog=CATALOG), preference='adaptive')
    assert result['output']['composition'] == dict(output='hdr10', sdr_white_nits=190, peak_nits=820)
    assert result['calibration']['black_nits'] == .01
    assert result['recommendation']['refresh_hz'] == 119.88
    assert result['settings'] == {}
    assert 'samples' not in str(result)
    assert plan(dict(kind='movie', fps=23.976), dict(refresh_hz=[24, 60]))['recommendation']['refresh_hz'] is None


def test_live_restrictions_and_expired_or_mismatched_records():
    active = resolve_display(dict(LIVE, bits_per_channel=8, native_ranges=[], hdr_signalling=False), CATALOG)
    assert active['bits_per_channel'] == 8 and not active['native_ranges'] and not active['hdr_signalling']
    for key in CONTEXT:
        active = resolve_display(dict(LIVE, context={**CONTEXT, key:'changed'}), CATALOG)
        assert active['calibration']['status'] == 'unmatched' and 'peak_nits' not in active
    for day in [date(2024, 12, 31), date(2099, 1, 1)]:
        assert resolve_display(LIVE, CATALOG, today=day)['calibration']['status'] == 'outside_validity'


@pytest.mark.parametrize('change', [dict(white_code=.6), dict(samples=[[0,0],[.58,500],[1,400]]),
                                    dict(samples=[[0,0],[.58,1],[1,float('nan')]]),
                                    dict(capabilities={'owns_pixels': True}),
                                    dict(capabilities={'qualification': {}})])
def test_invalid_profiles(change):
    catalog = deepcopy(CATALOG)
    catalog['records'][0].update(change)
    with pytest.raises(ValueError):
        resolve_display(LIVE, catalog)
    with pytest.raises(ValueError):
        resolve_display(LIVE, dict(version=1, records=[RECORD, RECORD]))


@pytest.mark.parametrize('kind,mode', [('movie','cinema'), ('episode','cinema'), ('sport','sport'),
                                      ('animation','cinema'), ('game','game'), ('desktop','pc'),
                                      ('music','music'), ('dashboard','graphics')])
def test_advice_is_separate_from_grants(kind, mode):
    result = plan(dict(kind=kind), preference='adaptive')
    assert result['recommendation']['mode'] == mode and not result['settings']
    assert plan(dict(kind=kind), preference='unprocessed')['recommendation'] == {'mode':'unchanged'}


def test_sdr_fallback_and_single_mapping():
    hdr = {'format':'hdr10', 'pixels':[[(v,v,v) for v in (594, 668, 712, 769)]]}
    result = composite([hdr], LIVE)
    assert result['tone_map'] == 'shoulder'
    codes = [pixel[0] for pixel in result['pixels'][0]]
    assert codes == sorted(set(codes)) and codes[-1] < 255
    for layers in [[], ['sdr']]:
        route = dict(LIVE, layer_formats=layers)
        assert plan(dict(dynamic_range='hdr10'), route)['output']['composition']['tone_map'] == 'shoulder'
        route['tone_mapped'] = True
        assert plan(dict(dynamic_range='hdr10'), route)['output']['owner'] == 'none'
        with pytest.raises(ValueError):
            composite([hdr], route)
