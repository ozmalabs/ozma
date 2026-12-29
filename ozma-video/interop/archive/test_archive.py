# SPDX-License-Identifier: AGPL-3.0-only
import io
from pathlib import Path
import struct
import tempfile
import unittest

if __package__:
    from .ovo_archive import Archive, HEADER
    from .verify import verify
else:
    from ovo_archive import Archive, HEADER
    from verify import verify


def frame(seq, kind=0, epoch=2**64 - 1, x=0):
    w = 2 if kind == 0 else 1
    rgba = bytes((seq & 255, 0, 128, 255)) * w if kind != 2 else b''
    return HEADER.pack(b'OVO1', kind, epoch, seq - 1 if kind else 0,
                       seq, x, 0, w, 1, len(rgba)) + rgba


def record(tile, packet):
    return struct.pack('>II', len(packet) + 4, tile) + packet


def allow(*args):
    return True


class Tests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.path = Path(tmp.name) / 'log.db'

    def open(self, **limits):
        archive = Archive(self.path, **limits)
        self.addCleanup(archive.close)
        return archive

    def test_binary_stream(self):
        data = b''.join(record(tile, frame(2**63 + i, kind))
                        for i, kind in enumerate([0, 1, 2, 0, 1]) for tile in (0, 2**32 - 1))
        self.assertEqual(verify(io.BytesIO(data)), 10)
        for bad in (b'', data[:-1], data + b'\0', b'\xff' * 4,
                    record(1, frame(1)[1:]), record(1, frame(2, 1))):
            with self.assertRaises(ValueError):
                verify(io.BytesIO(bad))

    def test_independent_authority(self):
        a = self.open()
        grants = {('one', 1, 7, 'live'), ('two', 1, 8, 'live')}
        def guard(*args):
            if args not in grants:
                raise PermissionError
            return True
        one, two = [a.subscribe(1, name, guard, live=True) for name in ('one', 'two')]
        for tile in (7, 8):
            a.append(1, tile, frame(1))
        self.assertEqual(one.pull(), (7, frame(1)))
        self.assertEqual(two.pull(), (8, frame(1)))
        a.append(1, 7, frame(2, 1))
        grants.clear()
        self.assertIsNone(one.pull())
        grants.add(('one', 1, 7, 'live'))
        a.append(1, 7, frame(3, 2))
        self.assertIsNone(one.pull())
        a.append(1, 7, frame(4))
        self.assertEqual(one.pull(), (7, frame(4)))
        self.assertIsNone(a.subscribe(1, 'one', guard).pull())

    def test_gap_restart_epoch_and_seek(self):
        a = self.open()
        self.assertTrue(a.append(1, 0, frame(1, epoch=1)))
        self.assertFalse(a.append(1, 0, frame(3, 1, 1)))
        a.close()
        a = self.open()
        self.assertFalse(a.append(1, 0, frame(2, 1, 1)))
        self.assertTrue(a.append(1, 0, frame(4, epoch=1)))
        self.assertTrue(a.append(1, 0, frame(5, 1, 1)))
        self.assertFalse(a.append(1, 0, frame(6, 1, 2)))
        self.assertTrue(a.append(1, 0, frame(1, epoch=2)))
        self.assertFalse(a.append(1, 0, frame(8, epoch=1)))
        self.assertEqual(a.subscribe(1, 'x', allow, after=2).pull(), (0, frame(1, epoch=2)))

    def test_retention(self):
        for limits in (dict(max_records=2), dict(max_bytes=98)):
            with self.subTest(limits=limits):
                self.path = self.path.with_suffix('.' + next(iter(limits)))
                a = self.open(max_tiles=1, **limits)
                slow = a.subscribe(1, 'slow', allow, live=True)
                for seq, kind in enumerate([0, 1, 2, 0], 1):
                    a.append(1, 0, frame(seq, kind))
                    if seq == 1:
                        self.assertEqual(slow.pull(), (0, frame(1)))
                for reader in (slow, a.subscribe(1, 'late', allow)):
                    self.assertEqual(reader.pull(), (0, frame(4)))
                    self.assertIsNone(reader.pull())
                with self.assertRaises(ValueError):
                    a.append(1, 1, frame(1))

    def test_decoder_loss_and_replay_cutoff(self):
        a = self.open()
        for tile in (0, 1):
            a.append(1, tile, frame(1))
        a.close()
        a = self.open()
        for tile in (0, 1):
            self.assertTrue(a.append(1, tile, frame(2, 1)))
        a.append(1, 0, frame(3))
        replay = a.subscribe(1, 'x', allow)
        a.append(1, 0, frame(4))
        self.assertEqual(replay.pull(), (0, frame(1)))
        replay.reset(0)
        self.assertEqual(replay.pull(), (1, frame(1)))
        self.assertEqual(replay.pull(), (1, frame(2, 1)))
        self.assertEqual(replay.pull(), (0, frame(3)))
        self.assertIsNone(replay.pull())

    def test_withdraw(self):
        a = self.open()
        live = a.subscribe(1, 'x', allow, live=True)
        a.append(1, 0, frame(1))
        def revoke(*args):
            a.withdraw(1)
            return True
        replay = a.subscribe(1, 'x', revoke)
        for reader in (replay, live):
            with self.assertRaises(PermissionError):
                reader.pull()
        a.close()
        a = self.open()
        with self.assertRaises(PermissionError):
            a.append(1, 0, frame(2))
        self.assertIsNone(a.subscribe(2, 'x', allow).pull())
        self.assertFalse(a.append(2, 0, frame(2, 1)))
        self.assertTrue(a.append(2, 0, frame(1)))

    def test_bad_packets(self):
        a = self.open(max_bytes=49)
        a.append(1, 0, frame(1))
        for packet in (frame(2, 1, x=2), frame(2)[:-1], frame(2, 3),
                       frame(2) + b'x', b'XXXX' + frame(2)[4:]):
            with self.assertRaises(ValueError):
                a.append(1, 0, packet)
        self.assertTrue(a.append(1, 0, frame(2, 1)))


if __name__ == '__main__':
    unittest.main()
