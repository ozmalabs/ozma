# SPDX-License-Identifier: AGPL-3.0-only
"""Local, single-owner OVO1 archive. One publication per database."""

import sqlite3
import struct


HEADER = struct.Struct('>4sBQQQHHHHI')
MAX_RGBA = 64 << 20
MAX_PACKET = HEADER.size + 20 + 2 * MAX_RGBA


def inspect(packet):
    if type(packet) is not bytes or not HEADER.size <= len(packet) <= MAX_PACKET:
        raise ValueError('invalid packet size or type')
    if packet.startswith(b'OVT1'):
        _,epoch,revision,base,seq,w,h=struct.unpack_from('>4sQQQQHH',packet)
        if (not revision or seq != base+1 or not base or not 0<w<=8192 or not 0<h<=8192
                or not 58<=len(packet)<=57+w*h*4 or w*h*4>MAX_RGBA):
            raise ValueError('invalid temporal dependency')
        return 3,epoch,base,seq,w,h
    magic, kind, epoch, base, seq, x, y, w, h, length = HEADER.unpack_from(packet)
    size = w * h * 4
    if (magic != b'OVO1' or kind > 2 or length != len(packet) - HEADER.size
            or not 0 < size <= MAX_RGBA or x + w > 8192 or y + h > 8192):
        raise ValueError('invalid OVO1 header')
    if (kind == 0 and (base or x or y)) or (kind and seq != base + 1):
        raise ValueError('invalid dependency')
    if kind != 2 and length != size:
        raise ValueError('invalid RGBA length')
    if kind == 2 and length and not (22 <= length <= 20 + 2 * size
                                     and packet.startswith(b'OVD1', HEADER.size)):
        raise ValueError('invalid residual envelope')
    return kind, epoch, base, seq, x + w, y + h


