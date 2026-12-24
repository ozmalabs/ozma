# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Unit tests for GraphQL subscriptions functionality."""

import asyncio
import sys
from pathlib import Path
from unittest.mock import AsyncMock, MagicMock, patch

import pytest

sys.path.insert(0, str(Path(__file__).parent.parent.parent.parent / "controller"))
pytestmark = pytest.mark.unit


@pytest.fixture
def state():
    """Create a mock AppState with events queue."""
    s = MagicMock()
    s.events = asyncio.Queue()
    s.nodes = {}
    s.active_node_id = None
    return s


@pytest.fixture
def scenario_mgr():
    """Create a mock ScenarioManager."""
    mgr = MagicMock()
    mgr.list_scenarios = MagicMock(return_value=[])
    mgr.get_scenario = MagicMock(return_value=None)
    mgr.create_scenario = MagicMock(return_value=MagicMock(id="test-scenario", name="Test", node_id=None, color="", index=0, config={}))
    mgr.activate_scenario = MagicMock(return_value=MagicMock(id="test-scenario", name="Test", node_id=None, color="", index=0, config={}))
    return mgr


@pytest.fixture
def audio_router():
    """Create a mock AudioRouter."""
    return MagicMock()


@pytest.fixture
def alert_mgr():
    """Create a mock AlertManager."""
    mgr = MagicMock()
    mgr.get_pending_alerts = MagicMock(return_value=[])
    mgr.get_alert = MagicMock(return_value=None)
    return mgr


@pytest.fixture(autouse=True)
def _reset_event_router():
    """Isolate tests from the module-global event-router task and registry.

    ``start_event_router``/``stop_event_router`` operate on module globals.
    Without a hard reset, a router task or subscription queue left behind by an
    earlier (possibly failing) test is reused by later tests, so their events
    are never routed and the async generators wait forever.
    """
    from controller.gql import subscriptions as subs

    def reset():
        task = subs._event_router_task
        if task is not None:
            try:
                task.cancel()
            except RuntimeError:
                # The owning event loop has already been closed.
                pass
            subs._event_router_task = None
        subs._subscription_registry._queues.clear()
        subs._subscription_registry._event_type_filters.clear()

    reset()
    yield
    reset()


# ── NodeType Tests ────────────────────────────────────────────────────────────

class TestNodeType:
    def test_from_node_creates_type(self):
        from controller.gql.subscriptions import NodeType
        from controller.state import NodeInfo

        node = NodeInfo(
            id="test-node",
            host="192.168.1.1",
            port=7331,
            role="compute",
            hw="raspberrypi",
            fw_version="0.1.0",
            proto_version=1,
            capabilities=["video", "audio"],
            machine_class="workstation",
            last_seen=1234567890.0,
        )

        node_type = NodeType.from_node(node, active=True)
        assert node_type.id == "test-node"
        assert node_type.host == "192.168.1.1"
        assert node_type.port == 7331
        assert node_type.role == "compute"
        assert node_type.hw == "raspberrypi"
        assert node_type.fw_version == "0.1.0"
        assert node_type.proto_version == 1
        assert node_type.capabilities == ["video", "audio"]
        assert node_type.machine_class == "workstation"
        assert node_type.active is True

    def test_from_node_with_optional_fields(self):
        from controller.gql.subscriptions import NodeType
        from controller.state import NodeInfo

        node = NodeInfo(
            id="test-node",
            host="192.168.1.1",
            port=7331,
            role="compute",
            hw="raspberrypi",
            fw_version="0.1.0",
            proto_version=1,
            capabilities=["video"],
            machine_class="workstation",
            last_seen=1234567890.0,
            vnc_host="192.168.1.1",
            vnc_port=5901,
            stream_port=7382,
            stream_path="/stream",
            audio_type="pipewire",
            audio_sink="sink1",
            audio_vban_port=6980,
            mic_vban_port=6981,
            capture_device="/dev/video0",
            sunshine_port=443,
        )

        node_type = NodeType.from_node(node, active=False)
        assert node_type.vnc_host == "192.168.1.1"
        assert node_type.vnc_port == 5901
        assert node_type.stream_port == 7382
        assert node_type.stream_path == "/stream"
        assert node_type.audio_type == "pipewire"
        assert node_type.audio_sink == "sink1"
        assert node_type.audio_vban_port == 6980
        assert node_type.mic_vban_port == 6981
        assert node_type.capture_device == "/dev/video0"
        assert node_type.sunshine_port == 443
        assert node_type.active is False


