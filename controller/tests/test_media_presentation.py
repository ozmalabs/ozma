import base64
from io import BytesIO
import json
from pathlib import Path
import tempfile
import unittest

from PIL import Image, PngImagePlugin

from controller.appliance_publish import compile_example
from controller.media_presentation import Artwork, attach_media, catalogue_features, feature_media
from controller.media_index import MediaIndex, ProviderMediaItem
from controller.media_preview_assets import feature_review_fixture
from controller.ozma_media_links import MediaLinkRepository
from controller.ozma_media import MediaAssociation, AssociationKind, MediaId, OzmaMedia
from controller.tv_home import build_tv_home


class MediaPresentation(unittest.TestCase):
    def setUp(self):
        self.subject = MediaId('fixture','movie','private-movie')
        self.targets = [MediaId('fixture','image',name) for name in ('private-cover','private-wide')]
        self.record = OzmaMedia.from_provider(self.subject,'Private title',2026,{'Genres':['Nature']},
            associations=[MediaAssociation(AssociationKind.ARTWORK,self.subject,t) for t in self.targets])
        self.visible = {self.subject,*self.targets}
        buf = BytesIO()
        info = PngImagePlugin.PngInfo()
        info.add_text('Comment','private-camera-location')
        Image.new('RGB',(900,600),'#bb3388').save(buf,format='PNG',pnginfo=info)
        self.png = buf.getvalue()
        self.assets = dict(zip(self.targets,[Artwork(role,self.png) for role in ('cover','backdrop')]))
        self.calls = []

    def resolve(self, subject, target):
        self.assertEqual(subject, self.subject)
        self.calls.append(target)
        return self.assets[target]

    def project(self):
        return feature_media(self.record.visible_to(self.visible),self.resolve)

    def test_crop_budget_and_provenance(self):
        entry = self.project()
        self.assertEqual(entry['role'],'backdrop')
        self.assertEqual(entry['accent'],'#bb3388')
        self.assertEqual(entry['caption'],'2026 · Nature')
        self.assertNotIn('private',json.dumps(entry))
        image = Image.open(BytesIO(base64.b64decode(entry['artwork'].split(',')[1])))
        self.assertFalse(image.info)
        self.assertEqual(image.size,(540,360))
        self.visible.remove(self.targets[1])
        self.calls.clear()
        self.assertEqual(self.project()['role'],'cover')
        self.assertEqual(self.calls,self.targets[:1])
        self.visible.remove(self.subject)
        self.assertIsNone(self.project())

    def test_bad_renditions_fall_back(self):
        for data in (b'not pixels',b'https://example.invalid/a',b'x'*(4*1024**2+1)):
            self.assets[self.targets[1]] = Artwork('backdrop',data)
            self.assertEqual(self.project()['role'],'cover')
        self.assets.clear()
        self.assertIsNone(self.project())

    def test_definition_budget_prioritises_start(self):
        composition = {'mode':'feature','anchor':'focus'}
        definition = {'layout':{'start_action_id':11},'meta':{'ozma_ir':{'composition':composition}}}
        entry = {'artwork':'x'*330000}
        attach_media(definition,dict.fromkeys(range(1,12),'film'),lambda _:entry)
        self.assertEqual(list(composition['media']),['11','1'])
        self.assertLess(len(json.dumps(definition)),1024**2)

    def test_filter_before_resolution(self):
        def surface(**options):
            return build_tv_home('mixed',action_ids={'film':82,'stock':1},
                media_for=lambda key: self.project() if key=='film' else None, **options)
        for opts in ({'audience':'shared'},{'audience':'guest'},{'audience':'solo','composition':'grid'},
                     {'audience':'solo','artwork':False},{'audience':'solo','allow_feature':False},
                     {'audience':'solo','visibility':'ambient'},{'audience':'solo','live':{'film':{'available':False}}}):
            self.assertNotIn('data:image',str(surface(**opts)))
        self.assertFalse(self.calls)
        snap = surface(audience='solo')
        compile_example(snap)
        self.assertEqual(set(snap['definition']['meta']['ozma_ir']['composition']['media']),{'82'})
        self.assertNotIn('private-',str(snap))

    def test_scoped_catalogue_features(self):
        with feature_review_fixture() as (index, repo, assets, scope, subject):
            subjects = {'film': subject}
            resolve = catalogue_features(index, repo, scope, subjects, assets=assets)
            self.assertIsNone(resolve('missing'))
            entry = resolve('film')
            self.assertEqual(set(entry), {'asset', 'role', 'accent', 'caption'})
            self.assertRegex(entry['asset'], r'^[0-9a-f]{64}$')
            self.assertEqual(entry['role'], 'backdrop')
            self.assertEqual(entry['caption'], '2026 · Nature')
            self.assertEqual(entry['accent'], '#008080')
            with Image.open(BytesIO(assets.resolve(scope, subject, entry['asset']))) as image:
                self.assertEqual(image.format, 'PNG')
                self.assertEqual(image.info, {})
                image.verify()
            preferred = catalogue_features(index, repo, scope, subjects, assets=assets,
                                           roles=('cover', 'backdrop'))
            self.assertEqual(preferred('film')['role'], 'cover')
            denied = catalogue_features(index, repo, 'other', subjects, self.fail, assets=assets)
            self.assertIsNone(denied('film'))

    def test_durable_selection_and_mid_load_revocation(self):
        with tempfile.TemporaryDirectory() as tmp:
            index = MediaIndex(Path(tmp)/'index.db')
            keys = [self.subject,*self.targets]
            rows = [ProviderMediaItem(k.source,k.id,'alice',k.id,k.kind,'r1',{}) for k in keys]
            index.sync('fixture','alice',rows,cursor='now',completed=True,full_scan=True)
            repo = MediaLinkRepository(Path(tmp)/'links.db',index,can_edit=lambda scope,key: scope=='alice')
            links = [repo.add('alice',self.subject,a,expected_revisions=dict.fromkeys(keys,'r1'),
                              role=self.assets[a.target].role) for a in self.record.associations]
            def load(scope,source,target):
                self.calls.append(target)
                if target == self.targets[1]:
                    repo.revoke(scope,source,links[1].link_id)
                return self.png
            def render(scope):
                resolver = catalogue_features(index,repo,scope,{'film':self.subject},load)
                return build_tv_home('mixed',action_ids={'film':9,'stock':1},audience='solo',media_for=resolver)
            self.assertNotIn('data:image',str(render('bob')))
            self.assertFalse(self.calls)
            snap = render('alice')
            self.assertEqual(snap['definition']['meta']['ozma_ir']['composition']['media']['9']['role'],'cover')
            self.assertEqual(self.calls,self.targets[::-1])
            repo.revoke('alice',self.subject,links[0].link_id)
            self.assertNotIn('data:image',str(render('alice')))
