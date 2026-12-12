from datetime import datetime, timezone
from types import SimpleNamespace
from unittest.mock import AsyncMock

import pytest

from controller import voice_live as live


NOW = datetime.now(timezone.utc)
CONFIG = SimpleNamespace(live=live.LiveConfig(endpoint='http://localhost:8765'))


def fixture(state='upcoming', **changes):
    return dict(id='g', title='The final', state=state, observable=True, scheduled=NOW.isoformat()) | changes


def test_delayed_duplicate_or_displaced_kickoff():
    watch = live.Handoff('g', 's1', 'observed', 'tune')
    def advance(state, owner='s1'):
        return watch.advance(active_owner=owner, event=live.Event(**fixture(state)), now=NOW, on_demand=True)
    assert not advance('upcoming')
    assert not advance('delayed')
    assert advance('live') == ('checkpoint_unfinished', 'tune')
    assert not advance('live')
    watch = live.Handoff('g', 's1', 'observed', 'tune')
    assert not advance('live', owner='replacement')
    assert not advance('live')


@pytest.mark.parametrize('event,effects', [(fixture('live'), ('pause_offer',)), (fixture('cancelled'), ('notify_status',)),
                                          (fixture('unknown', observable=False), ('notify_status',))])
def test_linear_boundary_leaves_cursor_untouched(event, effects):
    watch = live.Handoff('g', 's', 'observed', 'pause_offer')
    assert watch.advance(active_owner='s', event=live.Event(**event), now=NOW, on_demand=False) == effects


@pytest.mark.asyncio
async def test_compound_registers_same_owner(monkeypatch):
    call = AsyncMock(side_effect=[{'events': [fixture()]}, {'ok': True}])
    play = AsyncMock(return_value='Playing Animal Shows.')
    monkeypatch.setattr(live, '_call', call)
    monkeypatch.setattr(live, '_play_collection', play)
    reply = await live.handle_live('Put on Animal Shows until the game starts', CONFIG, 'secret')
    assert 'observed start' in reply
    collection, config, token, owner = play.await_args.args
    assert (collection, config, token) == ('Animal Shows', CONFIG, 'secret')
    call.assert_awaited_with(CONFIG.live, 'arm', id='g', owner=owner, trigger='observed', action='pause_offer')


@pytest.mark.asyncio
@pytest.mark.parametrize('events,answer', [([fixture('live')], 'already live'),
                                           ([fixture(observable=False)], 'only have guide time'),
                                           ([fixture(), fixture(id='other')], 'Which event')])
async def test_resolve_before_playing(monkeypatch, events, answer):
    call = AsyncMock(return_value={'events': events})
    monkeypatch.setattr(live, '_call', call)
    assert answer in await live.handle_live('Play animals until the game starts', CONFIG, '')
    call.assert_awaited_once_with(CONFIG.live, 'resolve', query='the game')


@pytest.mark.asyncio
async def test_current_channel_and_next_slot(monkeypatch):
    call = AsyncMock(side_effect=[{'ok': True}, {'basis': 'scheduled', 'title': 'Filler'}])
    monkeypatch.setattr(live, '_call', call)
    assert 'Tuned' in await live.handle_live('play Animal Shows channel', CONFIG, '')
    assert await live.handle_live("What's next on Animal Shows channel?", CONFIG, '') == 'Filler (scheduled).'
    assert call.await_args_list[0].kwargs['channel'] == 'Animal Shows'
    call.assert_awaited_with(CONFIG.live, 'guide', channel='Animal Shows', when='next')