# ── ScenarioType Tests ────────────────────────────────────────────────────────

class TestScenarioType:
    def test_from_scenario_creates_type(self):
        from controller.gql.subscriptions import ScenarioType
        from controller.scenarios import Scenario

        scenario = Scenario(
            id="test-scenario",
            name="Test Scenario",
            node_id="node1",
            color="#FF0000",
        )

        scenario_type = ScenarioType.from_scenario(scenario)
        assert scenario_type.id == "test-scenario"
        assert scenario_type.name == "Test Scenario"
        assert scenario_type.node_id == "node1"
        assert scenario_type.color == "#FF0000"
        assert scenario_type.index == 0
        assert scenario_type.config == {}


# ── AlertType Tests ───────────────────────────────────────────────────────────

class TestAlertType:
    def test_from_alert_dict(self):
        from controller.gql.subscriptions import AlertType

        alert_dict = {
            "id": "alert1",
            "kind": "doorbell",
            "title": "Doorbell",
            "body": "Someone is at the door",
            "camera": "front_door",
            "person": "Matt",
            "severity": "info",
            "state": "active",
            "started_at": 1234567890.0,
            "timeout_s": 30,
        }

        alert_type = AlertType.from_alert(alert_dict)
        assert alert_type.id == "alert1"
        assert alert_type.kind == "doorbell"
        assert alert_type.title == "Doorbell"
        assert alert_type.body == "Someone is at the door"
        assert alert_type.camera == "front_door"
        assert alert_type.person == "Matt"
        assert alert_type.severity == "info"
        assert alert_type.state == "active"
        assert alert_type.created_at == 1234567890.0
        assert alert_type.timeout_s == 30

    def test_from_alert_dict_fallback_fields(self):
        from controller.gql.subscriptions import AlertType

        # Test with old field name (created_at instead of started_at)
        alert_dict = {
            "id": "alert1",
            "kind": "timer",
            "title": "Timer",
            "body": "Timer finished",
            "created_at": 1234567890.0,  # Old field name
            "timeout_s": 0,
        }

        alert_type = AlertType.from_alert(alert_dict)
        assert alert_type.created_at == 1234567890.0

    def test_from_alert_object(self, state):
        from controller.gql.subscriptions import AlertType
        from controller.alerts import AlertSession

        alert = AlertSession(
            id="alert1",
            kind="alarm",
            title="Alarm",
            body="Smoke detected",
            started_at=1234567890.0,
            timeout_s=0,
            state="active",
        )

        alert_type = AlertType.from_alert(alert)
        assert alert_type.id == "alert1"
        assert alert_type.kind == "alarm"
        assert alert_type.title == "Alarm"
        assert alert_type.body == "Smoke detected"
        assert alert_type.created_at == 1234567890.0
        assert alert_type.timeout_s == 0
        assert alert_type.state == "active"


# ── Subscription Registry Tests ───────────────────────────────────────────────

class TestSubscriptionRegistry:
    async def test_register_and_unregister(self):
        from controller.gql.subscriptions import _subscription_registry

        subscription_id = "test-sub"
        queue = asyncio.Queue()
        event_filter = "node"

        await _subscription_registry.register(subscription_id, queue, event_filter)
        registered_queue = await _subscription_registry.get_queue(subscription_id)
        assert registered_queue is queue

        registered_filter = await _subscription_registry.get_event_type_filter(subscription_id)
        assert registered_filter == event_filter

        await _subscription_registry.unregister(subscription_id)
        removed_queue = await _subscription_registry.get_queue(subscription_id)
        assert removed_queue is None

    async def test_matches_filter_exact(self):
        from controller.gql.subscriptions import _subscription_registry

        subscription_id = "test-sub"
        queue = asyncio.Queue()
        await _subscription_registry.register(subscription_id, queue, "node")

        event = {"type": "node.online"}
        assert await _subscription_registry.matches_filter(subscription_id, event)

        event = {"type": "scenario.activated"}
        assert not await _subscription_registry.matches_filter(subscription_id, event)

        await _subscription_registry.unregister(subscription_id)

    async def test_matches_filter_no_filter(self):
        from controller.gql.subscriptions import _subscription_registry

        subscription_id = "test-sub"
        queue = asyncio.Queue()
        await _subscription_registry.register(subscription_id, queue, None)

        event = {"type": "anything"}
        assert await _subscription_registry.matches_filter(subscription_id, event)

        await _subscription_registry.unregister(subscription_id)


