# SPDX-License-Identifier: AGPL-3.0-only
"""Compare tiled OVO1 input against live delivery and a cold SQLite replay."""

import argparse
from contextlib import closing
from pathlib import Path
import struct
import sys
import tempfile

if __package__:
    from .ovo_archive import Archive, HEADER, MAX_PACKET
else:
    from ovo_archive import Archive, HEADER, MAX_PACKET


def records(stream):
    while True:
        prefix = stream.read(4)
        if not prefix:
            return
        length = int.from_bytes(prefix, 'big')
        if len(prefix) != 4 or not 4 + HEADER.size <= length <= 4 + MAX_PACKET:
            raise ValueError('invalid record length')
        body = stream.read(length)
        if len(body) != length:
            raise ValueError('truncated record')
        yield int.from_bytes(body[:4], 'big'), body[4:]


def verify(stream, *, max_bytes=128 << 20, max_records=65536, max_tiles=4096, export=None):
    def allow(consumer, revision, tile, mode):
        return consumer == mode and revision == 1

    with tempfile.TemporaryDirectory() as tmp, tempfile.TemporaryFile() as original:
        path = Path(tmp) / 'archive.db'
        limits = dict(max_bytes=max_bytes, max_records=max_records, max_tiles=max_tiles)
        count = used = 0
        with closing(Archive(path, **limits)) as archive:
            live = archive.subscribe(1, 'live', allow, live=True)
            for tile, packet in records(stream):
                count += 1
                used += len(packet)
                if count > max_records or used > max_bytes:
                    raise ValueError('stream exceeds full replay budget')
                if not archive.append(1, tile, packet):
                    raise ValueError(f'broken dependency at record {count}')
                if live.pull() != (tile, packet):
                    raise AssertionError(f'live mismatch at record {count}')
                original.write(struct.pack('>II', len(packet) + 4, tile))
                original.write(packet)
            if not count:
                raise ValueError('empty stream')
        original.seek(0)
        with closing(Archive(path, **limits)) as archive:
            replay = archive.subscribe(1, 'replay', allow)
            for index, expected in enumerate(records(original), 1):
                actual = replay.pull()
                if actual != expected:
                    raise AssertionError(f'replay mismatch at record {index}')
                if export is not None:
                    tile, packet = actual
                    export.write(struct.pack('>II', len(packet) + 4, tile))
                    export.write(packet)
            if replay.pull() is not None:
                raise AssertionError('unexpected extra record')
        return count


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('stream', nargs='?', type=argparse.FileType('rb'), default=sys.stdin.buffer)
    parser.add_argument('--max-bytes', type=int, default=128 << 20)
    parser.add_argument('--max-records', type=int, default=65536)
    parser.add_argument('--max-tiles', type=int, default=4096)
    print(f'{verify(**vars(parser.parse_args()))} records identical live and after restart')
