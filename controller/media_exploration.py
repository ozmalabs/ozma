"""Per-viewer, read-only navigation over reviewed OzmaMedia relationships."""
from secrets import token_hex
from .ozma_media import OzmaMedia


class MediaExploration:
    """Host constructs one instance per publication, binding scope and admission.

    `current` checks the authenticated seat, publication lifetime and audience.
    Only pass the opaque choice to read(); never accept a client-supplied scope.
    """
    def __init__(self, repository, scope, subject, *, current):
        self._repo, self._scope = repository, scope
        self._current = current
        self._subject = subject
        self._revision = repository._revision(scope, subject) if current() is True else None
        self._offers = {}
        self._path = ()
        self._after = 0

    def close(self):
        self._revision = None
        self._path = ()
        self._offers.clear()

    def _facts(self, key):
        view = OzmaMedia.from_index(self._repo._index, self._scope, key)
        if not view:
            return None
        facts = {m['kind']: m['value'] for m in view['metadata']}
        if not facts.get('title'):
            return None
        return dict(title=facts['title'][:96], description=facts.get('description', '')[:384])

    def read(self, choice=None):
        if (not self._revision or self._current() is not True or
                self._repo._revision(self._scope, self._subject) != self._revision):
            return self.close()
        if choice is not None:
            if not isinstance(choice, str) or choice not in self._offers:
                return None
            self._path, self._after = self._offers[choice]
        self._offers.clear()
        key = self._subject
        seen = {key}
        for link_id, _ in self._path:
            links, _ = self._repo.browse_links(self._scope, key, exact=link_id)
            if not links:
                return self.close()
            key = links[0].association.target
            seen.add(key)
        view = self._facts(key)
        if not view:
            return self.close()

        def offer(path, after):
            token = token_hex(16)
            self._offers[token] = (path, after)
            return token

        view['items'] = []
        if self._path:
            view['back'] = offer(self._path[:-1], self._path[-1][1])
        if self._after:
            view['first'] = offer(self._path, 0)
        if len(self._path) < 6:
            links, cursor = self._repo.browse_links(self._scope, key, after=self._after)
            for link in links:
                target = link.association.target
                if target in seen:
                    continue
                facts = self._facts(target)
                if facts:
                    view['items'].append(dict(title=facts['title'], kind=link.association.kind.value,
                        choice=offer((*self._path, (link.link_id, self._after)), 0)))
            if cursor is not None:
                view['more'] = offer(self._path, cursor)
        if self._current() is not True:
            return self.close()
        return view