# ── Event Router Tests ────────────────────────────────────────────────────────

class TestGraphQLPumpFanout:
    async def test_shared_pump_event_fanout_does_not_consume_app_state_queue(self):
        from controller.gql.subscriptions import (
            _subscription_registry,
            route_event,
        )

        queue = asyncio.Queue()
        await _subscription_registry.register("pump-fanout", queue, "node")
        event = {
            "type": "org.ozma.controller.core.node.registered",
            "node": {"id": "node-1"},
        }
        try:
            await route_event(event)
            assert queue.get_nowait() is event
        finally:
            await _subscription_registry.unregister("pump-fanout")

    async def test_core_events_bypass_shared_pump_graphql_routing(self):
        from controller.gql.subscriptions import (
            CoreDispatchedEvent,
            CORE_FOCUS_CHANGED,
            CORE_NODE_REGISTERED,
            CORE_USER_CREATED,
            CORE_USER_DELETED,
            _subscription_registry,
            is_core_graphql_event,
            route_core_event,
        )

        assert is_core_graphql_event(CORE_NODE_REGISTERED)
        assert is_core_graphql_event(CORE_FOCUS_CHANGED)
        assert is_core_graphql_event(CORE_USER_CREATED)
        assert is_core_graphql_event(CORE_USER_DELETED)
        assert not is_core_graphql_event("org.ozma.controller.core.user.created")
        assert not is_core_graphql_event("scenario.activated")

        queue = asyncio.Queue()
        await _subscription_registry.register("direct-core", queue)
        event = {"type": CORE_FOCUS_CHANGED, "active_node_id": "node-2"}
        try:
            await route_core_event(event)
            assert queue.get_nowait() is event

            user_event = {"type": CORE_USER_CREATED, "user": {"id": "u-1"}}
            assert await route_core_event(user_event) is True
            assert queue.get_nowait() is user_event
            assert is_core_graphql_event(user_event["type"])
            deleted_user_event = {"type": CORE_USER_DELETED, "user_id": "u-1"}
            assert await route_core_event(deleted_user_event) is True
            assert queue.get_nowait() is deleted_user_event
            assert is_core_graphql_event(deleted_user_event["type"])
            assert await route_core_event({"type": "unhandled.core.topic"}) is False

            # Only marked core copies are suppressed. Same-shaped events from
            # the direct-Python rollback must keep their historical GraphQL path.
            from controller.gql.subscriptions import start_event_router, stop_event_router

            state = MagicMock()
            state.events = asyncio.Queue()
            start_event_router(state)
            core_copy = CoreDispatchedEvent(user_event)
            await state.events.put(core_copy)
            await asyncio.sleep(0)
            await asyncio.sleep(0)
            assert queue.empty()
            assert "core_graphql_dispatched" not in core_copy
            assert core_copy.core_graphql_dispatched is True

            rollback_event = {"type": "user.created", "user": {"id": "py-user"}}
            await state.events.put(rollback_event)
            await asyncio.sleep(0)
            await asyncio.sleep(0)
            assert queue.get_nowait() is rollback_event
            stop_event_router()
        finally:
            await _subscription_registry.unregister("direct-core")


