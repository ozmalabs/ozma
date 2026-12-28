"""Render one synthetic activity layout three ways via the native CPU preview."""
import json
from pathlib import Path
import struct
import subprocess
import sys
import zlib

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0,str(ROOT))
from controller.tv_home import SPEC, build_tv_home


def chunk(kind, data):
    return struct.pack('>I',len(data))+kind+data+struct.pack('>I',zlib.crc32(kind+data))


def png(ppm):
    magic,size,depth,pixels = ppm.split(b'\n',3)
    assert (magic,size,depth) == (b'P6',b'1280 720',b'255')
    stride = 1280*3
    assert len(pixels) == stride*720
    rows = b''.join(b'\0'+pixels[i:i+stride] for i in range(0,len(pixels),stride))
    header = struct.pack('>2I5B',1280,720,8,2,0,0,0)
    return (b'\x89PNG\r\n\x1a\n'+chunk(b'IHDR',header)+chunk(b'IDAT',zlib.compress(rows))
            +chunk(b'IEND',b''))


def compare(binary, out):
    activities = json.loads(SPEC.read_text())['activities']
    actions = {key:i for i,key in enumerate(activities,1)}
    frames = set()
    baseline = None
    for look in ('evening','studio','arcade'):
        snapshot = build_tv_home('mixed',look=look,action_ids=actions,audience='solo',
                                 live=activities,reduced_motion=True)
        fixture = out/f'native-{look}.json'
        fixture.write_text(json.dumps(snapshot))
        del snapshot['definition']['meta']['ozma_ir']['appearance']
        if baseline is None:
            baseline = snapshot
        assert snapshot == baseline, 'Appearance changed activity state'
        pixels = subprocess.check_output([binary,'--preview',fixture],timeout=15)
        image = png(pixels)
        (out/f'native-{look}.png').write_bytes(image)
        frames.add(image)
    assert len(frames) == 3, 'Expected three distinct visual treatments'
    print('Native appearance: three distinct 1280x720 frames, identical controls and state')


if __name__ == '__main__':
    compare(Path(sys.argv[1]).resolve(),Path(sys.argv[2]).resolve())
