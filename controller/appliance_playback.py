"""Offline A7 evidence rules. These records never issue playback grants."""

from dataclasses import dataclass


@dataclass(frozen=True)
class Route:
    clip: str
    source: str
    receiver: str
    transform: str = 'direct'
    audience: str = 'fixture-viewer'
    grant: str = 'synthetic-only'

    @property
    def expected(self):
        return {
            ('sdr', 'direct'): 'sdr',
            ('hdr10', 'direct'): 'hdr10',
            ('dv5', 'direct'): 'dolby-vision',
            ('dv5', 'apply-rpu'): 'hdr10',
            ('hdr10', 'tone-map'): 'sdr',
        }.get((self.source, self.transform))

    @property
    def scope(self):
        return {'native-media': 'tv-local', 'browser': 'tv-local',
                'hdmi': 'lab', 'mpv-null': 'fixture'}.get(self.receiver)


def evaluate(route, *, approved, supported, receiver_output=None, panel=None):
    """Require two separate observations; panel is (independent method, mode)."""
    expected = route.expected
    if (not route.clip or not route.audience or not route.grant or not route.scope
            or expected is None or route.transform not in approved or expected not in supported):
        return 'rejected'
    if route.scope == 'fixture':
        return 'fixture-only'
    if receiver_output is not None and receiver_output != expected:
        return 'receiver-mismatch'
    if not panel or panel[0] not in ('panel-osd', 'panel-diagnostics'):
        return 'unverified'
    if panel[1] != expected:
        return 'panel-mismatch'
    if receiver_output is None:
        return 'unverified'
    return 'matched-' + route.scope


def fallback(request, verified, *, approved, supported):
    """Offer only a previously verified rendition at the same endpoint and scope."""
    for candidate in verified:
        if (candidate != request and candidate.clip == request.clip
                and candidate.source == request.source and candidate.receiver == request.receiver
                and candidate.audience == request.audience and candidate.grant == request.grant
                and evaluate(candidate, approved=approved, supported=supported) != 'rejected'):
            return candidate
    return None
