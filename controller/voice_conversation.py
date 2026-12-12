"""Scoped request/reply binding for a spoken reply and a pending download."""

from collections.abc import Callable
from dataclasses import asdict, dataclass
from time import monotonic
from uuid import uuid4


@dataclass(frozen=True)
class Reply:
    kind: str
    text: str
    ref: str | None = None

    def project(self) -> dict[str, str]:
        return {key: value for key, value in asdict(self).items() if value is not None}


class SimpleConversation:
    """One serialized, audience-scoped exchange; callbacks are trusted host bindings."""

    def __init__(self, *, presentation: str | None, download: str | None,
                 stop_speech: Callable[[str], bool], may_cancel: Callable[[str], bool],
                 cancel: Callable[[str], bool], clock: Callable[[], float] = monotonic):
        self.presentation = presentation
        self.download = download
        self._stop = stop_speech
        self._allowed = may_cancel
        self._cancel = cancel
        self._clock = clock
        self._question: tuple[str, str, float] | None = None

    def request(self, text: str, *, reply_to: str | None = None) -> Reply:
        message = text.casefold().strip().rstrip('.!?')
        if reply_to is not None or message == 'yes':
            question = self._question
            if not question or reply_to != question[0] or self._clock() >= question[2]:
                return Reply('clarify', 'Which current question do you mean?')
            if message == 'yes' and question[1] == self.download:
                self._question = None
                return self._cancel_download()
            if message not in ('stop talking', 'cancel download'):
                return Reply('clarify', 'Please name the target.')

        self._question = None
        if message == 'stop' and self.presentation and self.download:
            return self._ask('Stop the reply or cancel the download?', '')
        if message == 'stop talking' or (message == 'stop' and self.presentation):
            target = self.presentation
            if target and self._stop(target):
                self.presentation = None
                return Reply('stopped', 'Speech stopped.', target)
            return Reply('unknown', 'Speech stop unconfirmed.', target)
        if message in ('stop', 'cancel download') and self.download:
            return self._ask('Cancel the download?', self.download)
        return Reply('unsupported', 'No matching request.')

    def _ask(self, text: str, target: str) -> Reply:
        ref = uuid4().hex
        self._question = (ref, target, self._clock() + 30)
        return Reply('question', text, ref)

    def _cancel_download(self) -> Reply:
        target = self.download
        if not target or not self._allowed(target):
            return Reply('denied', 'Cancellation not authorized.', target)
        if not self._cancel(target):
            return Reply('unknown', 'Cancellation unconfirmed.', target)
        self.download = None
        return Reply('cancelled', 'Download cancelled.', target)
