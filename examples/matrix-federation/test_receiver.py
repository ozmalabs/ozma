import tempfile
import unittest
from pathlib import Path

from receiver import Receiver


class ReceiverTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.wall, self.tick = 10000, 100
        self.bob = self.restart()
        self.offer = {"id": "first", "expires_at": 10100,
                      "tiles": ["window", "camera"], "extra": "local only"}

    def restart(self):
        return Receiver(self.root, lambda: self.wall, lambda: self.tick)

    def approve(self, **changes):
        offer = dict(self.offer, **changes)
        request = self.bob.review(offer)
        return {"offer_id": offer["id"], "request_id": request["request_id"],
                "state": "active", "expires_at": offer["expires_at"],
                "tiles": ["window", "camera"]}

    def test_local_review_and_pending(self):
        peer = self.bob.sharing.get_peer("alice-controller")
        self.assertEqual(peer.owner_user_id, "alice")
        request = self.bob.review(self.offer)
        self.assertTrue(request["request_id"])
        self.assertEqual(request, {"request_id": request["request_id"], "offer_id": "first",
                                   "audience": "bob-controller", "tiles": ["window", "camera"]})
        self.assertEqual(self.bob.views(), [])
        reply = dict(request, expires_at=10100, state="active")
        self.bob.apply(dict(reply, state="pending", tiles=[]))
        self.bob.apply(dict(reply, request_id="wrong"))
        self.bob.apply(dict(reply, offer_id="wrong"))
        self.assertEqual(self.bob.views(), [])
        self.bob.apply(reply)
        self.assertEqual(self.bob.views(), ["window", "camera"])
        self.bob.sharing.remove_peer("alice-controller")
        self.assertEqual(self.bob.views(), [])

    def test_refused_reviews(self):
        for changes in ({"id": ""}, {"tiles": ["camera"]}, {"expires_at": self.wall},
                        {"expires_at": float("nan")}, {"expires_at": None}):
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                self.approve(**changes)

    def test_withdrawal_or_incomplete_pair_retires_both(self):
        for state, tiles in [("closed", []), ("denied", []), ("pending", []),
                             ("active", ["window"]), ("active", ["camera"])]:
            with self.subTest(state=state, tiles=tiles):
                reply = self.approve(id=state + str(tiles))
                self.bob.apply(reply)
                self.assertEqual(self.bob.views(), ["window", "camera"])
                self.bob.apply(dict(reply, state=state, tiles=tiles))
                self.assertEqual(self.bob.views(), [])
                self.bob.apply(reply)
                self.assertEqual(self.bob.views(), [])

    def test_disconnect_and_replacement(self):
        first = self.approve()
        self.bob.disconnect()
        self.bob.apply(first)
        self.assertEqual(self.bob.views(), [])
        with self.assertRaises(ValueError):
            self.approve()
        second = self.approve(id="second")
        self.assertNotEqual(first["request_id"], second["request_id"])
        self.bob.apply(first)
        self.assertEqual(self.bob.views(), [])
        self.bob.apply(second)
        self.assertEqual(self.bob.views(), ["window", "camera"])
        self.approve(id="third")
        self.bob.apply(second)
        self.assertEqual(self.bob.views(), [])

    def test_restart_forgets_admission_but_remembers_ids(self):
        for state in ("active", "pending"):
            reply = self.approve(id=state)
            if state == "active":
                self.bob.apply(reply)
            self.bob = self.restart()
            self.bob.apply(reply)
            self.assertEqual(self.bob.views(), [])
        for state in ("active", "pending"):
            with self.assertRaises(ValueError):
                self.approve(id=state)

    def test_reply_can_only_shorten_expiry(self):
        reply = self.approve()
        self.bob.apply(dict(reply, expires_at=10010))
        self.bob.apply(reply)
        self.assertEqual(self.bob.views(), ["window", "camera"])
        self.wall = 10010
        self.assertEqual(self.bob.views(), [])
        self.wall = 10000
        self.bob.apply(reply)
        self.assertEqual(self.bob.views(), [])
        with self.assertRaises(ValueError):
            self.approve()

    def test_monotonic_limit_includes_pending_time_and_clock_rollback(self):
        for lifetime in (100, 3600):
            duration = min(lifetime, 1800)
            reply = self.approve(id=str(lifetime), expires_at=self.wall + lifetime)
            self.wall -= 60
            self.tick += duration - 1
            self.bob.apply(reply)
            self.assertEqual(self.bob.views(), ["window", "camera"])
            self.tick += 1
            self.assertEqual(self.bob.views(), [])
