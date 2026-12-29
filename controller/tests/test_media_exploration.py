from pathlib import Path
import tempfile
import unittest

from controller.media_exploration import MediaExploration
from controller.media_index import MediaIndex, ProviderMediaItem
from controller.ozma_media import AssociationKind, MediaAssociation, MediaId
from controller.ozma_media_links import MediaLinkRepository

WORK = MediaId('library', 'movie', 'private-work')
GUIDE = MediaId('library', 'series', 'private-guide')

def fixture(folder):
    index = MediaIndex(Path(folder)/'catalog.db')
    repo = MediaLinkRepository(Path(folder)/'links.db', index, can_edit=lambda *_: True)
    targets = [MediaId('library','movie',f'private-{n}') for n in range(10)]
    names = ['Beyond the ridge','Festival programme','Field recordings','A conversation with the director',
             'Locations','Production notes','Costume studies','Behind the camera','Mountain light',
             'The crossing','Alternate ending','Festival interview']
    keys = [WORK, GUIDE, *targets]
    index.sync('library', 'alice', [ProviderMediaItem(k.source,k.id,'alice',name,k.kind,'v1',{})
               for k,name in zip(keys,names,strict=True)], cursor='a', completed=True)
    links = []
    for target in targets:
        links.append(repo.add('alice', WORK, MediaAssociation(AssociationKind.RELATED, GUIDE, target),
                              expected_revisions=dict.fromkeys([WORK,GUIDE,target],'v1')))
    repo.add('alice', targets[0], MediaAssociation(AssociationKind.RELATED, GUIDE, WORK),
             expected_revisions=dict.fromkeys([WORK,GUIDE,targets[0]],'v1'))
    return repo, links

class Browse(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.repo, self.links = fixture(tmp.name)
        self.current = True
        self.reader = MediaExploration(self.repo,'alice',WORK,current=lambda:self.current)

    def test_paging_replay_and_cycles(self):
        view = self.reader.read()
        self.assertEqual(len(view['items']),8)
        self.assertNotIn('private-', str(view))
        more = self.reader.read(view['more'])
        self.assertEqual(len(more['items']),2)
        self.assertIsNone(self.reader.read(view['more']))
        start = self.reader.read(more['first'])
        child = self.reader.read(start['items'][0]['choice'])
        self.assertEqual(child['items'],[])
        self.assertEqual(self.reader.read(child['back'])['title'],view['title'])
        self.assertIsNone(MediaExploration(self.repo,'guest',WORK,current=lambda:True).read())

    def test_withdrawal_and_path_revalidation(self):
        view = self.reader.read()
        self.repo.revoke('alice', WORK, self.links[0].link_id)
        self.assertIsNone(self.reader.read(view['items'][0]['choice']))
        self.assertIsNone(self.reader.read())

    def test_lease_and_timed_links(self):
        self.repo.add_cue('alice', WORK, self.links[0].link_id, start_ms=0,end_ms=100,kind='chapter')
        self.assertNotIn('Field recordings',str(self.reader.read()))
        self.current = False
        self.assertIsNone(self.reader.read())
        self.current = True
        self.assertIsNone(self.reader.read())

    def test_provenance_revision_change(self):
        view = self.reader.read()
        self.repo._index.sync('library','alice',[ProviderMediaItem('library',GUIDE.id,'alice','New guide',
                              GUIDE.kind,'v2',{})],cursor='b',completed=True)
        self.assertIsNone(self.reader.read(view['items'][0]['choice']))
