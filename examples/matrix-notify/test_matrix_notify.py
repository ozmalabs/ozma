# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
import io
import json
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import Mock, patch

import matrix_notify as m

with patch.object(sys, "path", [str(Path(__file__).resolve().parents[2]), *sys.path]):
    from controller.direct_owner_incident import DirectOwnerIncidents, Scope


ENTRY = {"incident_id": 1, "notice": "observer-reports-unreachable"}
CONFIG = dict(homeserver="https://matrix.invalid", room_id="!room:matrix.invalid", token="fake-only")


def response(status, data):
    result = Mock(status=status)
    result.read.return_value = json.dumps(data).encode()
    return result


class MatrixTests(unittest.TestCase):
    def setUp(self):
        transport = patch.object(m.http.client, "HTTPSConnection")
        self.https = transport.start()
        self.addCleanup(transport.stop)
        self.conn = self.https.return_value

    def test_owner_inbox_and_retry(self):
        with tempfile.TemporaryDirectory() as tmp:
            scope = Scope("owner", "observer", "private-subject", "vantage", "path")
            db = DirectOwnerIncidents(Path(tmp) / "incidents.db", scope)
            db.observe("observer", sequence=1, observed_at=10, result="unreachable")
            db.dispatch_one()
            entry, = db.inbox("owner")
            self.assertEqual(entry, ENTRY)
            entry.update(reason="sensitive", room_id="!override", body="@room")
            self.conn.getresponse.side_effect = [
                response(404, {"errcode": "M_NOT_FOUND"}), response(200, {"event_id": "$ok"})
            ] * 2
            txn = m.send(entry, "site-a", **CONFIG)
            self.assertEqual(m.send(ENTRY, "site-a", **CONFIG), txn)
            self.assertEqual(db.inspect("owner", 1)["status"], "triggered")
        get, put, retry_get, retry_put = self.conn.request.call_args_list
        self.assertEqual((get, put), (retry_get, retry_put))
        base = "/_matrix/client/v3/rooms/%21room%3Amatrix.invalid"
        self.assertEqual(get.args[:2], ("GET", base + "/state/m.room.encryption/"))
        self.assertEqual(put.args[:2], ("PUT", base + "/send/m.room.message/" + txn))
        self.assertEqual(put.args[3]["Authorization"], "Bearer fake-only")
        self.assertEqual(json.loads(put.args[2]), {
            "msgtype": "m.notice",
            "body": "Ozma: an observer reported an unreachable target. Check your Ozma inbox.",
        })
        self.assertNotEqual(txn, m.preview(ENTRY, "site-b")["txn_id"])
        self.assertNotEqual(txn, m.preview(dict(ENTRY, incident_id=2), "site-a")["txn_id"])

    def test_invalid_input_never_connects(self):
        for change in [dict(token=""), dict(token="a\nb"), dict(room_id="#alias:invalid"),
                       dict(homeserver="http://matrix.invalid"), dict(homeserver="https://a@b"),
                       dict(homeserver="https://matrix.invalid/path")]:
            with self.assertRaises(m.NotifyError):
                m.send(ENTRY, "site", **(CONFIG | change))
        for entry in [{}, dict(ENTRY, incident_id=True), dict(ENTRY, notice="resolved")]:
            with self.assertRaises(m.NotifyError):
                m.send(entry, "site", **CONFIG)
        self.https.assert_not_called()

    def test_encrypted_unknown_and_redirect_stop_before_put(self):
        for status in [200, 301, 307, 403, 404, 429, 500]:
            self.conn.reset_mock()
            self.conn.getresponse.return_value = response(status, {"error": "private"})
            with self.assertRaises(m.NotifyError) as failure:
                m.send(ENTRY, "site", **CONFIG)
            self.assertNotIn("private", str(failure.exception))
            self.conn.request.assert_called_once()

    def test_cli_dry_runs(self):
        for args in [["--demo"], ["--source", "demo"]]:
            with patch.object(sys, "argv", ["notify", *args]), patch.object(
                sys, "stdin", io.StringIO(json.dumps(ENTRY))
            ), patch.object(sys, "stdout", io.StringIO()) as out:
                self.assertEqual(m.main(), 0)
                self.assertEqual(json.loads(out.getvalue()), m.preview(ENTRY, "demo"))
        self.https.assert_not_called()

    def test_cli_put_failure_is_sanitized_without_retry(self):
        env = {"OZMA_MATRIX_HOMESERVER": CONFIG["homeserver"], "OZMA_MATRIX_ROOM_ID": CONFIG["room_id"],
               "OZMA_MATRIX_ACCESS_TOKEN": CONFIG["token"]}
        for failure in [response(307, {}), response(200, {}), TimeoutError("fake-only")]:
            self.conn.reset_mock()
            self.conn.getresponse.side_effect = [response(404, {"errcode": "M_NOT_FOUND"}), failure]
            with patch.dict(m.os.environ, env), patch.object(sys, "argv", ["notify", "--source", "site", "--send"]), \
                    patch.object(sys, "stdin", io.StringIO(json.dumps(ENTRY))), \
                    patch.object(sys, "stderr", io.StringIO()) as err:
                self.assertEqual(m.main(), 1)
                self.assertNotIn("fake-only", err.getvalue())
            self.assertEqual(self.conn.request.call_count, 2)
