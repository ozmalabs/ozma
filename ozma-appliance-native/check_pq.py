"""Run under a private 1280x720 Xvfb. No real media or audio devices."""
import json
import os
from pathlib import Path
import struct
import subprocess as sp
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parent
sys.path.insert(0, str(ROOT.parent))
from controller.picture_policy import local_plan
from controller.picture_mix import compose


def check(folder, extension):
    path = folder / ('steps.' + extension)
    row = b''.join(struct.pack('<H', code) * 64 for code in (64, 573, 637, 674, 723))
    frame = (row * 120 + struct.pack('<H', 500) * (320 * 60) +
             b''.join(struct.pack('<H', 512) * (160 * 60) + struct.pack('<H', c) * (160 * 30)
                      for c in (600, 400)))
    sp.run(['ffmpeg', '-v', 'error', '-f', 'rawvideo', '-pix_fmt', 'yuv420p10le', '-s', '320x180',
            '-r', '10', '-i', 'pipe:0', '-threads', '1', '-c:v', 'libaom-av1', '-cpu-used', '8',
            '-crf', '0', '-color_range', 'tv', '-color_primaries', 'bt2020', '-color_trc', 'smpte2084',
            '-colorspace', 'bt2020nc', str(path)], input=frame*20, check=True)
    assert local_plan(path, folder)['output']['owner'] == 'none'
    result = local_plan(path, folder, sdr_preview=True)
    assert result['output']['effect'] == 'pq_to_sdr', result
    plan = folder / 'plan.json'
    plan.write_text(json.dumps(result))
    with sp.Popen([str(ROOT/'target/debug/ozma-appliance-native'), '--media', str(path), '--picture', str(plan)],
                  env=dict(os.environ, OZMA_MEDIA_AUDIO='null')) as player:
        time.sleep(1)
        pixels = sp.check_output(['import', '-window', 'root', '-crop', '1280x1+0+360', '-depth', '8', 'rgb:-'])
        patch = sp.check_output(['import', '-window', 'root', '-crop', '1x1+640+600', '-depth', '8', 'rgb:-'])
        assert player.wait(timeout=6) == 0
    levels = [pixels[3*x] for x in range(128,1280,256)]
    expected = compose([{'format':'hdr10', 'pixels':[[(321,566,698)]]}], output='sdr', tone_map='shoulder')[0][0]
    print(extension, levels, list(patch), expected)
    assert all(abs(a-b) <= 2 for a,b in zip(patch, expected, strict=True))
    assert all(abs(a-b) <= 1 for a,b in zip(levels,[0,225,240,245,249], strict=True))
    # Matching file identity alone must not authorize the wrong transfer.
    other = folder / ('sdr.' + extension)
    sp.run(['ffmpeg','-v','error','-f','lavfi','-i','color=size=64x32','-frames:v','1',
            '-threads','1','-c:v','libx264','-color_trc','bt709',str(other)],check=True)
    result['content'].update(size_bytes=other.stat().st_size,mtime_ns=other.stat().st_mtime_ns)
    plan.write_text(json.dumps(result))
    rejected = sp.run([str(ROOT/'target/debug/ozma-appliance-native'), '--media', str(other), '--picture', str(plan)],
                      env=dict(os.environ, OZMA_MEDIA_AUDIO='null'),capture_output=True,timeout=6)
    assert rejected.returncode and b'preview requires limited-range' in rejected.stderr, rejected


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as tmp:
        for ext in ('mp4', 'mkv'):
            check(Path(tmp), ext)
