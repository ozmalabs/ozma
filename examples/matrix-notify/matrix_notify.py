# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""One-way Matrix delivery of a single trusted Ozma owner inbox notice."""

import argparse
import hashlib
import http.client
import json
import os
import re
import sys
from urllib.parse import quote, urlsplit


class NotifyError(Exception):
    pass


def preview(entry, source):
    """Allowlist the inbox event and derive a stable, source-scoped retry key."""
    if not isinstance(source, str) or not re.fullmatch(r"[A-Za-z0-9_.-]{1,128}", source):
        raise NotifyError("A stable source identifier is required")
    if not isinstance(entry, dict) or entry.get("notice") != "observer-reports-unreachable":
        raise NotifyError("Unsupported inbox notice")
    incident = entry.get("incident_id")
    if type(incident) is not int or not 0 < incident < 2**63:
        raise NotifyError("Invalid incident ID")
    key = f"ozma:owner-inbox:v1:{source}:{incident}:{entry['notice']}"
    return {
        "txn_id": hashlib.sha256(key.encode()).hexdigest(),
        "content": {
            "msgtype": "m.notice",
            "body": "Ozma: an observer reported an unreachable target. Check your Ozma inbox.",
        },
    }


def _request(server, token, method, path, content=None):
    headers = {"Authorization": f"Bearer {token}"}
    body = None
    if content is not None:
        headers["Content-Type"] = "application/json"
        body = json.dumps(content).encode()
    # HTTPSConnection verifies certificates and never follows redirects.
    conn = http.client.HTTPSConnection(server.hostname, server.port, timeout=10)
    try:
        conn.request(method, path, body, headers)
        response = conn.getresponse()
        if response.status not in (200, 404):
            raise NotifyError("Matrix request rejected")
        raw = response.read(65537)
        if len(raw) > 65536:
            raise NotifyError("Oversized Matrix response")
        data = json.loads(raw)
        if not isinstance(data, dict):
            raise NotifyError("Invalid Matrix response")
        return response.status, data
    finally:
        conn.close()


def send(entry, source, *, homeserver, room_id, token):
    """Send once to an explicitly configured plaintext room. Return the txn ID."""
    event = preview(entry, source)
    if not re.fullmatch(r"https://(?:[a-zA-Z0-9.-]+|\[[0-9a-fA-F:]+\])(?::[0-9]+)?/?", homeserver):
        raise NotifyError("Expected an HTTPS homeserver origin")
    if not re.fullmatch(r"![^\s/?#]+", room_id) or not re.fullmatch(r"[!-~]+", token):
        raise NotifyError("Matrix room ID and access token required")
    base = "/_matrix/client/v3/rooms/" + quote(room_id, safe="")
    try:
        server = urlsplit(homeserver)
        if server.port == 0:
            raise NotifyError("Invalid homeserver port")
        status, state = _request(server, token, "GET", base + "/state/m.room.encryption/")
        if status != 404 or state.get("errcode") != "M_NOT_FOUND":
            raise NotifyError("Room encrypted or encryption state unknown")
        path = base + "/send/m.room.message/" + event["txn_id"]
        status, result = _request(server, token, "PUT", path, event["content"])
        event_id = result.get("event_id")
        if status != 200 or not isinstance(event_id, str) or not event_id.startswith("$") or len(event_id) < 2:
            raise NotifyError("Matrix delivery unconfirmed")
    except (ValueError, OSError, http.client.HTTPException, RecursionError, OverflowError):
        # Transport errors can contain headers, paths or server-controlled text.
        raise NotifyError("Matrix request failed; delivery unconfirmed") from None
    return event["txn_id"]


class _Parser(argparse.ArgumentParser):
    def error(self, message):
        # Never echo unknown arguments, including accidentally supplied secrets.
        self.exit(2, "Invalid arguments; see --help\n")


def main():
    parser = _Parser(description=__doc__, allow_abbrev=False)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--demo", action="store_true", help="preview a synthetic inbox entry")
    mode.add_argument("--send", action="store_true", help="send stdin notice to configured Matrix room")
    parser.add_argument("--source", help="stable unique identifier for the incident database")
    args = parser.parse_args()
    try:
        if args.demo:
            entry = {"incident_id": 1, "notice": "observer-reports-unreachable"}
            source = args.source or "demo"
        else:
            source = args.source
            entry = json.load(sys.stdin)
        if args.send:
            txn = send(entry, source, homeserver=os.environ.get("OZMA_MATRIX_HOMESERVER", ""),
                       room_id=os.environ.get("OZMA_MATRIX_ROOM_ID", ""),
                       token=os.environ.get("OZMA_MATRIX_ACCESS_TOKEN", ""))
            print(json.dumps({"accepted": True, "txn_id": txn}))
        else:
            print(json.dumps(preview(entry, source)))
    except NotifyError as error:
        print(error, file=sys.stderr)
        return 1
    except (ValueError, OSError, RecursionError):
        print("Unable to process notice", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
