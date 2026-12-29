import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import AsyncMock

from controller.media_index import MediaIndex, ProviderMediaItem
from controller.media_router import MediaRouter, MediaRouterConfig
from controller.ozma_media import AssociationKind, MediaAssociation, MediaId, OzmaMedia

FIXTURE = json.loads((Path(__file__).resolve().parents[2]/'tests/fixtures/ozma_media.json').read_text())
EP = MediaId('jellyfin', 'episode', '7')
SERIES = MediaId('jellyfin', 'series', '9')
ART = MediaId('local', 'image', 'cover')
LINK = MediaAssociation(AssociationKind.ARTWORK, EP, ART)
RAW = dict(Name='Tide pools', Id='7', Type='Episode', ProductionYear=2025, Genres=['Nature'],
           ParentIndexNumber=0, IndexNumber=1, SeriesName='The Coast', SeriesId='9',
           Path='private-path', UserData={'Played':True})


class MediaProjection(unittest.IsolatedAsyncioTestCase):
    async def test_router_and_projection(self):
        router = MediaRouter(MediaRouterConfig())
        router._jellyfin = AsyncMock(return_value={'Items':[RAW]})
        item, = await router.search_jellyfin('Tide', 'episode')
        media = item.ozma_media(associations=[LINK])
        self.assertEqual(media.visible_to({EP, SERIES, ART}), FIXTURE)
        self.assertIsNone(media.visible_to({MediaId('kodi','episode','7'), MediaId('jellyfin','movie','7')}))
        partial = media.visible_to({EP})
        self.assertEqual(partial['associations'], [])
        self.assertNotIn('Coast', str(partial))
        self.assertNotIn('associations', item.to_dict())
        hidden = MediaAssociation(AssociationKind.RELATED, SERIES, ART)
        self.assertEqual(item.ozma_media(associations=[hidden]).visible_to({EP, ART})['associations'], [])

    def test_catalogue_scope_and_revocation(self):
        with tempfile.TemporaryDirectory() as tmp:
            index = MediaIndex(Path(tmp)/'index.sqlite')
            def sync(scope, key, title, raw, extra=()):
                row = ProviderMediaItem(key.source, key.id, scope, title, key.kind, 'r1', raw)
                index.sync(key.source, scope, [row,*extra], cursor='c', completed=True, full_scan=True)
            sync('alice', EP, 'Tide pools', RAW, [ProviderMediaItem('jellyfin','9','alice','The Coast','series','r1',{})])
            sync('bob', ART, 'Cover', {})
            def project():
                return OzmaMedia.from_index(index,'alice',EP,associations=[LINK])
            self.assertIsNone(OzmaMedia.from_index(index,'bob',EP))
            self.assertEqual(project()['associations'], FIXTURE['associations'][1:])
            sync('alice', ART, 'Cover', {})
            self.assertEqual(project(), FIXTURE)
            sync('alice', EP, 'Tide pools', RAW)
            self.assertNotIn('Coast', str(project()))
            self.assertEqual(project()['associations'], FIXTURE['associations'][:1])
