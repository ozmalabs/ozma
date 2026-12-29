from dataclasses import replace
import shutil

import pytest

from controller.appliance_playback import Route, evaluate, fallback


POLICY = dict(approved={'direct', 'apply-rpu', 'tone-map'},
              supported={'sdr', 'hdr10', 'dolby-vision'})
DV = Route('clip-a', 'dv5', 'native-media')


@pytest.mark.parametrize('method', ['stream-label', 'pixel-comparison', 'mpv', 'receiver'])
def test_receiver_is_not_panel(method):
    assert evaluate(DV, **POLICY, receiver_output='dolby-vision',
                    panel=(method, 'dolby-vision')) == 'unverified'


def test_receiver_and_panel_are_independent():
    panel = ('panel-osd', 'hdr10')
    converted = replace(DV, transform='apply-rpu')
    assert evaluate(converted, **POLICY, panel=panel) == 'unverified'
    assert evaluate(DV, **POLICY, panel=panel, receiver_output='dolby-vision') == 'panel-mismatch'
    assert evaluate(DV, **POLICY, panel=panel, receiver_output='hdr10') == 'receiver-mismatch'
    assert evaluate(converted, **POLICY, panel=panel, receiver_output='hdr10') == 'matched-tv-local'


@pytest.mark.parametrize('receiver,result', [('hdmi', 'matched-lab'), ('browser', 'matched-tv-local'),
                                             ('mpv-null', 'fixture-only'), ('unknown', 'rejected')])
def test_scope(receiver, result):
    assert evaluate(replace(DV, receiver=receiver), **POLICY, receiver_output='dolby-vision',
                    panel=('panel-diagnostics', 'dolby-vision')) == result


def test_only_verified_approved_same_grant_fallback():
    policy = dict(approved={'direct', 'apply-rpu'}, supported={'hdr10'})
    candidate = replace(DV, transform='apply-rpu')
    assert evaluate(DV, **policy) == 'rejected'
    assert fallback(DV, [], **policy) is None
    assert fallback(DV, [candidate], approved={'direct'}, supported={'hdr10'}) is None
    for change in [dict(clip='other'), dict(receiver='hdmi'), dict(audience='room'),
                   dict(grant='other'), dict(transform='relabel'), dict(source='hdr10')]:
        assert fallback(DV, [replace(candidate, **change)], **policy) is None
    assert fallback(DV, [candidate], **policy) == candidate


@pytest.mark.skipif(not all(shutil.which(tool) for tool in ('ffmpeg', 'ffprobe', 'mpv')),
                    reason='needs FFmpeg with x264/x265/zscale and mpv Lua')
def test_generated_playback(tmp_path):
    from scripts.qualify_appliance_playback import qualify

    report = qualify(tmp_path)
    assert not report['standalone_passes']
    assert len(report['routes']) == 20
    assert len({clip['sha256'] for clip in report['clips'].values()}) == 3
    for row in report['routes']:
        assert row['receiver_output'] is row['independent_panel'] is None
        if row['receiver'] != 'mpv-null' or row['source'] == 'dv5':
            assert row['status'] == 'blocked' and row['observation'] is None
        else:
            assert report['clips'][row['observation']]['sync_samples'] >= 10
