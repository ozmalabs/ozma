# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Setup retry contract across controller instances sharing a simulated native node."""

import asyncio
import json
from datetime import datetime, timedelta, timezone

import httpx
import pytest

import api
import mesh_network
from .test_node_api_token_proxy import NODE_ID, _build_app

pytestmark = [pytest.mark.unit, pytest.mark.asyncio]
BASE = f"/api/v1/nodes/{NODE_ID}/setup-plans"
CHOICES = {"source": "controller", "control": False, "audio": False, "microphone": False,
           "clipboard": False, "quality": {"max_fps": 30, "max_bitrate_kbps": 2000}, "ttl_seconds": 600}
ACCEPT = {"alternative_id": "direct-native"}


class NativeNode:
    """Model ozma-session's atomic lookup by plan, including terminal records."""

    def __init__(self):
        self.now = datetime(2026, 12, 25, tzinfo=timezone.utc)
        self.posts = []
        self.created = []
        self.sessions = {}
        self.failure = None
        self.barrier = None
        self.hold = None
        self.arrived = asyncio.Event()
        self.reject = None
        self.mismatch = None

    async def request(self, node, method, path, *, body, **kwargs):
        assert (node, path) == (NODE_ID, "/api/v1/sessions/setup")
        if method == "GET":
            target = {"scope": "controller-native", "resource_id": NODE_ID}
            return httpx.Response(200, json={
                "target": target, "interaction": {"resource": target, "endpoint_id": "native-input"},
                "observation": {"scope": "controller-native", "status": "complete",
                                "source": "node-native-session", "revision": "fixture-1",
                                "observed_at": self.now.isoformat(), "max_age_seconds": 120},
                "route_id": "native-quic:fixture", "capture_id": "fixture",
                "capture_name": "Fixture", "browser": False,
            })
        assert method == "POST"
        self.posts.append(body)
        attempt = len(self.posts)
        request = json.loads(body)
        plan = request["admission"]["plan"]
        assert plan["observation"]["source"] == "node-native-session"
        assert plan["observation"]["revision"] == "fixture-1"
        key = plan["plan_id"]
        if self.hold:
            self.arrived.set()
            await asyncio.wait_for(self.hold.wait(), 5)
        if self.barrier:
            await asyncio.wait_for(self.barrier.wait(), 3)
        if self.reject:
            status, payload = self.reject
            return httpx.Response(status, json=payload)
        if self.failure == "refuse":
            return httpx.Response(409, json={"message": "No free session capacity"})
        if self.failure == "stale":
            return httpx.Response(409, json={"details": {"residuals": [{
                "requirement": "plan", "reason": "Setup plan expired before admission.",
                "recourse": "Review a fresh plan.",
            }]}})
        if key not in self.sessions:
            self.created.append(key)
            self.sessions[key] = {"id": f"opaque-{len(self.created)}", "state": "pending_consent"}
        if self.failure == "lost" or (self.failure == "lose-first" and attempt == 1):
            raise ConnectionResetError("lost after admission")
        if self.failure == "gateway":
            return httpx.Response(504, text="gateway timeout")
        if self.failure == "invalid":
            return httpx.Response(201, json={"session": {}})
        session = self.sessions[key]
        if self.mismatch == "missing":
            return httpx.Response(201, json={"session": {"id": "unrelated"}})
        feedback = {"plan_id": key, "request_id": plan["request_id"],
                    "alternative_id": request["admission"]["alternative_id"],
                    "session_id": session["id"], "session_state": session["state"], "outcomes": []}
        if self.mismatch:
            feedback[self.mismatch] = "unrelated"
        quality = request["spec"]["quality"]
        return httpx.Response(201, json={"session": session, "setup": {"feedback": feedback},
                                         "quality": {"requested": quality, "effective": quality}})


@pytest.fixture
def cluster(tmp_path, monkeypatch):
    node = NativeNode()

    class Clock(datetime):
        @classmethod
        def now(cls, tz=None):
            return node.now.astimezone(tz)

    monkeypatch.setattr(api, "datetime", Clock)
    monkeypatch.setattr(mesh_network, "CONFIG_PATH", tmp_path / "mesh_network.json")

    def worker():
        app, state = _build_app(7332, tmp_path)
        state.core_node_http = node.request
        return httpx.AsyncClient(transport=httpx.ASGITransport(app=app), base_url="http://testserver")

    return node, worker


async def preview(client):
    reply = await client.post(BASE, json=CHOICES)
    assert reply.status_code == 200, reply.text
    plan = reply.json()["plan"]
    assert plan["request_id"] == plan["plan_id"]
    return f"{BASE}/{plan['plan_id']}/accept"


def uncertain(reply, status):
    assert reply.status_code == status
    residual, = reply.json()["details"]["residuals"]
    assert "unknown" in residual["reason"]
    assert "target" in residual["recourse"] and "before" in residual["recourse"].lower()
    return residual["recourse"]


async def test_concurrent_accept_and_local_denial(cluster):
    node, worker = cluster
    async with worker() as client:
        url = await preview(client)
        assert not node.posts and not node.created
        node.barrier = asyncio.Barrier(2)
        replies = await asyncio.gather(*(client.post(url, json=ACCEPT) for _ in range(2)))
        node.barrier = None
        assert [r.status_code for r in replies] == [201, 201]
        assert replies[0].json() == replies[1].json()
        assert replies[0].json()["session"]["state"] == "pending_consent"
        assert len(node.posts) == 2 and node.posts[0] == node.posts[1]
        assert json.loads(node.posts[0])["spec"]["privacy"] == {"consent": "always", "indicate": True}
        key, = node.created
        node.sessions[key]["state"] = "rejected"
        assert (await client.post(url, json=ACCEPT)).json()["session"]["state"] == "rejected"
        assert node.created == [key]


