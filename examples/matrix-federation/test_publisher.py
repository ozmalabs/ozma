import json
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch

from controller.sharing import SharingManager
from publisher import Publisher


class PublisherTests(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name) / "alice"
        self.now = 1000
        self.tick = 0
        self.pub = Publisher(self.root, now=lambda: self.now, monotonic=lambda: self.tick)
        self.offer = json.loads(json.dumps(self.pub.offer()))
        self.body = dict(offer_id=self.offer["id"], request_id="r1",
                         audience="bob-controller", tiles=["window", "camera"])

    def check(self, state, **changes):
        body = {**self.body, **changes}
        result = json.loads(json.dumps(self.pub.request(body)))
        self.assertEqual(result, dict(state=state, request_id=body["request_id"],
                                      offer_id=body["offer_id"], expires_at=2800,
                                      tiles=self.body["tiles"] if state == "active" else []))

    def grants(self):
        return SharingManager(self.root / "shares.json").list_all_grants()

    def test_consent_retry_and_verification_on_every_read(self):
        self.assertEqual(self.offer["expires_at"], 2800)
        self.assertEqual(self.offer["tiles"], self.body["tiles"])
        self.assertEqual(self.pub.offer(), self.offer)
        self.check("pending")
        self.check("pending")
        self.check("denied", request_id="other")
        self.assertEqual(self.grants(), [])
        self.pub.approve()
        manager = self.pub._sharing
        with patch.object(manager, "verify_grant_token", wraps=manager.verify_grant_token) as verify:
            self.check("active")
            self.check("active")
            self.assertEqual(verify.call_count, 4)
        grants = self.grants()
        self.assertEqual(len(grants), 2)
        self.assertEqual({g.alias for g in grants}, {"window", "camera"})
        for grant in grants:
            self.assertEqual(grant.permissions, ["read"])
            self.assertTrue(grant.active)
        manager.revoke_grant(grants[1].id)
        self.check("closed")
        self.assertTrue(all(g.revoked for g in self.grants()))

    def test_exact_request(self):
        with self.assertRaises(ValueError):
            self.pub.request(dict(self.body, consent=True))
        self.check("denied", tiles=["camera"])
        self.check("denied", tiles=["camera", "window"])
        self.check("denied", audience="other")
        self.pub.approve()
        self.check("active")
        self.check("denied", audience="other")
        self.check("denied", request_id="r2")

    def test_deadline_is_exclusive_and_terminal(self):
        self.pub.approve()
        self.check("active")
        self.now = 2799
        self.check("active")
        self.now = 2800
        self.check("closed")
        self.assertTrue(all(g.revoked for g in self.grants()))
        self.now = 1000
        self.check("closed")

    def test_clock_rollback_cannot_extend_approval(self):
        self.pub.approve()
        self.check('active')
        self.now -= 500
        self.tick = 1800
        self.check('closed')
        self.assertTrue(all(g.revoked for g in self.grants()))

    def test_replacement_before_consent(self):
        self.check("pending")
        self.pub.replace_camera()
        self.pub.approve()
        self.check("closed")
        self.assertEqual(self.grants(), [])
        fresh = self.pub.offer()
        self.assertNotEqual(fresh["id"], self.offer["id"])
        self.check("pending", offer_id=fresh["id"])

    def test_retire_both_tiles(self):
        for retire in (self.pub.withdraw, self.pub.replace_camera):
            self.body["offer_id"] = self.pub.offer()["id"]
            self.pub.approve()
            self.check("active")
            retire()
            self.check("closed")
            self.assertTrue(all(g.revoked for g in self.grants()))

    def test_restart(self):
        self.pub.approve()
        self.check("active")
        restarted = Publisher(self.root)
        self.assertTrue(all(g.revoked for g in self.grants()))
        self.assertNotEqual(restarted.offer()["id"], self.offer["id"])
        self.assertEqual(restarted.request(self.body)["state"], "closed")

    def test_partial_grant_failure(self):
        self.pub.approve()
        manager = self.pub._sharing
        with patch.object(manager, "_ownership_resolver", side_effect=["alice", None]):
            self.check("closed")
        self.assertEqual([g.revoked for g in self.grants()], [True])
