"""Reduce synthetic observations to an offline candidate, with no response values."""

from urllib.parse import parse_qsl, urlsplit


def dependencies(observations):
    """Check declared input origins against a fixture trace, without exporting values."""
    states = {}
    bindings = []
    for step, (gesture, target, body) in enumerate(observations):
        url = urlsplit(target)
        pairs = parse_qsl(url.query, strict_parsing=True)
        fields = dict(pairs)
        channel = fields.get('channel')
        if (channel not in ('a', 'b') or body.get('channel') != channel
                or body.get('tenant') != 'demo' or len(fields) != len(pairs)
                or url.netloc or url.scheme or url.fragment):
            raise ValueError('wrong fixture scope')
        sources = {'channel': 'gesture.channel'}
        if gesture in ('open', 'switch'):
            if url.path != '/history' or channel in states:
                raise ValueError('unexpected history read')
        elif gesture in ('older', 'events') and channel in states:
            key, field, path = (('cursor', 'next', '/history') if gesture == 'older'
                                else ('after', 'seq', '/events'))
            source, value = states[channel][field]
            if url.path != path or value is None or fields.get(key) != str(value):
                raise ValueError('unbound fixture argument')
            sources[key] = f'{source}.{field}'
        else:
            raise ValueError('missing producer')
        if fields.keys() != sources.keys():
            raise ValueError('unexpected query keys')
        if url.path == '/history':
            if channel in states and states[channel]['seq'][1] != body['seq']:
                raise ValueError('pagination revision changed')
            states[channel] = {k: (step, body[k]) for k in ('next', 'seq')}
        else:
            for event in body['events']:
                if event['seq'] != states[channel]['seq'][1] + 1:
                    raise ValueError('missing event')
                states[channel]['seq'] = (step, event['seq'])
        bindings.append(sources)
    return bindings


def candidate(observations):
    operations = {}
    for gesture, method, target, body in observations:
        url = urlsplit(target)
        query = parse_qsl(url.query, strict_parsing=True)
        keys = sorted(key for key, _ in query)
        if (method != 'GET' or url.scheme or url.netloc or url.fragment
                or url.path not in ('/history', '/events')
                or len(set(keys)) != len(keys) or 'channel' not in keys
                or not set(keys) <= {'channel', 'cursor', 'after'}):
            raise ValueError('outside the synthetic observation allowlist')
        if gesture not in ('open', 'older', 'events', 'switch'):
            raise ValueError('unknown fixture gesture')
        collection, = [key for key in ('rows', 'events') if isinstance(body.get(key), list)]
        fields = sorted(body)
        if not set(fields) <= {'tenant', 'channel', 'seq', 'rows', 'events', 'next'}:
            raise ValueError('unexpected response field')
        signature = (url.path, tuple(keys))
        op = operations.setdefault(signature, dict(method=method, path=url.path,
                                                  parameters=keys, collection=collection,
                                                  fields=fields, gestures=[]))
        if op['collection'] != collection or op['fields'] != fields:
            raise ValueError('inconsistent observations')
        op['gestures'].append(gesture)
    return dict(version=1, provenance='observed', live_access=False,
                operations=list(operations.values()))
