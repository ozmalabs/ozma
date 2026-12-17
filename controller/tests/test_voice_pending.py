import asyncio
import json
import sqlite3
from unittest.mock import AsyncMock
from time import time

import pytest

from controller.voice_pending import PendingMovie, PendingMovies
from controller.voice_preferences import correction_store


@pytest.mark.asyncio
async def test_watch_survives_restart_and_is_claimed_only_once(tmp_path):
    path = tmp_path / "pending.db"
    now = time()
    movie = PendingMovie(1, "Local Hero", "1983", now + 60, now + 30)
    first = PendingMovies(path, "home")
    restarted = PendingMovies(path, "home")
    await first.remember(movie)
    assert await restarted.watching() == [movie]
    assert await PendingMovies(path, "other").watching() == []
    claims = await asyncio.gather(first.claim(movie), restarted.claim(movie))
    assert sorted(claims) == [False, True]
    assert await restarted.watching() == []
    await first.remember(movie)
    assert await restarted.watching() == []


@pytest.mark.asyncio
async def test_cancelled_watch_is_not_recovered_after_restart(tmp_path):
    store = PendingMovies(tmp_path / 'watches.db', 'home')
    movie = PendingMovie(2, 'Local Hero', '1983', time()+60, 0)
    await store.remember(movie)

    assert await store.cancel(movie)
    assert not await PendingMovies(store.path, store.scope).cancel(movie)
    assert await PendingMovies(store.path, store.scope).watching(recover=True) == []
    assert (await store.state(movie))[0] == 'cancelled'


@pytest.mark.asyncio
async def test_cancel_during_confirmation_wins_before_playback_dispatch(tmp_path):
    store = PendingMovies(tmp_path / 'watches.db', 'home')
    movie = PendingMovie(3, 'Rear Window', '1954', time()+60, 0)
    await store.remember(movie)
    assert await store.claim(movie)
    playback = AsyncMock(return_value='Started')

    class Interaction:
        async def notify(self, _message):
            pass

        async def confirm(self, _prompt):
            assert await store.cancel(movie)
            return True

    result = await store.deliver(movie, Interaction(), playback)

    assert 'canceled' in result
    playback.assert_not_awaited()
    assert (await store.state(movie))[0] == 'cancelled'


def test_corrections_are_attributed_weighed_and_removable(tmp_path):
    path = tmp_path / "corrections.db"
    assert correction_store(path, "one", phrase="play spunkel", intent="album") == {"play spunkel": "album"}
    assert correction_store(path, "two") == {}
    assert correction_store(path, "one", phrase="play spunkel", intent="artist") == {}
    assert correction_store(path, "one", phrase="play spunkel", intent="album") == {"play spunkel": "album"}
    assert correction_store(path, "one", forget="play spunkel") == {}


@pytest.mark.asyncio
@pytest.mark.parametrize('interrupt', ['ready', 'decision', 'playing', 'result'])
async def test_restart_at_each_external_effect(tmp_path, interrupt):
    store = PendingMovies(tmp_path / 'watches.db', 'home')
    movie = PendingMovie(4, 'Rear Window', '1954', time() + 60, 0)
    await store.remember(movie)
    await store.claim(movie)
    presentation = AsyncMock()
    playback = AsyncMock(return_value='Started')
    presentation.confirm.return_value = True
    if interrupt == 'ready':
        presentation.notify.side_effect = OSError()
    elif interrupt == 'decision':
        presentation.confirm.side_effect = OSError()
    elif interrupt == 'playing':
        playback.side_effect = OSError()
    else:
        presentation.notify.side_effect = [None, OSError()]
    with pytest.raises(OSError):
        await store.deliver(movie, presentation, playback)
    assert (await store.state(movie))[0] == interrupt
    restarted = PendingMovies(store.path, store.scope)
    assert await restarted.watching(recover=True) == [movie]
    presentation.notify.side_effect = presentation.confirm.side_effect = playback.side_effect = None
    result = await restarted.deliver(movie, presentation, playback)
    assert ('could not verify' in result) == (interrupt == 'playing')
    assert await restarted.watching(recover=True) == []
    await restarted.deliver(movie, presentation, playback)
    playback.assert_awaited_once()


@pytest.mark.asyncio
async def test_migration_preserves_watches_and_uncertain_outcomes(tmp_path):
    path = tmp_path / 'legacy.db'
    path.touch(mode=0o600)
    with sqlite3.connect(path) as db:
        db.execute('CREATE TABLE movie_watches(scope,id,data,status, PRIMARY KEY(scope,id))')
        for i, status in enumerate(['watching', 'claimed', 'expired']):
            data = dict(id=i, title='Movie', year='2000', expires=time()+60, autoplay_until=0)
            db.execute('INSERT INTO movie_watches VALUES (?,?,?,?)', ('home', i, json.dumps(data), status))
    store = PendingMovies(path, 'home')
    watching, = await store.watching()
    active = await store.watching(recover=True)
    assert len(active) == 2
    claimed, = [movie for movie in active if movie != watching]
    playback = AsyncMock()
    assert 'could not verify' in await store.deliver(claimed, AsyncMock(), playback)
    playback.assert_not_awaited()
    later = PendingMovie(claimed.id, claimed.title, claimed.year, time()+60, 0)
    await store.remember(later)
    assert await store.claim(later)


@pytest.mark.asyncio
async def test_external_reimport_and_concurrent_delivery(tmp_path):
    store = PendingMovies(tmp_path / 'watches.db', 'home')
    args = (4, 'Movie', '', time()+60, time()+30)
    first = PendingMovie(*args, occurrence='request:10', external=True)
    await store.remember(first)
    await store.claim(first)
    presentation = AsyncMock()
    play = AsyncMock(return_value='Started')
    await asyncio.gather(*(store.deliver(first, presentation, play) for _ in range(4)))
    play.assert_awaited_once()
    await store.remember(PendingMovie(*args, occurrence='request:10', external=True))
    later = PendingMovie(4, 'Movie', '', time()+60, 0, occurrence='request:11', external=True)
    await store.remember(later)
    assert await store.watching(recover=True) == [later]
    await store.claim(later)
    await store.deliver(later, presentation, play)
    presentation.confirm.assert_not_awaited()
    play.assert_awaited_once()