async def test_refused_without_admission(cluster):
    node, worker = cluster
    async with worker() as client:
        node.failure = "refuse"
        reply = await client.post(await preview(client), json=ACCEPT)
        assert reply.status_code == 409 and "No free session capacity" in reply.text
        assert len(node.posts) == 1 and not node.created


@pytest.mark.parametrize("status,body", [(401, {}), (403, {}), (404, []), (422, {"error": "invalid"}),
                                         (429, {"details": {"residuals": ["malformed"]}})])
async def test_refusal_on_retry_cannot_rule_out_prior_creation(cluster, status, body):
    node, worker = cluster
    async with worker() as client:
        url = await preview(client)
        node.failure = "lost"
        assert (await client.post(url, json=ACCEPT)).status_code == 502
        node.reject = status, body
        reply = await client.post(url, json=ACCEPT)
        assert len(node.created) == 1 and len(node.posts) == 2
        assert "fresh" in uncertain(reply, 502 if status in (401, 403) else status)


@pytest.mark.parametrize("field", ["missing", "request_id", "plan_id", "alternative_id", "session_id", "session_state"])
async def test_require_correlated_feedback(cluster, field):
    node, worker = cluster
    async with worker() as client:
        node.mismatch = field
        reply = await client.post(await preview(client), json=ACCEPT)
        assert len(node.created) == 1
        assert "same plan" in uncertain(reply, 502)
        assert "unrelated" not in reply.text


async def test_other_worker_miss_while_original_post_outstanding(cluster):
    node, worker = cluster
    async with worker() as first, worker() as other:
        url = await preview(first)
        node.hold = asyncio.Event()
        pending = asyncio.create_task(first.post(url, json=ACCEPT))
        try:
            await asyncio.wait_for(node.arrived.wait(), 3)
            miss = await other.post(url, json=ACCEPT)
            assert await preview(other) != url
            assert not node.created and len(node.posts) == 1
        finally:
            node.hold.set()
            result = await pending
        assert result.status_code == 201 and len(node.created) == 1
        advice = uncertain(miss, 409)
        assert "expire" in advice and "in-flight" in advice


async def test_concurrent_control_retry_with_one_dropped_reply(cluster):
    node, worker = cluster
    async with worker() as client:
        plan = (await client.post(BASE, json={**CHOICES, "control": True})).json()["plan"]
        assert plan["required_grants"] == ["view", "control"]
        url = f"{BASE}/{plan['plan_id']}/accept"
        node.barrier = asyncio.Barrier(2)
        node.failure = "lose-first"
        replies = await asyncio.gather(*(client.post(url, json=ACCEPT) for _ in range(2)))
        assert sorted(r.status_code for r in replies) == [201, 502]
        assert len(node.created) == 1 and node.posts[0] == node.posts[1]
        spec = json.loads(node.posts[0])["spec"]
        assert spec["privacy"] == {"consent": "always", "indicate": True}
        assert spec["input"]["owner_only"] and spec["input"]["keyboard"]
        assert spec["input"]["pointer"] == "absolute" and "grants" not in spec


@pytest.mark.parametrize("failure,status", [("lost", 502), ("gateway", 504), ("invalid", 502)])
async def test_unconfirmed_reply_retry_same_plan(cluster, failure, status):
    node, worker = cluster
    async with worker() as client:
        url = await preview(client)
        node.failure = failure
        reply = await client.post(url, json=ACCEPT)
        assert len(node.posts) == len(node.created) == 1
        node.failure = None
        recovered = await client.post(url, json=ACCEPT)
        assert recovered.json()["session"] == node.sessions[node.created[0]]
        assert len(node.created) == 1 and node.posts[0] == node.posts[1]
        assert "same plan" in uncertain(reply, status)


async def test_other_worker_and_restart_after_lost_reply(cluster):
    node, worker = cluster
    async with worker() as first, worker() as other:
        url = await preview(first)
        node.failure = "lost"
        assert (await first.post(url, json=ACCEPT)).status_code == 502
        node.failure = None
        miss = await other.post(url, json=ACCEPT)
    async with worker() as restarted:
        retry = await restarted.post(url, json=ACCEPT)
        assert len(node.posts) == len(node.created) == 1
        for reply in (miss, retry):
            assert "fresh" in uncertain(reply, 409)


async def test_target_expiry_during_retry_does_not_disprove_prior_admission(cluster):
    node, worker = cluster
    async with worker() as client:
        url = await preview(client)
        node.failure = "lost"
        assert (await client.post(url, json=ACCEPT)).status_code == 502
        node.failure = "stale"
        reply = await client.post(url, json=ACCEPT)
        assert len(node.posts) == 2 and len(node.created) == 1
        assert "expired" in reply.text
        assert "fresh" in uncertain(reply, 409)


async def test_cache_preserves_live_plans_and_prunes_at_expiry(cluster):
    node, worker = cluster
    async with worker() as client:
        first = await preview(client)
        node.now += timedelta(seconds=1)
        others = [await preview(client) for _ in range(255)]
        assert (await client.post(BASE, json=CHOICES)).status_code == 503
        assert not node.posts
        node.failure = "lost"
        assert (await client.post(first, json=ACCEPT)).status_code == 502
        node.now += timedelta(seconds=119)
        expired = await client.post(first, json=ACCEPT)
        await preview(client)
        assert (await client.post(BASE, json=CHOICES)).status_code == 503
        evicted = await client.post(first, json=ACCEPT)
        assert len(node.posts) == len(node.created) == 1
        node.failure = None
        assert (await client.post(others[0], json=ACCEPT)).status_code == 201
        assert len(node.created) == 2
        for reply in (expired, evicted):
            assert "fresh" in uncertain(reply, 409)
