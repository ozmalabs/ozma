"""Original synthetic SDR catalogue artwork for offline renderer comparison."""
from functools import lru_cache
from io import BytesIO
import math
from random import Random

from PIL import Image, ImageDraw

from controller.ozma_media import AssociationKind, MediaAssociation, MediaId, OzmaMedia
from controller.media_presentation import Artwork, feature_media


def landscape():
    rng = Random(314)
    image = Image.new('RGB', (640, 320))
    draw = ImageDraw.Draw(image)
    for y in range(320):
        t = min(y / 180, 1)
        draw.line((0,y,640,y), tuple(round(a+(b-a)*t) for a,b in zip((49,43,93),(255,160,98))))
    for _ in range(95):
        draw.point((rng.randrange(640),rng.randrange(105)), '#ffd3ab')
    draw.ellipse((333,42,475,184), '#ffdfa0')
    for n, color in enumerate(('#ba6070','#813e67','#482d58','#2b2245','#151a32')):
        def height(x):
            return round(124+36*n + 27*math.sin(x/69+n*.9) + 13*math.cos(x/41+n) +
                         6*math.sin(x/11)+rng.uniform(-2,2))
        ridge = [(x,height(x)) for x in range(641)]
        draw.polygon([*ridge,(640,320),(0,320)],color)
        if n >= 3:
            for x,y in ridge[::3]:
                h = rng.randint(2,12)*(n-2)
                draw.polygon([(x-h/5,y+4),(x,y-h),(x+h/5,y+4)],color)
    return image


def chapter_frame(index):
    """A small set of distinct chapter illustrations, never decoded film frames."""
    image = Image.new('RGB',(384,216))
    draw = ImageDraw.Draw(image)
    rng = Random(800+index)
    sky, glow, stone, front = [
        ('#69557e','#ffd199','#ba7582','#392d56'), ('#244866','#97e0da','#477c85','#12344a'),
        ('#44777d','#ffe5ae','#669885','#193947'), ('#702d51','#ff995d','#b55348','#381f3b'),
        ('#275993','#ffca9b','#778ab5','#2e385e'), ('#241f50','#bc7ca4','#664d85','#171934'),
    ][index]
    def rgb(color): return bytes.fromhex(color[1:])
    def mix(a,b,t): return tuple(round(x+(y-x)*t) for x,y in zip(rgb(a),rgb(b)))
    for y in range(216):
        draw.line((0,y,383,y),mix(sky,glow,min(1,y/139)))
    x,y = [(90,97),(270,85),(173,62),(110,85),(275,62),(226,46)][index]
    draw.ellipse((x-29,y-29,x+29,y+29),'#fff0c8')
    for layer in range(4):
        color = mix(stone,front,layer/3)
        ridge=[]
        for x in range(384):
            h = 110+layer*29 + 26*math.sin((x+index*80+layer*36)/54)+12*math.sin(x/19+index)+rng.randrange(4)
            if layer==1: h-=max(0,95-abs(x-63-index*35)*.86)
            ridge.append((x,h))
        draw.polygon([*ridge,(383,216),(0,216)],color)
        if layer==1 and index==4:
            for _ in range(70):
                x=rng.randrange(384);y=rng.randrange(131,169)
                draw.ellipse((x-32,y-13,x+32,y+18),mix('#ffedcf','#a59ccc',(y-131)/38))
        if layer==3:
            for x,y in ridge[::4]:
                h=rng.randrange(7,38)
                draw.polygon([(x-6,y+3),(x,y-h),(x+6,y+3)],front)
    return image


def cover():
    image = Image.new('RGB',(360,360),'#072c3d')
    draw = ImageDraw.Draw(image)
    draw.ellipse((62,58,298,294),'#d45b52')
    draw.ellipse((130,126,230,226),'#ffd689')
    for row in range(33):
        points = [(x,round(146+row*6+38*math.sin(x/57+row*.12)+11*math.sin(x/17))) for x in range(360)]
        draw.polygon([*points,(359,360),(0,360)],'#072c3d')
        draw.line(points,fill=(100+row*3,224-row*3,199-row*2),width=2)
    return image


@lru_cache(maxsize=2)
def fixture(key):
    if key not in ('film','music'):
        return None
    film = key == 'film'
    subject = MediaId('fixture','movie' if film else 'album',key)
    target = MediaId('fixture','image',key+'-image')
    media = OzmaMedia.from_provider(subject, 'Beyond the ridge' if film else 'Evening radio',
                                    2025 if film else 2023, {'Genres':['Adventure' if film else 'Ambient']},
                                    associations=[MediaAssociation(AssociationKind.ARTWORK,subject,target)])
    buf = BytesIO()
    (landscape() if film else cover()).save(buf,format='PNG')
    return feature_media(media.visible_to({subject,target}),
                         lambda src,dst: Artwork('backdrop' if film else 'cover',buf.getvalue()))


if __name__ == '__main__':
    # PYTHONPATH=. .venv/bin/python web/display/tv-home/media_fixture.py
    import json
    from pathlib import Path
    for i in range(6):
        chapter_frame(i).save(Path(__file__).with_name(f'chapter-{i}.png'))
    for name in ('film','music'):
        Path(__file__).with_name(f'media-{name}.json').write_text(
            json.dumps(fixture(name),indent=2,ensure_ascii=False)+'\n')