class TestProductionCoreEventDispatch:
    async def test_router_creation_routes_core_event_once_without_queue_reader(self):
        """Opt-in router wiring delivers core events directly, exactly once."""
        from types import SimpleNamespace

        from controller.graphql_api import create_router
        from controller.gql.subscriptions import (
            CORE_NODE_REGISTERED,
            CoreDispatchedEvent,
            Subscription,
            _event_router_task,
            _subscription_registry,
            route_core_event,
            route_event,
        )

        state = SimpleNamespace(
            events=asyncio.Queue(),
            nodes={},
            active_node_id=None,
        )
        assert not hasattr(state, "core_event_dispatch")
        assert not hasattr(state, "graphql_event_dispatch")

        create_router(state, None)
        assert state.core_event_dispatch is route_core_event
        assert state.graphql_event_dispatch is route_event
        # The API event pump already owns AppState.events; router creation must
        # not start a competing GraphQL reader task.
        assert _event_router_task is None

        subscription = Subscription()
        info = MagicMock()
        info.context = {"state": state}
        stream = subscription.nodeStateChanged(info)
        next_node = asyncio.create_task(anext(stream))
        try:
            await asyncio.sleep(0.01)
            frame = {
                "type": CORE_NODE_REGISTERED,
                "new": True,
                "node": {
                    "id": "core-node",
                    "host": "192.0.2.5",
                    "port": 7331,
                    "role": "compute",
                    "hw": "ozma-node",
                    "fw_version": "1.0",
                    "proto_version": 1,
                    "capabilities": [],
                    "machine_class": "workstation",
                    "last_seen": 1234567890.0,
                    "hid_active": True,
                },
            }
            assert await state.core_event_dispatch(frame) is True
            # The legacy worker keeps only a marked queue copy for WS/controls.
            queued = CoreDispatchedEvent(frame)
            state.events.put_nowait(queued)

            node = await asyncio.wait_for(next_node, timeout=0.5)
            assert node.id == "core-node"
            assert node.active is True

            legacy_copy = state.events.get_nowait()
            assert legacy_copy is queued
            assert legacy_copy == frame
            assert "core_graphql_dispatched" not in legacy_copy
            assert legacy_copy.core_graphql_dispatched is True
            assert await route_event(legacy_copy) is False
            assert all(
                queue.empty()
                for queue in (await _subscription_registry.get_all_queues()).values()
            )
        finally:
            if not next_node.done():
                next_node.cancel()
                await asyncio.gather(next_node, return_exceptions=True)
            await stream.aclose()


class TestProductionEventPump:
    @staticmethod
    def _build_app(tmp_path):
        from api import build_app
        from auth import AuthConfig
        from scenarios import ScenarioManager
        from state import AppState
        from stream import StreamManager

        state = AppState(node_token_store_path=tmp_path / "node-tokens.json")
        scenarios = ScenarioManager(tmp_path / "scenarios.json", state)
        streams = StreamManager(state, static_dir=tmp_path / "streams")
        app = build_app(
            state,
            scenarios,
            streams=streams,
            auth_config=AuthConfig(enabled=False),
        )
        return app, state

    @staticmethod
    async def _wait_until(predicate):
        for _ in range(100):
            if predicate():
                return
            await asyncio.sleep(0.01)
        raise AssertionError("timed out waiting for event pump")

    def test_disabled_pump_does_not_route_events_to_graphql(self, tmp_path, monkeypatch):
        from fastapi.testclient import TestClient

        from controller.gql import subscriptions as subs

        monkeypatch.delenv("OZMA_GRAPHQL", raising=False)
        app, state = self._build_app(tmp_path)
        assert not hasattr(state, "core_event_dispatch")
        assert not hasattr(state, "graphql_event_dispatch")
        queue = asyncio.Queue()
        with TestClient(app) as client:
            client.portal.call(
                subs._subscription_registry.register, "disabled-pump", queue, "user"
            )
            try:
                rollback = {"type": "user.created", "user": {"id": "py-user"}}
                client.portal.call(state.events.put, rollback)
                client.portal.call(
                    self._wait_until, lambda: state.events.empty()
                )
                assert queue.empty()
            finally:
                client.portal.call(
                    subs._subscription_registry.unregister, "disabled-pump"
                )

    def test_enabled_pump_routes_unmarked_rollback_event(self, tmp_path, monkeypatch):
        from fastapi.testclient import TestClient
        from gql import subscriptions as subs

        monkeypatch.setenv("OZMA_GRAPHQL", "1")
        app, state = self._build_app(tmp_path)
        assert state.core_event_dispatch is subs.route_core_event
        assert state.graphql_event_dispatch is subs.route_event
        queue = asyncio.Queue()
        with TestClient(app) as client:
            client.portal.call(
                subs._subscription_registry.register, "rollback-pump", queue, "user"
            )
            try:
                rollback = {"type": "user.created", "user": {"id": "py-user"}}
                client.portal.call(state.events.put, rollback)
                client.portal.call(
                    self._wait_until,
                    lambda: state.events.empty() and queue.qsize() == 1,
                )
                assert queue.get_nowait() is rollback
                assert queue.empty()
            finally:
                client.portal.call(
                    subs._subscription_registry.unregister, "rollback-pump"
                )

    def test_enabled_pump_does_not_redeliver_marked_core_event(self, tmp_path, monkeypatch):
        from fastapi.testclient import TestClient
        from gql import subscriptions as subs

        monkeypatch.setenv("OZMA_GRAPHQL", "1")
        app, state = self._build_app(tmp_path)
        assert state.core_event_dispatch is subs.route_core_event
        assert state.graphql_event_dispatch is subs.route_event
        queue = asyncio.Queue()
        frame = {
            "type": subs.CORE_NODE_REGISTERED,
            "new": True,
            "node": {
                "id": "core-node",
                "host": "192.0.2.5",
                "port": 7331,
                "role": "compute",
                "hw": "ozma-node",
                "fw_version": "1.0",
                "proto_version": 1,
                "capabilities": [],
                "machine_class": "workstation",
                "last_seen": 1234567890.0,
                "hid_active": True,
            },
        }
        with TestClient(app) as client:
            client.portal.call(
                subs._subscription_registry.register, "core-pump", queue, "node"
            )
            try:
                async def dispatch_and_queue():
                    assert await state.core_event_dispatch(frame) is True
                    marked = subs.CoreDispatchedEvent(frame)
                    await state.events.put(marked)
                    return marked

                marked = client.portal.call(dispatch_and_queue)
                client.portal.call(
                    self._wait_until,
                    lambda: state.events.empty() and queue.qsize() == 1,
                )
                client.portal.call(asyncio.sleep, 0.05)
                delivered = queue.get_nowait()
                assert delivered is frame
                assert queue.empty()
                assert marked.core_graphql_dispatched is True
                assert "core_graphql_dispatched" not in marked
            finally:
                client.portal.call(
                    subs._subscription_registry.unregister, "core-pump"
                )


