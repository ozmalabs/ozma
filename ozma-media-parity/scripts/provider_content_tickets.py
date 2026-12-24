# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""One ephemeral Python signing authority, private pipes only."""
import json
import os
from pathlib import Path
import sys
from unittest.mock import patch

assert Path.cwd().stat().st_mode & 0o777 == 0o700 and not any(Path.cwd().iterdir())
os.umask(0o077)
repo = Path(__file__).resolve().parents[2]
sys.path[:0] = [str(repo / 'controller'), str(repo)]
from api import _create_media_content_ticket, _media_content_ticket_binding
from auth import IdentityKeyPair, MediaTicketAuthority, create_jwt

authority = MediaTicketAuthority(None, IdentityKeyPair.generate(), None, None)
print(json.dumps(list(authority.public_keys[0])), flush=True)
spec = json.loads(sys.stdin.readline())
user = 'fixture-user-1'
claims = _media_content_ticket_binding(principal_user_id=user, principal_scope='viewer:fixture-user-1',
                                       offer_id=spec['offer'], grant_id=spec['grant'],
                                       source_revision=spec['revision'])


def issue(subject=user, signer=authority.signer, **changes):
    return _create_media_content_ticket(signer, subject=subject, claims=claims | changes)


valid = issue()
assert authority.verify(valid)['offer_id'] == spec['offer']
with patch('auth.time.time', return_value=1):
    expired = issue()
print(json.dumps(dict(valid=valid, expired=expired, foreign=issue('fixture-user-2'),
                      scope=issue(principal_scope='viewer:bob'), grant=issue(grant_id='old'),
                      revision=issue(source_revision='0' * 64), wrong_key=issue(signer=IdentityKeyPair.generate()),
                      wrong_audience=create_jwt(authority.signer, ['read'], subject=user,
                                                audience='other', extra_claims=claims))), flush=True)
