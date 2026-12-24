import json
import unittest

from subpacks import COMPONENTS, HERE, build, match


class ComponentChecks(unittest.TestCase):
    def setUp(self):
        self.manifest = json.loads((HERE / 'subpacks.json').read_text())
        self.site = json.loads((HERE / 'rust/package.json').read_text())
        self.assets = {path: (HERE / path[1:]).read_bytes() for path in COMPONENTS}

    def candidates(self):
        return {k for k, v in match(self.manifest, self.site, self.assets).items()
                if v == 'offline-candidate'}

    def test_reviewed_artifact_and_unrelated_page_change(self):
        self.assertEqual(build(), self.manifest)
        self.assets['/index.html'] = b'unrelated page update'
        self.assertEqual(self.candidates(), {'message-list', 'channel-controls'})

    def test_script_drift(self):
        self.assets['/components/message-list.js'] += b' '
        self.assertEqual(self.candidates(), {'channel-controls'})

    def test_missing_stylesheet(self):
        del self.assets['/components/message-list.css']
        self.assertEqual(self.candidates(), {'channel-controls'})

    def test_other_component_change(self):
        self.assets['/components/channel-controls.css'] += b' '
        self.assertEqual(self.candidates(), {'message-list'})

    def test_modified_catalog(self):
        pin = self.manifest['site']['pins']['message-list']
        self.manifest['catalog'][pin]['contract'] = 'other'
        self.assertEqual(self.candidates(), {'channel-controls'})

    def test_wrong_binding(self):
        self.site['binding']['revision'] = 'unknown'
        self.assertFalse(self.candidates())

    def test_another_origin_cannot_inherit_site_binding(self):
        self.site['identity']['origin'] = 'https://other.invalid'
        self.assertFalse(self.candidates())