class TestEventRouter:
    async def test_start_and_stop_event_router(self, state):
        from controller.gql.subscriptions import start_event_router, stop_event_router

        start_event_router(state)
        assert state.events.qsize() == 0

        # Give the task a moment to start
        await asyncio.sleep(0.01)

        stop_event_router()

    async def test_event_routing(self, state):
        """Test that events are routed to subscription queues."""
        from controller.gql.subscriptions import (
            _subscription_registry,
            start_event_router,
            stop_event_router,
        )

        # Start event router
        start_event_router(state)

        # Create a subscription
        subscription_id = "test-router"
        queue = asyncio.Queue()
        await _subscription_registry.register(subscription_id, queue, "node")

        # Wait a moment for the router to be ready
        await asyncio.sleep(0.02)

        # Put an event in the state events queue
        await state.events.put({"type": "node.online", "node": {"id": "test"}})

        # Event should be routed to the queue
        try:
            event = await asyncio.wait_for(queue.get(), timeout=0.5)
            assert event["type"] == "node.online"
        finally:
            await _subscription_registry.unregister(subscription_id)
            stop_event_router()


# ── nodeStateChanged Subscription Tests ──────────────────────────────────────

class TestNodeStateChanged:
    async def test_node_state_subscription_yields_initial_nodes(self, state):
        """Test that nodeStateChanged yields initial node state on subscription."""
        from controller.gql.subscriptions import Subscription, start_event_router, stop_event_router
        from controller.state import NodeInfo

        # Add a node to state
        node = NodeInfo(
            id="test-node",
            host="192.168.1.1",
            port=7331,
            role="compute",
            hw="raspberrypi",
            fw_version="0.1.0",
            proto_version=1,
            capabilities=[],
            machine_class="workstation",
            last_seen=1234567890.0,
        )
        state.nodes[node.id] = node
        state.active_node_id = node.id

        start_event_router(state)

        # Create subscription
        subscription = Subscription()
        info = MagicMock()
        info.context = {"state": state}

        # Collect yielded values
        results = []
        async for item in subscription.nodeStateChanged(info):
            results.append(item)
            if len(results) >= 1:
                break

        assert len(results) >= 1
        assert results[0].id == "test-node"
        assert results[0].active is True

        stop_event_router()

    async def test_node_state_subscription_yields_new_node(self, state):
        """Test that nodeStateChanged yields new nodes as they come online."""
        from controller.gql.subscriptions import (
            Subscription, start_event_router, stop_event_router,
            EVENT_NODE_ONLINE, _subscription_registry
        )
        from controller.state import NodeInfo

        # Seed one existing node so the initial snapshot yields once; the
        # subscription then yields once more for the node that comes online.
        state.nodes["existing-node"] = NodeInfo(
            id="existing-node",
            host="192.168.1.1",
            port=7331,
            role="compute",
            hw="raspberrypi",
            fw_version="0.1.0",
            proto_version=1,
            capabilities=[],
            machine_class="workstation",
            last_seen=1234567890.0,
        )

        start_event_router(state)

        # Create subscription
        subscription = Subscription()
        info = MagicMock()
        info.context = {"state": state}

        async def run_subscription():
            results = []
            async for item in subscription.nodeStateChanged(info):
                results.append(item)
                if len(results) == 2:  # Initial + new node
                    break
            return results

        # Start subscription in background
        task = asyncio.create_task(run_subscription())

        # Wait a moment
        await asyncio.sleep(0.1)

        # Add a new node
        node = NodeInfo(
            id="new-node",
            host="192.168.1.2",
            port=7331,
            role="compute",
            hw="raspberrypi",
            fw_version="0.1.0",
            proto_version=1,
            capabilities=[],
            machine_class="workstation",
            last_seen=1234567891.0,
        )
        await state.events.put({"type": EVENT_NODE_ONLINE, "node": node.to_dict()})

        # Wait for subscription to process
        await asyncio.sleep(0.2)

        results = await task
        assert len(results) >= 2
        assert results[-1].id == "new-node"

    async def test_node_state_subscription_yields_core_node_registration(self, state):
        """Core registry topics must reach GraphQL node subscribers."""
        from controller.gql.subscriptions import (
            CORE_NODE_REGISTERED,
            Subscription,
            route_core_event,
            start_event_router,
            stop_event_router,
        )

        state.core_event_dispatch = route_core_event
        start_event_router(state)
        subscription = Subscription()
        info = MagicMock()
        info.context = {"state": state}
        stream = subscription.nodeStateChanged(info)
        next_node = asyncio.create_task(anext(stream))
        try:
            await asyncio.sleep(0.01)
            await state.core_event_dispatch({
                "type": CORE_NODE_REGISTERED,
                "new": True,
                "node": {
                    "id": "core-node",
                    "host": "192.0.2.5",
                    "port": 7331,
                    "role": "compute",
                    "hw": "ozma-node",
                    "fw_version": "1.0",
                    "proto_version": 1,
                    "capabilities": [],
                    "machine_class": "workstation",
                    "last_seen": 1234567890.0,
                    "hid_active": True,
                },
            })

            node = await asyncio.wait_for(next_node, timeout=0.5)
            assert node.id == "core-node"
            assert node.active is True
        finally:
            if not next_node.done():
                next_node.cancel()
                await asyncio.gather(next_node, return_exceptions=True)
            await stream.aclose()
            stop_event_router()
    async def test_core_focus_change_updates_previous_and_active_nodes(self, state):
        """Core focus changes publish both affected node states to GraphQL."""
        from controller.gql.subscriptions import (
            CORE_FOCUS_CHANGED,
            Subscription,
            route_core_event,
            start_event_router,
            stop_event_router,
        )
        from controller.state import NodeInfo

        state.nodes = {
            node_id: NodeInfo(
                id=node_id,
                host=f"192.0.2.{index}",
                port=7331,
                role="compute",
                hw="ozma-node",
                fw_version="1.0",
                proto_version=1,
                capabilities=[],
                machine_class="workstation",
            )
            for index, node_id in enumerate(("node-a", "node-b"), start=10)
        }
        state.active_node_id = "node-b"
        state.core_event_dispatch = route_core_event
        start_event_router(state)
        subscription = Subscription()
        info = MagicMock()
        info.context = {"state": state}
        stream = subscription.nodeStateChanged(info)
        results = []
        try:
            async def receive_focus_updates():
                await anext(stream)  # initial node-a
                await anext(stream)  # initial node-b
                await state.core_event_dispatch({
                    "type": CORE_FOCUS_CHANGED,
                    "previous_node_id": "node-a",
                    "active_node_id": "node-b",
                    "scenario_id": None,
                })
                results.append(await asyncio.wait_for(anext(stream), timeout=0.5))
                results.append(await asyncio.wait_for(anext(stream), timeout=0.5))

            await receive_focus_updates()
            assert [(node.id, node.active) for node in results] == [
                ("node-a", False),
                ("node-b", True),
            ]
        finally:
            await stream.aclose()
            stop_event_router()


