"""Connection lifetime and transaction boundaries for the compatibility store."""
import sqlite3
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch

from controller.jellyfin_compat import JellyfinCompatibilityRuntime


class TrackedConnection(sqlite3.Connection):
    def __init__(self, *args, **kwargs):
        super().__init__(*args, **kwargs)
        self.statements = []
        self.set_trace_callback(self.statements.append)

    def close(self):
        self.statements.append('CLOSE')
        super().close()


class CompatibilityConnections(unittest.TestCase):
    def setUp(self):
        scratch = TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.path = Path(scratch.name).resolve() / 'compat.sqlite'
        self.connections = []
        self.factory = TrackedConnection
        connect = sqlite3.connect

        def track(*args, **kwargs):
            db = connect(*args, **kwargs, factory=self.factory)
            self.connections.append(db)
            return db

        mock = patch('controller.jellyfin_compat.sqlite3.connect', side_effect=track)
        mock.start()
        self.addCleanup(mock.stop)
        self.addCleanup(self.release_handles)
        self.runtime = JellyfinCompatibilityRuntime(user_manager=None, database_path=self.path)

    def release_handles(self):
        # Also clean up on the unpatched baseline, after the assertions.
        for db in self.connections:
            sqlite3.Connection.close(db)

    def assert_closed(self, db):
        with self.assertRaises(sqlite3.ProgrammingError):
            sqlite3.Connection.execute(db, 'SELECT 1')
        self.assertEqual(db.statements.count('CLOSE'), 1)

    def test_init_write_and_read_close_before_return(self):
        item = self.runtime.compat_item_id('viewer', 'scope', 'jellyfin', 'episode')
        self.assertEqual(self.runtime.resolve_compat_item_id('viewer', 'scope', item),
                         ('jellyfin', 'episode'))
        self.assertTrue(self.runtime.server_id)
        self.assertEqual(len(self.connections), 4)
        for db in self.connections:
            self.assert_closed(db)
        self.assertEqual(self.connections[1].statements[-2:], ['COMMIT', 'CLOSE'])

    def test_exception_rolls_back_before_close(self):
        with self.assertRaisesRegex(RuntimeError, 'abort fixture'):
            with self.runtime._connect() as db:
                db.execute('BEGIN IMMEDIATE')
                db.execute("INSERT INTO compat_meta VALUES ('fixture', 'pending')")
                raise RuntimeError('abort fixture')
        self.assert_closed(db)
        self.assertEqual(db.statements[-2:], ['ROLLBACK', 'CLOSE'])
        with self.runtime._connect() as check:
            self.assertIsNone(check.execute("SELECT value FROM compat_meta WHERE key='fixture'").fetchone())
        self.assert_closed(check)

    def test_failed_commit_rolls_back_and_closes(self):
        with self.assertRaises(sqlite3.IntegrityError):
            with self.runtime._connect() as db:
                db.execute('PRAGMA foreign_keys=ON')
                db.execute('CREATE TEMP TABLE parent (id INTEGER PRIMARY KEY)')
                db.execute('CREATE TEMP TABLE child (id INTEGER REFERENCES parent(id) '
                           'DEFERRABLE INITIALLY DEFERRED)')
                db.execute('INSERT INTO child VALUES (42)')
        self.assert_closed(db)
        self.assertEqual(db.statements[-3:], ['COMMIT', 'ROLLBACK', 'CLOSE'])

    def test_setup_error_closes_before_yield(self):
        class BrokenSetup(TrackedConnection):
            def execute(self, *args, **kwargs):
                raise sqlite3.OperationalError('fixture setup')

        self.factory = BrokenSetup
        with self.assertRaisesRegex(sqlite3.OperationalError, 'fixture setup'):
            with self.runtime._connect():
                self.fail('setup failed before yielding')
        self.assert_closed(self.connections[-1])
