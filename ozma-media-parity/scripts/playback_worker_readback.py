# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Read a stopped disposable Unix worker's playback binding through Python."""
from contextlib import closing
import json
from pathlib import Path
import sqlite3
import sys
from tempfile import TemporaryDirectory

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
from controller.media_playback import _OFFER_BINDING_FIELDS, PlaybackError
from controller.media_playback_sqlite import SqlitePlaybackOwnerRegistry


def readback(generation):
    root = Path.cwd()
    assert generation in (1, 2) and root.stat().st_mode & 0o077 == 0
    with closing(sqlite3.connect('file:index/native.sqlite?mode=ro', uri=True)) as index:
        payload, = index.execute("SELECT payload FROM media_delivery_offers "
                                 "WHERE principal_scope='local' AND offer_id='offer'").fetchone()
    offer = json.loads(payload)
    with TemporaryDirectory() as private:
        path = Path(private) / 'registry.sqlite'
        path.touch(mode=0o600)
        with closing(sqlite3.connect('file:registry/native.sqlite?mode=ro', uri=True)) as source, \
                closing(sqlite3.connect(path)) as copy:
            assert source.execute('PRAGMA application_id').fetchone() == (0x4f5a5057,)
            source.backup(copy)
            session, = copy.execute("SELECT session_id FROM playback_owner_sessions "
                                    "WHERE active=1 AND owner_id='second' AND state='playing' "
                                    "AND last_sequence=1").fetchall()
        now = float((root / 'playback-clock').read_text())
        registry = SqlitePlaybackOwnerRegistry(path, ttl_seconds=10, max_sessions=4, clock=lambda: now)
        viewer = dict(principal_scope='local', principal_user_id='alice', session_id=session[0])
        binding = registry.lookup_binding(**viewer)
        assert binding.generation == generation + 1 and binding.grant_id == 'grant'
        assert binding.offer_binding == tuple((key, offer[key]) for key in _OFFER_BINDING_FIELDS)
        assert registry.read_session(**viewer).active
        lease = json.load(sys.stdin)
        assert lease['session_id'] == session[0] and lease['generation'] == binding.generation
        command = dict(**viewer, lease_token=lease['lease_token'], generation=binding.generation,
                       event='paused', sequence=2, position_ms=325)
        assert registry.record_event(**command).state == 'paused'
        try:
            registry.record_event(**command)
        except PlaybackError as exc:
            assert exc.status_code == 409
        else:
            raise AssertionError('Python accepted a replayed event')
        assert registry.record_event(**(command | dict(event='closed', sequence=3))).state == 'closed'
        assert not registry.read_session(**viewer).active


if __name__ == '__main__':
    readback(int(sys.argv[1]))
