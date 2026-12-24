"""Build the ControllerEdge stream corpus in a private, empty test directory."""

import json
import logging
import os
from pathlib import Path
import sys


def capture():
    root = Path.cwd()
    assert not any(root.iterdir())
    repo = Path(__file__).resolve().parents[2]
    sys.path[:0] = [str(repo), str(repo / 'controller'),
                    str(repo / 'ozma-controller/tests/fixtures')]
    from fastapi.testclient import TestClient
    from media_credential_edge import get, setup

    app, item, session, cases = setup(root)
    runtime = app.state.jellyfin_compat_runtime
    _, _, scope, viewer = app.state.media_catalog_runtime
    users = [user.id for user in runtime.user_manager.list_users()]
    rows = []
    with TestClient(app) as client:
        for prefix in ('', '/emby'):
            path = f'{prefix}/Videos/{item}/stream'
            for label, ticket, emby, auth, expected in cases:
                query = 'PlaySessionId=' + session + ('&api_key=' + ticket if ticket else '')
                headers = []
                if expected != 200:
                    headers.append(('range', 'bytes=32-' if expected == 416 else 'bytes=5-10'))
                if auth:
                    headers.append(('authorization', f'MediaBrowser Client="Edge", Token="{auth}"'))
                if emby:
                    headers.append(('x-emby-token', emby))
                status = get(client, path, query, headers)['status']
                assert status == expected, label
                binding = runtime.authorize_stream_ticket(ticket, item) if ticket else None
                rows.append(dict(label=label, path=path, ticket=ticket, headers=headers,
                                 status=status, via_ticket=binding is not None))
    return dict(users=users, scope=scope, viewer=viewer, rows=rows)


if __name__ == '__main__':
    logging.disable(logging.CRITICAL)
    with os.fdopen(os.dup(1), 'w') as pipe:
        os.dup2(2, 1)
        json.dump(capture(), pipe)
