from unittest import IsolatedAsyncioTestCase

from controller.appliance_timer import TimerOwner
from controller.appliance_voice import ApplianceVoice, Route
from controller.voice_conversation import SimpleConversation


class SharedRoom(IsolatedAsyncioTestCase):
    def setUp(self):
        self.owner = TimerOwner(':memory:', clock=lambda: 100)
        self.addCleanup(self.owner.db.close)
        self.owner.apply('touch', 'start', 'start', 1, 0)
        self.granted = True
        self.timer, self.extend, self.lookup = self.owner.voice_binding(
            lambda responder, target: self.granted and responder == 'tv')
        self.routes = {k: Route('room', 'family', 200, (self.timer,), True, True, priority=i)
                       for i, k in enumerate(('panel', 'tv'))}

    async def resolve(self, extend):
        conversation = SimpleConversation(presentation='reply', download=None,
            stop_speech=self.fail, may_cancel=self.fail, cancel=self.fail)
        voice = ApplianceVoice(self.routes, extend=extend, lookup=self.lookup,
                               conversation=conversation, audience='family', clock=lambda: 100)
        heard = [(k, 'extend it here') for k in self.routes]
        self.assertEqual(await voice.hear('turn', heard, 'family'), 'ready')
        return voice

    async def test_two_hearings_lost_receipt_one_extension_and_reply(self):
        def timeout(*args):
            self.assertEqual(self.extend(*args), 'applied')
            raise TimeoutError

        voice = await self.resolve(timeout)
        self.assertEqual(voice.dispatch('turn'), 'unknown')
        self.assertEqual(voice.reconcile('turn'), 'applied')
        replies = []
        for _ in range(2):
            voice.deliver('turn', lambda *args: replies.append(args))
        self.assertEqual(replies, [('tv', 'applied')])
        self.assertEqual(self.owner.state(), (2, 'Running', 220))
        self.assertEqual(self.owner.apply('touch', 'cancel', 'cancel', 1, 2), 'applied')
        self.assertEqual(self.owner.state(), (3, 'Cancelled', 0))

    async def test_replacement_and_revocation(self):
        voice = await self.resolve(self.extend)
        self.granted = False
        self.assertEqual(voice.dispatch('turn'), 'denied')
        self.granted = True
        voice = await self.resolve(self.extend)
        self.owner.apply('touch', 'cancel', 'cancel', 1, 1)
        self.owner.apply('remote', 'restart', 'start', 1, 2)
        self.assertEqual(voice.dispatch('turn'), 'denied')
        self.assertEqual(self.owner.state(), (3, 'Running', 160))
