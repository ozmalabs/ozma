from dataclasses import replace
from unittest import IsolatedAsyncioTestCase

from controller.appliance_voice import ApplianceVoice, Route
from controller.voice_conversation import SimpleConversation


class VoiceAcceptance(IsolatedAsyncioTestCase):
    def setUp(self):
        self.now = 0
        tv = Route('den', 'family', 60, ('tea',), True, True, priority=2)
        self.routes = {'tv': tv, 'panel': replace(tv, priority=1),
                       'kitchen': replace(tv, room='kitchen', visible=('bread',)),
                       'speaker': Route('den', 'family', 60, speak=True)}
        self.journal, self.calls, self.replies, self.stops = [], [], [], []
        self.result = 'applied'
        self.receipt = 'unknown'

        def extend(key, timer, terminal):
            self.calls.append((key, timer, terminal))
            if self.result == 'applied':
                self.journal.append((key, timer))
            if self.result == 'timeout':
                raise TimeoutError
            return self.result

        def stop(presentation):
            self.stops.append(presentation)
            self.now += .025
            return True

        conversation = SimpleConversation(presentation='reply', download=None,
                                          stop_speech=stop, may_cancel=self.fail, cancel=self.fail)
        self.voice = ApplianceVoice(self.routes, extend=extend, lookup=lambda _: self.receipt,
                                    conversation=conversation, clock=lambda: self.now,
                                    audience='family')

    def change(self, name='tv', **kwargs):
        self.routes[name] = replace(self.routes[name], **kwargs)

    async def hear(self, key, phrase='Extend it here!', reply_to=None):
        return await self.voice.hear(key, [('panel', phrase), ('tv', phrase)],
                                     'family', reply_to=reply_to)

    def emit(self, name, kind):
        self.replies.append((name, kind))

    async def test_two_listeners_two_distinct_commands_and_stop(self):
        for key in ['one', 'two']:
            self.assertEqual(await self.hear(key), 'ready')
            self.assertEqual(await self.hear(key), 'duplicate')
            self.assertEqual(self.voice.dispatch(key), 'applied')
            self.assertEqual(self.voice.dispatch(key), 'applied')
            self.assertEqual(self.voice.deliver(key, self.emit), 'sent')
            self.assertEqual(self.voice.deliver(key, self.emit), 'skipped')
        self.assertEqual(self.calls, [('one', 'tea', 'tv'), ('two', 'tea', 'tv')])
        self.assertEqual(self.replies, [('tv', 'applied')] * 2)
        self.assertEqual(await self.hear('hush', 'stop talking'), 'stopped')
        self.assertEqual(self.stops, ['reply'])
        self.assertEqual(self.voice.report(self.journal),
                         dict(duplicates=5, repair_turns=0, wrong_effects=0, stop_ms=[25]))
        self.assertEqual(self.voice.report(self.journal * 2)['wrong_effects'], 2)

    async def test_conflicts_and_scoped_clarification(self):
        self.assertEqual(await self.voice.hear('conflict', [('tv', 'cancel'),
                         ('panel', 'extend it here')], 'family'), 'clarify')
        self.assertEqual(await self.hear('silence', ''), 'unsupported')
        self.change(priority=1, visible=('tea', 'rice'))
        self.assertEqual(await self.hear('a'), 'which terminal?')
        self.assertEqual(self.voice.choose('a', 'visitor', 'tv'), 'denied')
        self.assertEqual(self.voice.choose('a', 'family', 'tv'), 'which timer?')
        self.assertEqual(self.voice.choose('a', 'family', 'bread'), 'denied')
        self.assertEqual(self.voice.choose('a', 'family', 'rice'), 'ready')
        self.assertFalse(self.calls)
        self.voice.dispatch('a')
        self.assertEqual(self.journal, [('a', 'rice')])

    async def test_repair_before_and_after_dispatch(self):
        await self.hear('a')
        self.assertEqual(await self.hear('b', 'cancel', 'a'), 'cancelled')
        self.assertEqual(self.voice.dispatch('a'), 'cancelled')
        await self.hear('c')
        self.assertEqual(await self.hear('d', 'the other room', 'c'), 'which room?')
        self.assertEqual(self.voice.dispatch('c'), 'which room?')
        self.assertEqual(self.voice.choose('c', 'family', 'kitchen'), 'ready')
        self.assertEqual(self.voice.dispatch('c'), 'applied')
        self.assertEqual(await self.hear('e', 'cancel', 'c'), 'already applied')
        self.assertEqual(await self.hear('f', 'the other room', 'c'), 'already applied')
        self.assertEqual(self.journal, [('c', 'bread')])
        self.assertEqual(self.voice.report(self.journal)['repair_turns'], 5)

    async def test_unknown_requires_owner_receipt_and_preserves_cancellation(self):
        self.result = 'timeout'
        for key, receipt in [('a', 'applied'), ('b', 'absent'), ('c', 'absent')]:
            await self.hear(key)
            self.assertEqual(self.voice.dispatch(key), 'unknown')
            self.receipt = 'unknown'
            self.assertEqual(self.voice.reconcile(key), 'unknown')
            self.assertEqual(self.voice.dispatch(key), 'unknown')
            if key == 'c':
                self.assertEqual(await self.hear('d', 'cancel', key), 'reconcile')
            self.receipt = receipt
            self.voice.reconcile(key)
        self.result = 'applied'
        self.assertEqual(self.voice.dispatch('a'), 'applied')
        self.assertEqual(self.voice.dispatch('b'), 'applied')
        self.assertEqual(self.voice.dispatch('c'), 'cancelled')
        self.assertEqual([k for k, *_ in self.calls], ['a', 'b', 'c', 'b'])

    async def test_live_readmission_and_no_private_replay(self):
        self.change(capture=False)
        await self.hear('a')
        self.voice.dispatch('a')
        self.assertEqual(self.calls, [('a', 'tea', 'panel')])
        self.change('panel', audience='guests')
        self.assertEqual(self.voice.deliver('a', self.emit), 'withheld')
        self.assertEqual(await self.hear('b'), 'denied')
        self.change('panel', audience='family')
        self.assertEqual(self.voice.deliver('a', self.emit), 'skipped')
        await self.hear('c')
        self.change('panel', visible=('different',))
        self.assertEqual(self.voice.dispatch('c'), 'denied')
        await self.hear('d')
        self.change('panel', capture=False)
        self.assertEqual(self.voice.dispatch('d'), 'denied')
        self.assertFalse(self.replies)

    async def test_grant_expiry_quiet_and_audience_scope(self):
        self.change('panel', speak=False)
        self.change(quiet=True)
        self.assertEqual(await self.hear('quiet'), 'denied')
        self.change(quiet=False, expires=2)
        await self.hear('early')
        self.now = 2
        self.assertEqual(self.voice.dispatch('early'), 'denied')
        self.change(audience='visitor', expires=60)
        self.assertEqual(await self.voice.hear('hush', [('tv', 'stop talking')], 'visitor'), 'denied')
        self.assertFalse(self.stops)
        self.change(audience='family')
        await self.hear('late')
        self.now += 30
        self.assertEqual(await self.hear('repair', 'cancel', 'late'), 'denied')
        self.assertEqual(self.voice.dispatch('late'), 'denied')
        self.assertFalse(self.calls)

    async def test_speaker_only_expiry(self):
        def announce(key):
            return self.voice.expiry(key, 'speaker', 'family', 10, self.emit)
        self.change('speaker', quiet=True)
        self.assertEqual(announce('a'), 'withheld')
        self.change('speaker', quiet=False)
        self.assertEqual(announce('a'), 'skipped')
        self.assertEqual(announce('b'), 'sent')
        self.now = 10
        self.assertEqual(announce('c'), 'withheld')
        self.assertEqual(self.replies, [('speaker', 'expiry')])