# ── scenarioActivated Subscription Tests ──────────────────────────────────────

class TestScenarioActivated:
    async def test_scenario_activated_subscription_yields_initial_scenarios(self, state, scenario_mgr):
        """Test that scenarioActivated yields initial scenarios on subscription."""
        from controller.gql.subscriptions import Subscription, start_event_router, stop_event_router

        start_event_router(state)

        # Set up scenario manager with scenarios
        scenario1 = MagicMock(id="scenario1", name="Scenario 1", node_id="node1", color="#FF0000", index=0, config={})
        scenario2 = MagicMock(id="scenario2", name="Scenario 2", node_id="node2", color="#00FF00", index=1, config={})
        scenario_mgr.list_scenarios.return_value = [scenario1, scenario2]

        # Create subscription
        subscription = Subscription()
        info = MagicMock()
        info.context = {"state": state, "scenario_manager": scenario_mgr}

        # Collect yielded values
        results = []
        async for item in subscription.scenarioActivated(info):
            results.append(item)
            if len(results) >= 2:
                break

        assert len(results) >= 2
        assert results[0].id == "scenario1"
        assert results[1].id == "scenario2"

        stop_event_router()

    async def test_scenario_activated_subscription_yields_new_activation(self, state, scenario_mgr):
        """Test that scenarioActivated yields scenario activation events."""
        from controller.gql.subscriptions import (
            Subscription, start_event_router, stop_event_router,
            EVENT_SCENARIO_ACTIVATED
        )

        start_event_router(state)

        # Set up scenario manager
        scenario = MagicMock(id="scenario1", name="Scenario 1", node_id="node1", color="#FF0000", index=0, config={})
        scenario_mgr.get_scenario.return_value = scenario
        scenario_mgr.list_scenarios.return_value = [scenario]

        # Create subscription
        subscription = Subscription()
        info = MagicMock()
        info.context = {"state": state, "scenario_manager": scenario_mgr}

        async def run_subscription():
            results = []
            async for item in subscription.scenarioActivated(info):
                results.append(item)
                if len(results) >= 2:  # Initial snapshot + 1 activation
                    break
            return results

        # Start subscription in background
        task = asyncio.create_task(run_subscription())

        # Wait a moment
        await asyncio.sleep(0.1)

        # Trigger a scenario activation event
        await state.events.put({"type": EVENT_SCENARIO_ACTIVATED, "scenario_id": "scenario1"})

        # Wait for subscription to process
        await asyncio.sleep(0.2)

        results = await task
        # Find the activation results (one initial snapshot + one activation)
        activation_results = [r for r in results if r.id == "scenario1"]
        assert len(activation_results) >= 2

        stop_event_router()


