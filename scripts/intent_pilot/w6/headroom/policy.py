"""B2 retention/eligibility policy shared by the W6 headroom probes.

The policy is deliberately small and side-effect free: callers supply the
observed page properties, and only an eligible foreground page on an approved
origin may be released. Protected, unknown, and fixed-background pages are
retained and their cost must be recorded separately.
"""

from urllib.parse import urlsplit


def origin_of(url):
    """Return a normalized scheme://host[:port] origin, or None."""
    if not url:
        return None
    parts = urlsplit(url)
    if parts.scheme not in ('http', 'https') or not parts.netloc:
        return None
    return f'{parts.scheme}://{parts.netloc}'


def classify_page(origin, approved_origins, *, role='foreground',
                  dirty_edit=False, protected=False, unknown_state=False):
    """Classify whether a page is eligible for B2 release.

    Returns ``{'eligible': bool, 'reasons': [...]}``. Any reason means retain.
    """
    reasons = []
    if role != 'foreground':
        reasons.append('not-foreground')
    if not origin or origin not in approved_origins:
        reasons.append('unknown-origin')
    if protected:
        reasons.append('protected-page')
    if dirty_edit:
        reasons.append('dirty-edit')
    if unknown_state:
        reasons.append('unknown-state')
    return {'eligible': not reasons, 'reasons': reasons}


def release_decision(origin, approved_origins, **kwargs):
    """Alias with a name that reads clearly at call sites and in reports."""
    return classify_page(origin, approved_origins, **kwargs)


def describe_eligibility(origin, approved_origins, **kwargs):
    result = classify_page(origin, approved_origins, **kwargs)
    result['origin'] = origin
    result['role'] = kwargs.get('role', 'foreground')
    return result
