# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Offline Moonfin advisory. Pipe a Jellyfin /Sessions array or
{"snapshots": [sessions_array, ...]} to python -m controller.picture_moonfin
--device-id ID. The configured device ID is authoritative, never a client name.
"""
import argparse
import json
import sys
from copy import deepcopy

if __package__:
    from . import picture_policy
else:
    import picture_policy


def _id(value):
    return value if isinstance(value, str) and value.strip() else None


def _delivery(session, state):
    method = state.get('PlayMethod')
    if session.get('TranscodingInfo') is not None or method in ('Transcode', 'DirectStream'):
        return 'transformed'
    return 'direct_play' if method == 'DirectPlay' else 'unknown'


def _metadata(item, source_id, delivery):
    # Genre survives a transcode; the source transfer function may not.
    basic = {k: item[k] for k in ('Type', 'MediaType', 'Genres') if k in item}
    if delivery != 'direct_play':
        return basic
    sources = item.get('MediaSources')
    if not sources:
        return item
    if not isinstance(sources, list):
        return basic
    matches = [s for s in sources if isinstance(s, dict) and
               (s.get('Id') == source_id if source_id else len(sources) == 1)]
    # Do not let the analyzer fall back to the first version or item-level streams.
    if len(matches) != 1:
        return basic
    return dict(basic, MediaSources=matches)


class MoonfinObserver:
    """Feed complete snapshots in order. update returns one event or None on no change."""

    def __init__(self, device_id, display=None, *, preference='reference', lux=None):
        if not _id(device_id):
            raise ValueError('An explicit Moonfin DeviceId is required')
        self._device_id = device_id
        self._display = dict(display or {}, owns_pixels=False, qualification={})
        self._preference = preference
        self._lux = lux
        self._previous = None

    def update(self, sessions):
        if not isinstance(sessions, list) or not all(isinstance(s, dict) for s in sessions):
            raise ValueError('Expected a Jellyfin Sessions array')
        matches = [s for s in sessions if s.get('DeviceId') == self._device_id]
        session = matches[0] if len(matches) == 1 else {}
        item = session.get('NowPlayingItem')
        if not isinstance(item, dict) or not _id(item.get('Id')):
            if self._previous is None:
                return None
            self._previous = None
            return {'event': 'stop', 'advisory_only': True}

        state = session.get('PlayState')
        state = state if isinstance(state, dict) else {}
        source_id = _id(state.get('MediaSourceId'))
        delivery = _delivery(session, state)
        metadata = _metadata(item, source_id, delivery)
        plan = picture_policy.plan(metadata, self._display, preference=self._preference, lux=self._lux)
        # Only export policy evidence and advice, never display context or controls.
        advice = {k: plan[k] for k in ('content', 'viewing', 'intent', 'output', 'recommendation')}
        paused = state.get('IsPaused')
        advice.update(delivery=delivery, paused=paused if isinstance(paused, bool) else None)
        current = (_id(session.get('Id')), item['Id'], source_id, advice)
        if current == self._previous:
            return None
        event = 'start' if self._previous is None else 'change'
        self._previous = deepcopy(current)
        return {'event': event, 'advisory_only': True, **advice}

    async def observe(self, router):
        """One explicit read. An unavailable provider is never a playback stop."""
        return self.update(await router.moonfin_sessions(self._device_id))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--device-id', required=True)
    parser.add_argument('--preference', default='reference', choices=picture_policy.PREFERENCES)
    parser.add_argument('--lux', type=float)
    parser.add_argument('--display-json', type=argparse.FileType('r'), help='Trusted local display and optional profile catalog')
    args = parser.parse_args()
    try:
        if args.display_json is not None:
            with args.display_json as stream:
                args.display = json.load(stream)
            if not isinstance(args.display, dict):
                raise ValueError('Expected display object')
        del args.display_json
        observer = MoonfinObserver(**vars(args))
        data = json.load(sys.stdin)
        snapshots = data.get('snapshots') if isinstance(data, dict) else [data]
        if not isinstance(snapshots, list):
            raise ValueError('Invalid snapshots')
        events = [event for snapshot in snapshots if (event := observer.update(snapshot))]
        print(json.dumps(events, allow_nan=False))
    except (ValueError, RecursionError):
        parser.error('Invalid snapshot JSON, device ID or viewing options')


if __name__ == '__main__':
    main()
