"""Durable local movie watches. A claimed playback is never replayed."""

from __future__ import annotations

import asyncio
from contextlib import closing, contextmanager
from dataclasses import asdict, dataclass, field
import fcntl
import hashlib
import json
import os
from pathlib import Path
import sqlite3
from time import time
from uuid import uuid4


@dataclass(frozen=True)
class PendingMovie:
    id: int
    title: str
    year: str
    expires: float
    autoplay_until: float
    occurrence: str = field(default_factory=lambda: uuid4().hex)
    external: bool = False

    @property
    def work_id(self) -> str:
        """Provider-neutral movie identity backed by the request's TMDB ID."""
        return f"movie:tmdb:{self.id}"


class PendingMovies:
    def __init__(self, path: Path, scope: str) -> None:
        self.path = path
        self.scope = scope

    def _connect(self) -> sqlite3.Connection:
        fd = os.open(self.path, os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW, 0o600)
        try:
            if os.fstat(fd).st_mode & 0o077:
                raise ValueError("Movie watch storage must be private to the local operator.")
        finally:
            os.close(fd)
        db = sqlite3.connect(self.path)
        with db:
            db.execute('BEGIN IMMEDIATE')
            db.execute('CREATE TABLE IF NOT EXISTS movie_occurrences (scope TEXT, occurrence TEXT, data TEXT, status TEXT, result TEXT, PRIMARY KEY(scope, occurrence))')
            if db.execute("SELECT 1 FROM sqlite_master WHERE type='table' AND name='movie_watches'").fetchone():
                for scope, identity, data, status in db.execute('SELECT scope,id,data,status FROM movie_watches'):
                    movie = PendingMovie(**json.loads(data), occurrence=f'legacy:{identity}')
                    db.execute('INSERT INTO movie_occurrences VALUES (?,?,?,?,NULL)',
                               (scope, movie.occurrence, json.dumps(asdict(movie)), 'playing' if status == 'claimed' else status))
                db.execute('DROP TABLE movie_watches')
        return db

    async def remember(self, movie: PendingMovie) -> None:
        def write() -> None:
            with closing(self._connect()) as db, db:
                db.execute(
                    "INSERT OR IGNORE INTO movie_occurrences VALUES (?, ?, ?, 'watching', NULL)",
                    (self.scope, movie.occurrence, json.dumps(asdict(movie))),
                )

        await asyncio.to_thread(write)

    async def cursor(self, update: int | None = None) -> int | None:
        def access() -> int | None:
            with closing(self._connect()) as db, db:
                db.execute("CREATE TABLE IF NOT EXISTS movie_cursors (scope TEXT PRIMARY KEY, cursor INTEGER)")
                if update is not None:
                    db.execute("INSERT INTO movie_cursors VALUES (?, ?) ON CONFLICT(scope) DO UPDATE SET cursor = max(cursor, excluded.cursor)",
                               (self.scope, update))
                row = db.execute("SELECT cursor FROM movie_cursors WHERE scope = ?", (self.scope,)).fetchone()
                return row[0] if row else None

        return await asyncio.to_thread(access)

    async def watching(self, *, recover=False) -> list[PendingMovie]:
        def read() -> list[PendingMovie]:
            with closing(self._connect()) as db:
                predicate = "status NOT IN ('done','expired','cancelled','rejected')" if recover else "status = 'watching'"
                rows = db.execute(f"SELECT data FROM movie_occurrences WHERE scope = ? AND {predicate}", (self.scope,))
                return [PendingMovie(**json.loads(row[0])) for row in rows]

        return await asyncio.to_thread(read)

    async def transition(self, movie, before, after, result=None) -> bool:
        def write() -> bool:
            with closing(self._connect()) as db, db:
                changed = db.execute(
                    "UPDATE movie_occurrences SET status=?,result=? WHERE scope=? AND occurrence=? AND status=?",
                    (after, result, self.scope, movie.occurrence, before),
                ).rowcount
                return changed == 1

        return await asyncio.to_thread(write)

    async def cancel(self, movie: PendingMovie) -> bool:
        """Cancel a watch before playback is dispatched; active effects stay uncertain."""
        def write() -> bool:
            with closing(self._connect()) as db, db:
                changed = db.execute(
                    "UPDATE movie_occurrences SET status='cancelled',result=NULL "
                    "WHERE scope=? AND occurrence=? AND status IN ('watching','ready','decision','approved')",
                    (self.scope, movie.occurrence),
                ).rowcount
                return changed == 1

        return await asyncio.to_thread(write)

    async def claim(self, movie: PendingMovie) -> bool:
        status = 'expired' if movie.expires <= time() else 'ready'
        return await self.transition(movie, 'watching', status) and status == 'ready'

    async def state(self, movie):
        def read():
            with closing(self._connect()) as db:
                return db.execute('SELECT status,result FROM movie_occurrences WHERE scope=? AND occurrence=?',
                                  (self.scope, movie.occurrence)).fetchone()
        return await asyncio.to_thread(read)

    @contextmanager
    def delivery_lock(self, movie):
        # Kernel releases ownership on process exit, including during a prompt or playback.
        key = hashlib.sha256(json.dumps([self.scope, movie.occurrence]).encode()).hexdigest()
        fd = os.open(self.path.with_name(f'{self.path.name}.{key}.lock'), os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW, 0o600)
        try:
            try:
                fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                yield False
            else:
                yield True
        finally:
            os.close(fd)

    async def deliver(self, movie, interaction, play):
        """Retry interrupted notifications/prompts; never retry an ambiguous display command."""
        with self.delivery_lock(movie) as owned:
            if not owned:
                return 'Another watcher is handling this movie.'
            status, result = await self.state(movie)
            if status == 'cancelled':
                return f'The watch for {movie.title} was canceled.'
            if status == 'ready':
                await interaction.notify(f'{movie.title} is now in Jellyfin.')
                if not await self.transition(movie, 'ready', 'decision'):
                    return f'The watch for {movie.title} was canceled.'
                status = 'decision'
            if status == 'decision':
                if movie.autoplay_until:
                    approved = time() <= movie.autoplay_until
                else:
                    approved = not movie.external and await interaction.confirm(f'Would you like to play {movie.title}?')
                if approved:
                    if not await self.transition(movie, 'decision', 'approved'):
                        return f'The watch for {movie.title} was canceled.'
                    status = 'approved'
                else:
                    result = f'{movie.title} is available whenever you are ready.'
                    if not await self.transition(movie, 'decision', 'result', result):
                        return f'The watch for {movie.title} was canceled.'
                    status = 'result'
            if status == 'approved':
                if movie.autoplay_until and time() > movie.autoplay_until:
                    result = 'The automatic playback window has ended.'
                else:
                    if not await self.transition(movie, 'approved', 'playing'):
                        return f'The watch for {movie.title} was canceled.'
                    status = 'playing'
                    result = await play()
                await self.transition(movie, status, 'result', result)
                status = 'result'
            elif status == 'playing':
                result = f'I could not verify playback of {movie.title}. Check the display before trying again.'
                await self.transition(movie, 'playing', 'result', result)
                status = 'result'
            if status == 'result':
                await interaction.notify(result)
                await self.transition(movie, 'result', 'done', result)
            return result or 'The movie watch has ended.'
