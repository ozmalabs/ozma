import unittest

from controller.picture_mix import compose


BLACK = (0, 0, 0)
WHITE = (255, 255, 255)
PQ100 = (520, 520, 520)  # nearest full-range ST 2084 code for 100 cd/m²


class PictureMixTests(unittest.TestCase):
    def test_video_with_ui_and_subtitles(self):
        video = {'format': 'hdr10', 'pixels': [
            [(7, 300, 750), BLACK, PQ100], [BLACK, BLACK, PQ100]]}
        ui = {'format': 'sdr', 'pixels': [[(255, 255, 255, 0), WHITE, (255, 0, 0)]]}
        subtitles = {'format': 'sdr', 'x': 1, 'y': 1, 'opacity': 0.5,
                     'pixels': [[WHITE, (*WHITE, 128)]]}
        self.assertEqual(compose([video, ui, subtitles], output='hdr10'), [
            [(7, 300, 750), (594,) * 3, (545, 335, 225)],
            [BLACK, (521,) * 3, (544,) * 3]])

    def test_hdr_inset_on_sdr(self):
        desktop = {'format': 'sdr', 'pixels': [
            [(20, 40, 60), WHITE, BLACK], [(255, 0, 0), BLACK, BLACK]]}
        inset = {'format': 'hdr10', 'x': 1, 'y': 1, 'pixels': [[PQ100, (500, 400, 300)]]}
        self.assertEqual(compose([desktop, inset], output='sdr'), [
            [(20, 40, 60), WHITE, BLACK], [(255, 0, 0), (186,) * 3, (201, 94, 47)]])

    def test_peak_and_sdr_clip_only_after_blending(self):
        # 10,000 nits at 1% over black gives 100 nits on either target.
        layer = {'format': 'hdr10', 'pixels': [[(1023,) * 3]]}
        self.assertEqual(compose([layer], output='hdr10'), [[(769,) * 3]])
        self.assertEqual(compose([layer], output='sdr'), [[WHITE]])
        layer['opacity'] = 0.01
        self.assertEqual(compose([layer], output='hdr10'), [[PQ100]])
        self.assertEqual(compose([layer], output='sdr'), [[(186,) * 3]])

    def test_shoulder_highlight_gradation(self):
        # Nearest PQ codes for 203, 400, 600 and 1000 cd/m².
        ramp = [[(code,) * 3 for code in (594, 668, 712, 769)]]
        layer = {'format': 'hdr10', 'pixels': ramp}
        self.assertEqual(compose([layer], output='sdr', tone_map='shoulder'),
                         [[(code,) * 3 for code in (225, 240, 245, 249)]])
        self.assertEqual(compose([layer], output='sdr', tone_map='clip'), [[WHITE] * 4])
        self.assertEqual(compose([layer], output='hdr10', tone_map='shoulder'), ramp)
        with self.assertRaises(ValueError):
            compose([layer], output='sdr', tone_map='unknown')

    def test_shoulder_shared_gain_after_blending(self):
        video = {'format': 'hdr10', 'pixels': [[(769, 700, 650), (1023,) * 3]]}
        overlay = {'format': 'sdr', 'pixels': [[BLACK]], 'x': 1, 'opacity': 0.99}
        # The second pixel blends down to 100 nits, below the knee.
        self.assertEqual(compose([video, overlay], output='sdr', tone_map='shoulder'),
                         [[(251, 160, 131), (186,) * 3]])

    def test_shoulder_leaves_sdr_only_pixels_unchanged(self):
        pixels = [[(i, 255 - i, i) for i in range(256)]]
        desktop = {'format': 'sdr', 'pixels': pixels}
        self.assertEqual(compose([desktop], output='sdr', tone_map='shoulder'), pixels)
        video = {'format': 'hdr10', 'pixels': [[(*PQ100, 0), PQ100]], 'x': 1}
        ui = {'format': 'sdr', 'pixels': [[pixels[0][2]]], 'x': 2}
        self.assertEqual(compose([desktop, video, ui], output='sdr', tone_map='shoulder'),
                         pixels)

    def test_srgb_transfer_and_white(self):
        layer = {'format': 'sdr', 'pixels': [[WHITE, (128,) * 3]]}
        self.assertEqual(compose([layer], output='hdr10'), [[(594,) * 3, (438,) * 3]])
        self.assertEqual(compose([layer], output='hdr10', sdr_white_nits=100)[0][0], PQ100)

    def test_all_pq_codes_round_trip(self):
        ramp = [[(i, 1023 - i, 1) for i in range(1024)]]
        layer = {'format': 'hdr10', 'pixels': ramp}
        self.assertEqual(compose([layer], output='hdr10', peak_nits=10000), ramp)

    def test_unsupported_formats(self):
        for fmt in ('dv', 'dolby_vision', 'hlg', 'DOVIWithHDR10'):
            with self.subTest(fmt=fmt):
                with self.assertRaises(ValueError):
                    compose([{'format': fmt, 'pixels': [[BLACK]]}], output='sdr')
                with self.assertRaises(ValueError):
                    compose([{'format': 'sdr', 'pixels': [[BLACK]]}], output=fmt)

    def test_invalid_layers_and_levels(self):
        base = {'format': 'sdr', 'pixels': [[BLACK]]}
        with self.assertRaises(ValueError):
            compose([], output='sdr')
        for changes in ({'pixels': []}, {'pixels': [[BLACK], []]}, {'pixels': [[(256, 0, 0)]]},
                        {'pixels': [[(*WHITE, -1)]]}, {'opacity': float('nan')}, {'opacity': 2},
                        {'x': 1}, {'y': -1}, {'x': 0.5}, {'transfer': 'hlg'}):
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                compose([base, {**base, **changes}], output='sdr')
        for white, peak in [(0, 1000), (203, 100), (203, 10001), (float('nan'), 1000)]:
            with self.subTest(white=white, peak=peak), self.assertRaises(ValueError):
                compose([base], output='hdr10', sdr_white_nits=white, peak_nits=peak)
