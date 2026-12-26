# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Instrument only the disposable first Python owner for crash and drain tests."""
from datetime import datetime, timezone
import os
from pathlib import Path
import re
import socket
import sqlite3
import sys
from unittest.mock import patch

root = Path.cwd()
assert not sys.flags.optimize and re.fullmatch(r'ozma-post-\d+-\d+', root.name)
assert root.stat().st_uid == os.getuid() and root.stat().st_mode & 0o077 == 0
phase = (root / 'private/owner').read_text()
stall = False
if phase == 'supervised':
    point = (root / 'private/orphan').read_text()
    assert point in ('before', 'after', 'missing', 'stall-before', 'stall-after', 'stall-missing')
    stall = point.startswith('stall-')
    phase = 'drain'
assert phase in ('python-before', 'python-after', 'drain')
os.umask(0o077)
sys.path.insert(0, str(Path(__file__).resolve().parents[2] / 'scripts'))
import ozma_media_service

connect = sqlite3.connect


class BarrierConnection(sqlite3.Connection):
    pending = None

    def execute(self, sql, parameters=()):
        if sql.lstrip().startswith('INSERT INTO media_playback_progress ('):
            scope, work, edition, position, duration, watched, at = parameters
            assert (scope, work, edition) == ('viewer:fixture-user-1', 'movie:tmdb:1001', 'jellyfin:fx-a')
            target = (875, 1000, 0) if phase == 'drain' else (1000, 1000, 1)
            assert (position, duration, watched) in ((899, 1000, 0), target)
            with (root / 'private/python-attempts').open('a') as log:
                print(position, file=log)
            if position == target[0]:
                assert datetime.fromisoformat(at).tzinfo == timezone.utc
                self.pending = at
        return super().execute(sql, parameters)

    def __exit__(self, *exc):
        if self.pending is None or exc[0] is not None:
            return super().__exit__(*exc)
        # The real handler has executed its upsert and the audit trigger.
        assert self.in_transaction
        assert self.execute('SELECT * FROM owner_audit ORDER BY rowid').fetchall() == [
            ('INSERT', 899), ('UPDATE', 875 if phase == 'drain' else 1000)]
        if phase == 'drain':
            with socket.socket(socket.AF_UNIX) as gate:
                gate.settimeout(15)
                gate.connect(str(root / 'private/python.sock'))
                if stall:
                    gate.sendall((self.pending + '\n').encode())
                gate.sendall(b'before')
                assert gate.recv(1) == b'C'
                result = super().__exit__(*exc)
                assert not self.in_transaction
                gate.sendall(b'after')
                assert gate.recv(1) == b'R'
                return result
        if phase == 'python-after':
            super().__exit__(*exc)
            assert not self.in_transaction
        with socket.socket(socket.AF_UNIX) as gate:
            gate.settimeout(15)
            gate.connect(str(root / 'private/python.sock'))
            gate.sendall(f'{phase} {self.pending}\n'.encode())
            gate.recv(1)
        raise AssertionError('progress barrier released without SIGKILL')


def instrument(database, *args, **kwargs):
    if database == root / 'index/native.sqlite':
        assert 'factory' not in kwargs
        kwargs['factory'] = BarrierConnection
    return connect(database, *args, **kwargs)


with patch.object(sqlite3, 'connect', instrument):
    sys.exit(ozma_media_service.main(['run', '--root', str(root)]))
