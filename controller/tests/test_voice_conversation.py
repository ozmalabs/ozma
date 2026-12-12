import json
from pathlib import Path
from unittest import TestCase

from controller.voice_conversation import SimpleConversation


class ConversationTests(TestCase):
    def test_sdk_projection(self):
        path = Path(__file__).resolve().parents[2] / 'sdk/conformance/golden/conversation-projection.json'
        trace = json.loads(path.read_text())
        stopped, cancelled = [], []
        granted = 'other-download'

        def stop(target):
            stopped.append(target)
            return True

        def cancel(target):
            cancelled.append(target)
            return True

        peer = SimpleConversation(**trace['initial'], stop_speech=stop, cancel=cancel,
                                  may_cancel=lambda target: granted == target)
        refs = {}
        for step in trace['steps']:
            self.assertIn(step['selected'], step['reachable'])
            granted = step.get('grant', 'other-download')
            reply = peer.request(step['request'], reply_to=refs.get(step.get('reply_to'))).project()
            expected = step['simple'].copy()
            if expected['kind'] == 'question':
                refs[expected['ref']] = reply['ref']
                expected['ref'] = reply['ref']
            self.assertEqual(reply, expected)
            self.assertEqual(len(cancelled), int(reply['kind'] == 'cancelled'))
        self.assertEqual(stopped, ['speech-1'])
        self.assertEqual(cancelled, ['download-1'])
        self.assertEqual(peer.request('yes', reply_to=refs['$q3']).kind, 'clarify')

    def test_expiry_and_unconfirmed_effect(self):
        now = 0
        peer = SimpleConversation(presentation=None, download='download', stop_speech=self.fail,
                                  may_cancel=lambda _: True, cancel=lambda _: False, clock=lambda: now)
        question = peer.request('cancel download')
        self.assertEqual(peer.request('yes').kind, 'clarify')
        now = 30
        self.assertEqual(peer.request('yes', reply_to=question.ref).kind, 'clarify')
        fresh = peer.request('cancel download')
        self.assertEqual(peer.request('yes', reply_to=fresh.ref).kind, 'unknown')
        self.assertEqual(peer.download, 'download')