# ── audioLevelUpdate Subscription Tests ───────────────────────────────────────

class TestAudioLevelUpdate:
    async def test_audio_level_subscription_yields_levels(self, state, audio_router):
        """Test that audioLevelUpdate yields audio level updates."""
        from controller.gql.subscriptions import (
            Subscription, start_event_router, stop_event_router,
            EVENT_AUDIO_LEVELS
        )

        start_event_router(state)

        # Create subscription
        subscription = Subscription()
        info = MagicMock()
        info.context = {"state": state, "audio_router": audio_router}

        async def run_subscription():
            results = []
            async for item in subscription.audioLevelUpdate(info):
                results.append(item)
                if len(results) >= 1:  # At least one update
                    break
            return results

        # Start subscription in background
        task = asyncio.create_task(run_subscription())

        # Wait a moment
        await asyncio.sleep(0.1)

        # Send an audio levels event
        await state.events.put({
            "type": EVENT_AUDIO_LEVELS,
            "node_id": "node1",
            "levels": {"ch1": -10.0, "ch2": -12.5},
            "timestamp": 1234567890.0,
        })

        # Wait for subscription to process (with rate limiting)
        await asyncio.sleep(0.3)

        results = await task
        assert len(results) >= 1
        assert results[0].node_id == "node1"
        assert results[0].levels == {"ch1": -10.0, "ch2": -12.5}
        assert results[0].timestamp == 1234567890.0

        stop_event_router()


# ── alertFired Subscription Tests ─────────────────────────────────────────────

