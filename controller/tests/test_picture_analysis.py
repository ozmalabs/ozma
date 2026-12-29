import json
import shutil
import subprocess

import pytest

from controller import picture_analysis as picture


def test_jellyfin():
    evidence = picture.describe({
        'Type': 'Episode', 'RunTimeTicks': 32000000, 'MediaSources': [{'MediaStreams': [
            {'Type': 'Audio', 'Codec': 'aac'},
            {'Type': 'Video', 'Codec': 'HEVC', 'Width': 3840, 'Height': 2160,
             'VideoRange': 'HDR', 'VideoRangeType': 'DOVIWithHDR10', 'BitDepth': 10,
             'AverageFrameRate': 23.976, 'BitRate': 45000000},
        ]}],
    })
    assert evidence['kind'] == 'episode'
    assert evidence['dynamic_range'] == 'dolby_vision'
    assert evidence['fps'] == 23.976
    assert evidence['duration_s'] == 3.2
    assert evidence['bit_depth'] == 10
    assert evidence['bitrate'] == 45000000


def test_ffprobe_stream_and_frame_side_data():
    evidence = picture.describe({'streams': [
        {'codec_type': 'video', 'disposition': {'attached_pic': 1}, 'width': 20},
        {'codec_type': 'video', 'index': 2, 'width': 1920, 'avg_frame_rate': '0/0',
         'r_frame_rate': '24000/1001', 'color_transfer': 'smpte2084',
         'side_data_list': [{'side_data_type': 'Mastering display metadata',
                             'max_luminance': '10000000/10000'}]},
    ], 'frames': [
        {'stream_index': 1, 'side_data_list': [{'side_data_type': 'DOVI configuration record'}]},
        {'stream_index': 2, 'side_data_list': [
            {'side_data_type': 'Content light level metadata', 'max_content': 900, 'max_average': 320},
            {'side_data_type': 'HDR Dynamic Metadata SMPTE2094-40 (HDR10+)'},
        ]},
    ]})
    assert evidence['dynamic_range'] == 'hdr10plus'
    assert evidence['width'] == 1920
    assert evidence['fps'] == pytest.approx(23.976, abs=.001)
    assert evidence['mastering_peak_nits'] == 1000
    assert evidence['max_cll'] == 900
    assert evidence['max_fall'] == 320


def test_kodi_and_privacy():
    evidence = picture.describe({'result': {'item': {
        'type': 'movie', 'genre': ['Animation'], 'file': 'https://secret',
        'streamdetails': {'video': [{'codec': 'h.264', 'hdrtype': 'hlg', 'fps': 50}]},
    }}})
    assert evidence['kind'] == 'animation'
    assert evidence['dynamic_range'] == 'hlg'
    assert evidence['codec'] == 'h264'
    assert 'secret' not in json.dumps(evidence)
    assert picture.describe({'codec': '/secret', 'kind': 'secret', 'fps': 'inf'})['codec'] is None


@pytest.mark.parametrize('metadata,expected', [
    ({}, 'unknown'), ({'bit_depth': 10, 'color_primaries': 'bt2020'}, 'unknown'),
    ({'VideoRange': 'HDR'}, 'unknown'), ({'color_transfer': 'bt709'}, 'sdr'),
    ({'color_transfer': 'arib-std-b67'}, 'hlg'), ({'color_transfer': 'smpte2084'}, 'hdr10'),
    ({'VideoRange': 'SDR', 'color_transfer': 'smpte2084'}, 'unknown'),
    ({'dynamic_range': 'dolby_vision'}, 'dolby_vision'),
])
def test_range(metadata, expected):
    assert picture.describe(metadata)['dynamic_range'] == expected


def test_transfer_inference_and_normalized_fields():
    evidence = picture.describe({'color_transfer': 'smpte2084', 'kind': 'game', 'fps': '60/1'})
    assert evidence['dynamic_range_basis'] == 'transfer_inferred'
    assert evidence['kind'] == 'game' and evidence['fps'] == 60
    assert picture.describe({'result': {'episodedetails': {'genre': []}}})['kind'] == 'episode'
    assert picture.describe({'color_transfer': 'bt709', 'max_cll': 1200})['dynamic_range'] == 'unknown'


def test_motion_excludes_hard_cuts():
    frames = b''.join(bytes([level]) * picture._SIZE for level in (0, 30, 0, 255))
    moving, still = picture._scenes(frames, 5, 4 / 3)
    assert moving['motion'] == pytest.approx(30 / 255)
    assert moving['end_s'] == still['start_s'] == 6
    assert still['motion'] == 0


def test_local_only(tmp_path, monkeypatch):
    monkeypatch.setattr(picture, '_sample', lambda _: pytest.fail('unexpected subprocess'))
    for source in (tmp_path, 'https://example.invalid/video', 'pipe:0', tmp_path / 'missing'):
        with pytest.raises(ValueError):
            picture.analyse(source, tmp_path)


def test_sampling_budget(monkeypatch):
    starts = []

    def run(args, timeout, **kwargs):
        assert args[args.index('-protocol_whitelist') + 1] == 'file'
        if args[0] == 'ffprobe':
            return b'{"format":{"duration":"7200"}}'
        starts.append(float(args[args.index('-ss') + 1]))
        return bytes(kwargs['max_output_bytes'])

    monkeypatch.setattr(picture, 'run_bounded_output', run)
    result = picture._sample('synthetic')
    assert len(starts) == len(result['scenes']) == 6
    assert result['sampled_s'] == pytest.approx(48)
    assert result['scenes'][-1]['end_s'] == 7200


@pytest.mark.skipif(not all(map(shutil.which, ('ffmpeg', 'ffprobe'))), reason='requires FFmpeg')
def test_synthetic_analysis_and_cache(tmp_path, monkeypatch):
    source = tmp_path / 'private clip.mkv'
    cache = tmp_path / 'cache'

    def generate(color):
        subprocess.run([
            'ffmpeg', '-v', 'error', '-nostdin', '-y', '-f', 'lavfi', '-i',
            f'color=black:s=128x72:r=12:d=1[low];color={color}:s=128x48:r=12:d=1,'
            'pad=128:72:0:12[high];[low][high]concat=n=2:v=1:a=0',
            '-c:v', 'ffv1', '-threads', '1', str(source),
        ], check=True, timeout=10)

    generate('white')
    result = picture.analyse(source, cache)
    assert result['width'] == 128 and result['fps'] == 12
    assert result['dynamic_range'] == 'unknown'
    dark, bright = result['scenes']
    assert dark['end_s'] == bright['start_s'] == 1
    assert dark['luma'] < .05 and bright['luma'] > .6
    assert bright['letterbox'] == pytest.approx(1 / 3, abs=.06)
    assert bright['motion'] == 0
    assert 'private' not in next(cache.iterdir()).read_text()
    with monkeypatch.context() as patch:
        patch.setattr(picture, '_sample', lambda _: pytest.fail('cache miss'))
        assert picture.analyse(source, cache) == result
    generate('black')
    assert len(picture.analyse(source, cache)['scenes']) == 1
