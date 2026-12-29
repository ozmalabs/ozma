"""Local restart journal for a single mesh activity coordinator."""
import sqlite3
from contextlib import contextmanager
from time import time


class ActivityJournal:
    """One instance per controller lifetime. Opening another fences this one."""
    def __init__(self, path, *, wall=time):
        self.wall = wall
        self.db = sqlite3.connect(path, timeout=1, isolation_level=None)
        try:
            self.db.executescript('''
                CREATE TABLE IF NOT EXISTS authority(
                    singleton INTEGER PRIMARY KEY CHECK(singleton=1), epoch INTEGER, version INTEGER);
                INSERT OR IGNORE INTO authority VALUES(1,0,0);
                CREATE TABLE IF NOT EXISTS watermark(
                    owner TEXT, activity TEXT, revision INTEGER, PRIMARY KEY(owner,activity));
                CREATE TABLE IF NOT EXISTS reservation(
                    occurrence TEXT PRIMARY KEY, expires REAL NOT NULL);
            ''')
            with self._write(starting=True):
                self.db.execute('UPDATE authority SET epoch=epoch+1')
                self.epoch = self._epoch()
        except Exception:
            self.close()
            raise

    def close(self):
        self.db.close()

    def _epoch(self):
        return self.db.execute('SELECT epoch FROM authority').fetchone()[0]

    def check(self):
        if self._epoch() != self.epoch:
            raise RuntimeError('Activity coordinator superseded')

    @contextmanager
    def _write(self, *, starting=False):
        self.db.execute('BEGIN IMMEDIATE')
        try:
            if not starting:
                self.check()
            yield
            self.db.commit()
        except BaseException:
            self.db.rollback()
            raise

    def watermarks(self, owners):
        self.check()
        return {key:rev for owner,key,rev in self.db.execute('SELECT * FROM watermark')
                if owners.get(key) == owner}

    def observe(self, owner, key, revision):
        with self._write():
            changed = self.db.execute('''INSERT INTO watermark VALUES(?,?,?)
                ON CONFLICT(owner,activity) DO UPDATE SET revision=excluded.revision
                WHERE excluded.revision > watermark.revision''', (owner,key,revision))
            if changed.rowcount != 1:
                raise ValueError('Stale activity revision')

    def version(self, minimum):
        with self._write():
            previous = self.db.execute('SELECT version FROM authority').fetchone()[0]
            value = max(previous+1,minimum)
            if value > 0xffffffff:
                raise OverflowError('Display version exhausted')
            self.db.execute('UPDATE authority SET version=?',(value,))
            return value

    def reserve(self, occurrence, remaining):
        with self._write():
            now = self.wall()
            self.db.execute('DELETE FROM reservation WHERE expires<=?',(now,))
            if self.db.execute('SELECT count(*) FROM reservation').fetchone()[0] >= 1024:
                return False
            return self.db.execute('INSERT OR IGNORE INTO reservation VALUES(?,?)',
                                   (occurrence,now+remaining)).rowcount == 1
