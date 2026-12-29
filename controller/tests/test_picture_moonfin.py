# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
import io
import json
import sys

import pytest

from controller.picture_moonfin import MoonfinObserver, main
from controller.media_router import MediaRouter, MediaRouterConfig, MediaRouterError
from unittest.mock import AsyncMock, call


@pytest.mark.asyncio
async def test_explicit_router_read_survives_provider_outage():
    router = MediaRouter(MediaRouterConfig())
    rows = [session(), dict(session(), DeviceId='other')]
    router._jellyfin = AsyncMock(side_effect=[rows, MediaRouterError('private'), rows, []])
    observer = MoonfinObserver('private-device', preference='adaptive')
    first = await observer.observe(router)
    assert first['recommendation']['priority'] == 'preserve_grain'
    with pytest.raises(MediaRouterError, match='^Moonfin session read unavailable$'):
        await observer.observe(router)
    assert await observer.observe(router) is None
    assert (await observer.observe(router))['event'] == 'stop'
    assert router._jellyfin.await_args_list == [call('/Sessions', {'DeviceId': 'private-device'})] * 4


def session():
    return {
        'DeviceId': 'private-device', 'Client': 'Moonfin', 'Id': 'private-session',
        'UserName': 'private-user', 'RemoteEndPoint': 'private-address',
        'PlayState': {'PlayMethod': 'DirectPlay', 'IsPaused': False, 'PositionTicks': 42},
        'NowPlayingItem': {'Id': 'private-item', 'Type': 'Movie', 'Name': 'private-title',
                           'Path': 'private-path', 'MediaStreams': [
                               {'Type': 'Video', 'VideoRangeType': 'SDR', 'Width': 1920}]},
    }


def test_advisory_only():
    context = dict(device='private-tv', source='HDMI1', mode='Cinema', firmware='1', dynamic_range='sdr')
    display = dict(owns_pixels=True, tone_mapped=False, sdr_gain=True, context=context,
                   qualification={'context': context, 'profiles': {'night': {'backlight': 20}},
                                  'verified_values': {'backlight': [20]}})
    observer = MoonfinObserver('private-device', display, preference='adaptive', lux=3)
    event = observer.update([session()])
    assert event['advisory_only'] and event['delivery'] == 'direct_play'
    assert event['intent'] == 'night' and event['content']['width'] == 1920
    assert event['output']['owner'] == 'none' and event['output']['effect'] == 'passthrough'
    assert not {'settings', 'timeline', 'context'} & event.keys()
    assert 'private' not in json.dumps(event)
    assert display['owns_pixels'] and display['qualification']


@pytest.mark.parametrize('method,info,expected', [
    ('DirectPlay', {}, 'transformed'), ('DirectStream', None, 'transformed'),
    ('Transcode', None, 'transformed'), (None, {'IsVideoDirect': True}, 'transformed'),
    (None, None, 'unknown'), ('Other', None, 'unknown'),
])
def test_unverified_output(method, info, expected):
    s = session()
    s['PlayState'] = {'PlayMethod': method}
    s['TranscodingInfo'] = info
    event = MoonfinObserver('private-device').update([s])
    assert event['delivery'] == expected
    assert event['content']['dynamic_range'] == 'unknown'
    assert event['content']['width'] is None and event['content']['kind'] == 'movie'


def test_media_source_selection():
    s = session()
    s['NowPlayingItem']['MediaSources'] = [
        {'Id': 'a', 'VideoRangeType': 'SDR'},
        {'Id': 'b', 'MediaStreams': [{'Type': 'Video', 'VideoRangeType': 'HDR10'}]},
    ]
    observer = MoonfinObserver('private-device')
    assert observer.update([s])['content']['dynamic_range'] == 'unknown'
    s['PlayState']['MediaSourceId'] = 'b'
    assert observer.update([s])['content']['dynamic_range'] == 'hdr10'
    s['PlayState']['MediaSourceId'] = 'missing'
    assert observer.update([s])['content']['dynamic_range'] == 'unknown'


def test_lifecycle():
    with pytest.raises(ValueError):
        MoonfinObserver(' ')
    observer = MoonfinObserver('private-device')
    s = session()
    other = dict(s, DeviceId='other')
    assert observer.update([other]) is None
    assert observer.update([s, s]) is None
    assert observer.update([other, s])['event'] == 'start'
    s['PlayState']['PositionTicks'] += 1
    assert observer.update([s]) is None
    s['PlayState']['IsPaused'] = True
    assert observer.update([s])['paused'] is True
    s['NowPlayingItem']['Id'] = 'next'
    assert observer.update([s])['event'] == 'change'
    s['TranscodingInfo'] = {'VideoCodec': 'private'}
    assert observer.update([s])['delivery'] == 'transformed'
    with pytest.raises(ValueError):
        observer.update({})
    assert observer.update([other]) == {'event': 'stop', 'advisory_only': True}
    assert observer.update([]) is None
    assert observer.update([s])['event'] == 'start'
    s['NowPlayingItem'] = None
    assert observer.update([s])['event'] == 'stop'


def test_cli(monkeypatch, capsys):
    monkeypatch.setattr(sys, 'argv', ['picture_moonfin', '--device-id', 'private-device'])
    for data, expected in [([session()], ['start']),
                           ({'snapshots': [[session()], [session()], []]}, ['start', 'stop'])]:
        monkeypatch.setattr(sys, 'stdin', io.StringIO(json.dumps(data)))
        main()
        out = capsys.readouterr().out
        assert 'private' not in out
        assert [event['event'] for event in json.loads(out)] == expected
    monkeypatch.setattr(sys, 'stdin', io.StringIO('private-invalid'))
    with pytest.raises(SystemExit):
        main()
    assert 'private' not in capsys.readouterr().err