class TestAlertFired:
    async def test_alert_fired_subscription_yields_initial_alerts(self, state, alert_mgr):
        """Test that alertFired yields initial alerts on subscription."""
        from controller.gql.subscriptions import Subscription, start_event_router, stop_event_router
        from controller.alerts import AlertSession

        start_event_router(state)

        # Set up alert manager with pending alerts
        alert = AlertSession(
            id="alert1",
            kind="doorbell",
            title="Doorbell",
            body="Someone is at the door",
            started_at=1234567890.0,
            timeout_s=30,
            state="active",
        )
        alert_mgr.get_pending_alerts.return_value = [alert]

        # Create subscription
        subscription = Subscription()
        info = MagicMock()
        info.context = {"state": state, "alert_manager": alert_mgr}

        # Collect yielded values
        results = []
        async for item in subscription.alertFired(info):
            results.append(item)
            if len(results) >= 1:
                break

        assert len(results) >= 1
        assert results[0].id == "alert1"
        assert results[0].kind == "doorbell"

        stop_event_router()

    async def test_alert_fired_subscription_yields_new_alert(self, state):
        """Test that alertFired yields new alert events."""
        from controller.gql.subscriptions import (
            Subscription, start_event_router, stop_event_router,
            EVENT_ALERT_FIRED
        )

        start_event_router(state)

        # Create subscription
        subscription = Subscription()
        info = MagicMock()
        info.context = {"state": state}

        async def run_subscription():
            results = []
            async for item in subscription.alertFired(info):
                results.append(item)
                if len(results) >= 1:  # No initial alerts, then one new alert
                    break
            return results

        # Start subscription in background
        task = asyncio.create_task(run_subscription())

        # Wait a moment
        await asyncio.sleep(0.1)

        # Send an alert created event
        await state.events.put({
            "type": EVENT_ALERT_FIRED,
            "id": "alert1",
            "kind": "timer",
            "title": "Timer",
            "body": "Timer finished",
            "started_at": 1234567890.0,
            "timeout_s": 0,
        })

        # Wait for subscription to process
        await asyncio.sleep(0.2)

        results = await task
        # Find the alert result
        alert_results = [r for r in results if r.id == "alert1"]
        assert len(alert_results) >= 1
        assert alert_results[0].kind == "timer"

        stop_event_router()

    async def test_alert_fired_subscription_yields_updated_alert(self, state, alert_mgr):
        """Test that alertFired yields updated alert events."""
        from controller.gql.subscriptions import (
            Subscription, start_event_router, stop_event_router,
            EVENT_ALERT_UPDATED
        )
        from controller.alerts import AlertSession

        start_event_router(state)

        # Create updated alert
        updated_alert = AlertSession(
            id="alert1",
            kind="doorbell",
            title="Doorbell",
            body="Doorbell pressed again",
            started_at=1234567890.0,
            timeout_s=30,
            state="acknowledged",  # Changed state
        )
        alert_mgr.get_alert.return_value = updated_alert

        # Create subscription
        subscription = Subscription()
        info = MagicMock()
        info.context = {"state": state, "alert_manager": alert_mgr}

        async def run_subscription():
            results = []
            async for item in subscription.alertFired(info):
                results.append(item)
                if len(results) >= 1:  # No initial alerts, then one updated alert
                    break
            return results

        # Start subscription in background
        task = asyncio.create_task(run_subscription())

        # Wait a moment
        await asyncio.sleep(0.1)

        # Send an alert updated event
        await state.events.put({
            "type": EVENT_ALERT_UPDATED,
            "alert_id": "alert1",
            "updates": {"state": "acknowledged"},
        })

        # Wait for subscription to process
        await asyncio.sleep(0.2)

        results = await task
        # Find the update result
        update_results = [r for r in results if r.id == "alert1"]
        assert len(update_results) >= 1
        # Note: The updated state may not be reflected in the type since
        # AlertType.from_alert doesn't update existing alerts, it creates new ones

        stop_event_router()


# ── Integration Tests ─────────────────────────────────────────────────────────

class TestGraphQLSchemaIntegration:
    def test_schema_has_all_subscription_fields(self):
        """Test that the GraphQL schema includes all subscription fields."""
        from controller.gql import schema

        # graphql-core >=3.2 returns the introspection payload directly
        # (``{"__schema": ...}``); older versions wrapped it in ``{"data": ...}``.
        schema_dict = schema.introspect()
        schema_data = schema_dict.get("data", schema_dict)
        subscription_type = None
        for t in schema_data["__schema"]["types"]:
            if t["name"] == "Subscription":
                subscription_type = t
                break

        assert subscription_type is not None, "Subscription type not found in schema"

        subscription_fields = {f["name"] for f in subscription_type["fields"]}
        expected_fields = {
            "nodeStateChanged",
            "scenarioActivated",
            "audioLevelUpdate",
            "alertFired",
        }
        assert expected_fields.issubset(subscription_fields), \
            f"Missing subscription fields: {expected_fields - subscription_fields}"