class Archive:
    def __init__(self, path, *, max_bytes=128 << 20, max_records=65536, max_tiles=4096):
        limits = max_bytes, max_records, max_tiles
        if any(type(v) is not int or not 0 < v < 2**63 for v in limits):
            raise ValueError('invalid archive limits')
        self.max_bytes, self.max_records, self.max_tiles = limits
        db = self.db = sqlite3.connect(path)
        try:
            db.executescript('''
                CREATE TABLE IF NOT EXISTS state (
                    revision INTEGER, used INTEGER, records INTEGER,
                    byte_limit INTEGER, record_limit INTEGER, tile_limit INTEGER);
                CREATE TABLE IF NOT EXISTS head (
                    tile INTEGER PRIMARY KEY, position BLOB, width INTEGER,
                    height INTEGER, blocked INTEGER);
                CREATE TABLE IF NOT EXISTS log (
                    id INTEGER PRIMARY KEY AUTOINCREMENT, tile INTEGER, packet BLOB);
            ''')
            with db:
                db.execute('BEGIN IMMEDIATE')
                row = db.execute('SELECT * FROM state').fetchone()
                if row is None:
                    db.execute('INSERT INTO state VALUES (1,0,0,?,?,?)', limits)
                elif row[3:] != limits:
                    raise ValueError('reopen with original archive limits')
        except BaseException:
            db.close()
            raise

    def close(self):
        self.db.close()

    @property
    def revision(self):
        return self.db.execute('SELECT revision FROM state').fetchone()[0]

    def withdraw(self, revision):
        """Invalidate all handles and remove this revision's records atomically."""
        with self.db as db:
            db.execute('BEGIN IMMEDIATE')
            if revision != self.revision:
                raise PermissionError('stale revision')
            db.execute('DELETE FROM log')
            db.execute('DELETE FROM head')
            db.execute('UPDATE state SET revision=?, used=0, records=0', (revision + 1,))
        return revision + 1

    def append(self, revision, tile, packet):
        """Trusted ingest. False means stale or missing dependency; request a seed."""
        if type(tile) is not int or not 0 <= tile < 2**32:
            raise ValueError('invalid tile')
        kind, epoch, base, seq, right, bottom = inspect(packet)
        if len(packet) > self.max_bytes:
            raise ValueError('operation exceeds retention budget')
        # Big-endian bytes preserve unsigned u64 order beyond SQLite's signed range.
        position = struct.pack('>QQ', epoch, seq)
        with self.db as db:
            db.execute('BEGIN IMMEDIATE')
            current, used, count = db.execute('SELECT revision,used,records FROM state').fetchone()
            if revision != current:
                raise PermissionError('stale revision')
            if kind==3 and revision!=int.from_bytes(packet[12:20],'big'):
                raise PermissionError('wrong temporal revision')
            head = db.execute('SELECT position,width,height,blocked FROM head WHERE tile=?',
                              (tile,)).fetchone()
            if head and position <= head[0]:
                return False
            if kind:
                if not head:
                    return False
                previous, width, height, blocked = head
                if blocked or previous != struct.pack('>QQ', epoch, base):
                    db.execute('UPDATE head SET blocked=1 WHERE tile=?', (tile,))
                    return False
                if right > width or bottom > height or (kind==3 and (right,bottom)!=(width,height)):
                    raise ValueError('rectangle outside seed')
            else:
                if not head and db.execute('SELECT count(*) FROM head').fetchone()[0] >= self.max_tiles:
                    raise ValueError('tile limit reached')
                width, height = right, bottom
                if head and head[0][:8] == position[:8] and head[1:3] != (width, height):
                    raise ValueError('seed resized within epoch')
            while count >= self.max_records or used + len(packet) > self.max_bytes:
                oldest, size = db.execute('SELECT id,length(packet) FROM log ORDER BY id LIMIT 1').fetchone()
                db.execute('DELETE FROM log WHERE id=?', (oldest,))
                used -= size
                count -= 1
            db.execute('INSERT INTO log(tile,packet) VALUES (?,?)', (tile, packet))
            db.execute('INSERT OR REPLACE INTO head VALUES (?,?,?,?,0)',
                       (tile, position, width, height))
            db.execute('UPDATE state SET used=?, records=?', (used + len(packet), count + 1))
        return True

    def subscribe(self, revision, consumer, authorize, *, live=False, after=0):
        return Reader(self, revision, consumer, authorize, live, after)


class Reader:
    """Pull one authorized operation at a time. No per-reader packet queue."""

    def __init__(self, archive, revision, consumer, authorize, live, after):
        if revision != archive.revision:
            raise PermissionError('stale revision')
        self.archive, self.revision = archive, revision
        self.consumer, self.authorize = consumer, authorize
        self.mode = 'live' if live else 'replay'
        tail = archive.db.execute('SELECT coalesce(max(id),0) FROM log').fetchone()[0]
        self.offset = tail if live else after
        self.end = 2**63 - 1 if live else tail
        self.references = {}

    def reset(self, tile):
        """After decoder or downstream loss, skip this tile until its next seed."""
        self.references.pop(tile, None)

    def pull(self):
        while True:
            if self.archive.revision != self.revision:
                self.references.clear()
                raise PermissionError('withdrawn revision')
            row = self.archive.db.execute(
                'SELECT id,tile,packet FROM log WHERE id>? AND id<=? ORDER BY id LIMIT 1',
                (self.offset, self.end)).fetchone()
            if not row:
                return None
            self.offset, tile, packet = row
            try:
                allowed = self.authorize(self.consumer, self.revision, tile, self.mode)
            except Exception:
                allowed = False
            if self.archive.revision != self.revision:
                self.references.clear()
                raise PermissionError('withdrawn revision')
            kind, epoch, base, seq, _, _ = inspect(packet)
            if allowed is not True or (kind and self.references.get(tile) != (epoch, base)):
                self.references.pop(tile, None)
                continue
            self.references[tile] = epoch, seq
            return tile, packet
