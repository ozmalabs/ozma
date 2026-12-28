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
    for name in ('film','music'):
        Path(__file__).with_name(f'media-{name}.json').write_text(
            json.dumps(fixture(name),indent=2,ensure_ascii=False)+'\n')
