import json
import subprocess
import tempfile
import unittest

from controller.appliance_publish import compile_example
from controller.display_protocol import decode_action_invoke, action_pb2
from controller.media_display import CHOICE_SCHEMA, bind_choices, decode_choices
from controller.tests.test_media_choices import offline_fixture, WORK, REQUEST, NOW
from controller.tv_home import SPEC, build_tv_home


class DisplayChoices(unittest.TestCase):
    def test_scoped_projection_and_browser_wire(self):
        with tempfile.TemporaryDirectory() as directory:
            host, _, _, _ = offline_fixture(directory)
            view = host.project('alice',WORK,REQUEST,at=NOW)
            base = build_tv_home('mixed',action_ids={'film':7,'stock':1},audience='solo')
            with self.assertRaises(ValueError):
                bind_choices(base,7,view)
            row = next(a for a in base['definition']['actions'] if a['id']==7)
            row.update(key='film:choices',label='Playback options',params_schema=CHOICE_SCHEMA)
            snap = bind_choices(base,7,view)
            compile_example(snap)
            self.assertNotIn('choices',base['definition']['meta']['ozma_ir']['composition'])
            self.assertNotIn('private-',str(snap))
            edition = view['editions'][0]
            version = edition['representations'][0]
            payload = dict(edition_id=edition['id'],representation_id=version['id'],
                           audio_id=version['audio'][0]['id'],subtitle_id=None)
            script = '''import {encodeActionInvoke} from './web/display/protocol.js';
              process.stdout.write(encodeActionInvoke({actionId:7,params:JSON.parse(process.argv[1])}));'''
            wire = subprocess.check_output(['node','--input-type=module','-e',script,json.dumps(payload)],
                                           cwd=SPEC.parents[3])
            invoke = decode_action_invoke(wire)
            self.assertIsNone(decode_choices(invoke,8))
            selection = host.submit('alice',WORK,REQUEST,decode_choices(invoke,7),at=NOW)
            self.assertIsNotNone(selection)
            self.assertIsNone(selection.subtitle_track_id)
            self.assertIsNone(host.submit('bob',WORK,REQUEST,payload,at=NOW))

    def test_reject_ambiguous_or_untyped_params(self):
        for raw in (b'[]',b'{}',b'{"edition_id":"abc","edition_id":1}',b'null',b'{}'*600):
            self.assertIsNone(decode_choices(action_pb2.ActionInvoke(action_id=7,params_json=raw),7))
