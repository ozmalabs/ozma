"""Compare appearance and activity illustrations via the native CPU preview."""
import asyncio
import json
from pathlib import Path
import struct
import subprocess
import sys
import zlib

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0,str(ROOT))
from controller.tv_home import SPEC, build_tv_home
from media_fixture import fixture as media_sample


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


async def reading_views():
    from controller.tests.test_mesh_manipulation import Manipulations
    from controller.media_publication import ComposedAdjustment
    from controller.appliance_publish import compile_example
    from controller.display_protocol import action_pb2, encode_frame
    fixture = Manipulations()
    fixture.setUp()
    binding = ComposedAdjustment('Reading', fixture.reading_steps(599), modality='touch')
    preview = binding.snapshot()
    frame, _ = compile_example(preview)
    event = action_pb2.InteractionEvent(node_id=1, target_id=preview['definition']['id'],
        action=action_pb2.ActionInvoke(action_id=1, idempotency_key=1, params_json=b'{}'))
    result = await binding.dispatch(frame, encode_frame('interaction_event', event), lambda: True)
    assert result == 'unknown' and fixture.calls == [('one', 80), ('one', 600)]
    return preview, binding.report()

def compare(binary, out):
    for name, snapshot in zip(('reading', 'reading-result'), asyncio.run(reading_views())):
        fixture = out/f'native-{name}.json'
        fixture.write_text(json.dumps(snapshot))
        pixels = subprocess.check_output([binary, '--preview', fixture], timeout=15)
        (out/f'native-{name}.png').write_bytes(png(pixels))
    activities = json.loads(SPEC.read_text())['activities']
    actions = {key:i for i,key in enumerate(activities,1)}
    frames = set()
    baseline = None
    for look in ('evening','studio','arcade','grid'):
        snapshot = build_tv_home('mixed',look='evening' if look=='grid' else look,action_ids=actions,audience='solo',
                                 composition='grid' if look=='grid' else 'feature',
                                 live=activities,reduced_motion=True)
        fixture = out/f'native-{look}.json'
        fixture.write_text(json.dumps(snapshot))
        hints = snapshot['definition']['meta']['ozma_ir']
        del hints['appearance'], hints['composition']
        if baseline is None:
            baseline = snapshot
        assert snapshot == baseline, 'Appearance changed activity state'
        pixels = subprocess.check_output([binary,'--preview',fixture],timeout=15)
        image = png(pixels)
        (out/f'native-{look}.png').write_bytes(image)
        frames.add(image)
    assert len(frames) == 4, 'Expected three featured looks and one distinct grid'
    print('Native appearance: four distinct 1280x720 frames, identical controls and state')
    # Compare only the artwork region so changing labels and focus cannot make
    # a single static illustration pass. Include an untagged fallback control.
    art = set()
    for key in ('film','music','desk','lights','hdmi','timer','stock'):
        snapshot = build_tv_home('mixed',action_ids=actions,audience='solo',start=key,
                                 live=activities,reduced_motion=True)
        doc = snapshot['definition']
        name = doc['meta']['ozma_ir']['composition']['motifs'].get(str(actions[key]),'fallback')
        fixture = out/f'native-art-{name}.json'
        fixture.write_text(json.dumps(snapshot))
        pixels = subprocess.check_output([binary,'--preview',fixture],timeout=15)
        (out/f'native-art-{name}.png').write_bytes(png(pixels))
        rgb = pixels.split(b'\n',3)[3]
        art.add(b''.join(rgb[(y*1280+760)*3:(y*1280+1220)*3] for y in range(12,196)))
    assert len(art)==7, f'Expected 6 illustrations and fallback; saw {len(art)} distinct regions'
    for key in ('film','music'):
        snapshot = build_tv_home('mixed',action_ids=actions,audience='solo',start=key,
                                 live=activities,reduced_motion=True,media_for=media_sample)
        fixture = out/f'native-media-{key}.json'
        fixture.write_text(json.dumps(snapshot))
        pixels = subprocess.check_output([binary,'--preview',fixture],timeout=15)
        (out/f'native-media-{key}.png').write_bytes(png(pixels))
        rgb = pixels.split(b'\n',3)[3]
        region = b''.join(rgb[(y*1280+760)*3:(y*1280+1220)*3] for y in range(12,196))
        assert region not in art, 'Expected decoded artwork for '+key
        art.add(region)
    plain = build_tv_home('mixed',action_ids=actions,audience='solo',live=activities,artwork=False)
    fixture = out/'native-text-only.json'
    fixture.write_text(json.dumps(plain))
    pixels = subprocess.check_output([binary,'--preview',fixture],timeout=15)
    (out/'native-text-only.png').write_bytes(png(pixels))
    rgb = pixels.split(b'\n',3)[3]
    region = b''.join(rgb[(y*1280+760)*3:(y*1280+1220)*3] for y in range(12,196))
    assert region == region[:3]*(len(region)//3), 'Artwork veto must suppress fallback too'
    print('Native activity artwork: six motifs plus fallback are visually distinct')
    for key,kind in [('timer','remaining'),('lights','brightness'),('job','progress')]:
        regions = set()
        definition = None
        for value in (0,50,100):
            live = {**activities,key:{'level':value,'detail':'Fixture'}}
            snapshot = build_tv_home('mixed',action_ids=actions,audience='solo',start=key,
                                     live=live,reduced_motion=True)
            if definition is None: definition = snapshot['definition']
            assert snapshot['definition']==definition
            fixture = out/f'native-{kind}-{value}.json'
            fixture.write_text(json.dumps(snapshot))
            pixels = subprocess.check_output([binary,'--preview',fixture],timeout=15)
            (out/f'native-{kind}-{value}.png').write_bytes(png(pixels))
            rgb = pixels.split(b'\n',3)[3]
            # Exclude the exact percentage printed on the right.
            regions.add(b''.join(rgb[(y*1280+760)*3:(y*1280+1050)*3] for y in range(12,196)))
        assert len(regions)==3, f'Static native {kind} artwork'
    print('Native readings: distinct 0/50/100 artwork for each of three unchanged definitions')


if __name__ == '__main__':
    compare(Path(sys.argv[1]).resolve(),Path(sys.argv[2]).resolve())
