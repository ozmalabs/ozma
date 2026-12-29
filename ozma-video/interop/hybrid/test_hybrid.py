# SPDX-License-Identifier: AGPL-3.0-only
import unittest

from benchmark import apply, residual, run


class HybridTest(unittest.TestCase):
    def test_wasm_fixture(self):
        # ozma-video-wasm/src/reconstruct.rs::ovd1_fixture_and_empty_sidecar
        base = bytes([255, 0, 12, 255])
        target = bytes([1, 0, 11, 255])
        packet = bytes.fromhex('4f56443177c1bf9164db5269000201ff613810c3c0b66208')
        self.assertEqual(residual(base, target), packet)
        self.assertEqual(apply(base, packet), target)
        self.assertEqual(residual(target, target), b'')
        self.assertEqual(apply(target, b''), target)
        with self.assertRaises(ValueError):
            apply(target, packet)
        with self.assertRaises(ValueError):
            apply(base, packet[:-1] + b'\x00')

    def test_gap_and_threshold(self):
        base = bytes(256)
        target = bytes(128) + bytes([9]) + bytes(126) + bytes([8])
        packet = residual(base, target, 8)
        self.assertEqual(packet[12:-8], bytes([128, 1, 9]))
        self.assertEqual(apply(base, packet), target[:-1] + b'\x00')

    def test_localhost(self):
        regions = run(8)['regions']
        self.assertEqual(len(regions), 4)
        for tile in regions:
            rows = {r['mode']: r for r in tile['candidates']}
            self.assertEqual(len(rows), 11)
            for codec in ('avc', 'hevc', 'av1'):
                self.assertGreater(rows[codec]['payload_bytes'], 0)
                self.assertEqual(rows[codec + '+exact']['wrong_pixels'], 0)
                self.assertLessEqual(rows[codec + '+bounded']['max_abs'], 8)
            for policy, limit in [('exact', 0), ('bounded', 8)]:
                winner = rows[tile[policy]]
                self.assertLessEqual(winner['max_abs'], limit)
                self.assertEqual(winner['payload_bytes'], min(
                    r['payload_bytes'] for r in rows.values() if r['max_abs'] <= limit))


if __name__ == '__main__':
    unittest.main()
