#!/usr/bin/env python3
"""
Unit tests for the control surface abstraction — ControlManager,
action routing, scenario cycling, @active resolution, feedback.

Uses mock ScenarioManager and AudioRouter.
"""

import asyncio
import json
import sys
import unittest
from unittest.mock import AsyncMock, MagicMock, patch

sys.path.insert(0, "controller")

from controls import (
    ControlManager, ControlSurface, Control, ControlBinding, DisplayControl,
    _normalized_route_gain_millidb,
)


# ── Mock services ────────────────────────────────────────────────────────────

class MockScenario:
    def __init__(self, sid, name, node_id=None, color="#888"):
        self.id = sid
        self.name = name
        self.node_id = node_id
        self.color = color

    def to_dict(self):
        return {"id": self.id, "name": self.name, "node_id": self.node_id, "color": self.color}


class MockScenarioManager:
    def __init__(self):
        self._scenarios = {
            "s1": MockScenario("s1", "Scenario 1", "node1"),
            "s2": MockScenario("s2", "Scenario 2", "node2"),
            "s3": MockScenario("s3", "Scenario 3"),
        }
        self._active_id = "s1"
        self.activate = AsyncMock()

    @property
    def active_id(self):
        return self._active_id

    def get(self, sid):
        return self._scenarios.get(sid)

    def list(self):
        return [s.to_dict() for s in self._scenarios.values()]


class MockNodeInfo:
    def __init__(self, nid, audio_sink=None):
        self.id = nid
        self.audio_sink = audio_sink


class MockAppState:
    def __init__(self):
        self.nodes = {
            "node1": MockNodeInfo("node1", audio_sink="ozma-vm1"),
            "node2": MockNodeInfo("node2", audio_sink="ozma-vm2"),
        }
        self.active_node_id = "node1"

    def get_active_node(self):
        return self.nodes.get(self.active_node_id)


class MockPWNode:
    def __init__(self, volume=0.5, mute=False):
        self.volume = volume
        self.mute = mute


class MockWatcher:
    def __init__(self):
        self._nodes = {"ozma-vm1": MockPWNode(0.5, False)}

    def find_node(self, name):
        return self._nodes.get(name)


class MockAudioRouter:
    def __init__(self):
        self.set_volume = AsyncMock(return_value=True)
        self.set_mute = AsyncMock(return_value=True)
        self.watcher = MockWatcher()


class TestControlManager(unittest.TestCase):
    def test_saved_route_gain_normalization(self):
        self.assertEqual(_normalized_route_gain_millidb(0), -60000)
        self.assertEqual(_normalized_route_gain_millidb(0.5), -24000)
        self.assertEqual(_normalized_route_gain_millidb(1), 12000)
        for value in (-0.01, 1.01, True, float("nan"), "0.5"):
            with self.assertRaises(ValueError):
                _normalized_route_gain_millidb(value)

    def test_saved_route_control_uses_explicit_route_id_and_partial_post(self):
        node = self.state.nodes["node1"]
        node.host = "127.0.0.1"
        node.api_port = 1234
        response = MagicMock()
        response.__enter__.return_value = response
        response.read.return_value = b'{"ok":true,"experimental":true,"applies_routes":false}'
        response.code = 200
        with patch("controls.node_api_headers_for_state", return_value={"Authorization": "Bearer token"}), \
             patch("urllib.request.urlopen", return_value=response) as urlopen:
            result = self._run(self.mgr._proxy_saved_route_control(
                "node1", "route /one", "audio.route.gain", 0.5
            ))
        self.assertTrue(result["ok"])
        request = urlopen.call_args.args[0]
        self.assertEqual(request.full_url, "http://127.0.0.1:1234/audio/routing-intent/route%20%2Fone/controls")
        self.assertEqual(json.loads(request.data), {"gain_millidb": -24000})

    def test_saved_route_output_control_uses_stable_destination_plumb_id(self):
        node = self.state.nodes["node1"]
        node.host = "127.0.0.1"
        node.api_port = 1234
        response = MagicMock()
        response.__enter__.return_value = response
        response.read.return_value = b'{"ok":true,"experimental":true,"applies_routes":false}'
        response.code = 200
        with patch("controls.node_api_headers_for_state", return_value={}), \
             patch("urllib.request.urlopen", return_value=response) as urlopen:
            result = self._run(self.mgr._execute_action(
                "audio.route.output",
                "node1",
                None,
                selector="route-1",
                destination_id="output-plumb-1",
            ))
        self.assertTrue(result["ok"])
        self.assertTrue(result["saved_only"])
        self.assertFalse(result["applies_routes"])
        request = urlopen.call_args.args[0]
        self.assertEqual(
            json.loads(request.data), {"destination_id": "output-plumb-1"}
        )

    def test_physical_control_binding_invokes_saved_route_output(self):
        surface = ControlSurface("streamdeck")
        surface.controls["route_output"] = Control(
            name="route_output",
            surface_id="streamdeck",
            binding=ControlBinding(
                action="audio.route.output",
                target="node1",
                selector="route-1",
                destination_id="output-plumb-1",
            ),
        )
        self.mgr.register_surface(surface)
        with patch.object(
            self.mgr,
            "_proxy_saved_route_control",
            new=AsyncMock(return_value={"ok": True, "saved_only": True}),
        ) as proxy:
            self._run(self.mgr.on_control_changed("streamdeck", "route_output", True))

        proxy.assert_awaited_once_with(
            "node1",
            "route-1",
            "audio.route.output",
            True,
            destination_id="output-plumb-1",
        )
        serialized = surface.to_dict()["controls"]["route_output"]["destination_id"]
        self.assertEqual(serialized, "output-plumb-1")

    def test_control_binding_rejects_invalid_destination_id(self):
        with self.assertRaises(ValueError):
            ControlBinding(action="audio.route.output", destination_id="bad\noutput")

    def test_saved_route_channel_map_posts_static_bounded_map(self):
        node = self.state.nodes["node1"]
        node.host = "127.0.0.1"
        node.api_port = 1234
        response = MagicMock()
        response.__enter__.return_value = response
        response.read.return_value = b'{"ok":true,"experimental":true,"applies_routes":false}'
        response.code = 200
        with patch("controls.node_api_headers_for_state", return_value={}), \
             patch("urllib.request.urlopen", return_value=response) as urlopen:
            result = self._run(self.mgr._execute_action(
                "audio.route.channel_map",
                "node1",
                None,
                selector="route-1",
                channel_map=[1, 0],
            ))
        self.assertTrue(result["ok"])
        self.assertTrue(result["saved_only"])
        self.assertFalse(result["applies_routes"])
        self.assertEqual(json.loads(urlopen.call_args.args[0].data), {"channel_map": [1, 0]})

    def test_physical_control_binding_invokes_saved_route_channel_map(self):
        surface = ControlSurface("streamdeck")
        surface.controls["route_map"] = Control(
            name="route_map",
            surface_id="streamdeck",
            binding=ControlBinding(
                action="audio.route.channel_map",
                target="node1",
                selector="route-1",
                channel_map=[1, 0],
            ),
        )
        self.mgr.register_surface(surface)
        with patch.object(
            self.mgr,
            "_proxy_saved_route_control",
            new=AsyncMock(return_value={"ok": True, "saved_only": True}),
        ) as proxy:
            self._run(self.mgr.on_control_changed("streamdeck", "route_map", True))
        proxy.assert_awaited_once_with(
            "node1",
            "route-1",
            "audio.route.channel_map",
            True,
            channel_map=[1, 0],
        )
        self.assertEqual(surface.to_dict()["controls"]["route_map"]["channel_map"], [1, 0])

    def test_control_binding_rejects_invalid_channel_map(self):
        for invalid_map in ([], [True], [-1], [8], [0] * 9):
            with self.subTest(invalid_map=invalid_map), self.assertRaises(ValueError):
                ControlBinding(
                    action="audio.route.channel_map", channel_map=invalid_map
                )
        with self.assertRaises(ValueError):
            ControlBinding(action="audio.route.channel_map")

    def test_saved_route_toggle_rejects_stale_route_without_post(self):
        node = self.state.nodes["node1"]
        node.host = "127.0.0.1"
        node.api_port = 1234
        response = MagicMock()
        response.__enter__.return_value = response
        response.read.return_value = b'{"ok":true,"document":{"routes":[]}}'
        response.code = 200
        with patch("controls.node_api_headers_for_state", return_value={}), \
             patch("urllib.request.urlopen", return_value=response) as urlopen:
            result = self._run(self.mgr._proxy_saved_route_control(
                "node1", "stale-route", "audio.route.toggle_mute", None
            ))
        self.assertFalse(result["ok"])
        self.assertEqual(result["status_code"], 409)
        urlopen.assert_called_once()

    def test_saved_route_enable_is_a_partial_unapplied_intent_action(self):
        node = self.state.nodes["node1"]
        node.host = "127.0.0.1"
        node.api_port = 1234
        response = MagicMock()
        response.__enter__.return_value = response
        response.read.return_value = b'{"ok":true,"enabled":false,"applies_routes":false}'
        response.code = 200
        with patch("controls.node_api_headers_for_state", return_value={}), \
             patch("urllib.request.urlopen", return_value=response) as urlopen:
            result = self._run(self.mgr._execute_action(
                "audio.route.disable", "node1", None, selector="route-1"
            ))
        self.assertTrue(result["ok"])
        self.assertFalse(result["applies_routes"])
        request = urlopen.call_args.args[0]
        self.assertEqual(request.full_url, "http://127.0.0.1:1234/audio/routing-intent/route-1/controls")
        self.assertEqual(json.loads(request.data), {"enabled": False})

    def test_mix_bus_master_gain_uses_stable_id_and_saved_only_proxy(self):
        node = self.state.nodes["node1"]
        node.host = "127.0.0.1"
        node.api_port = 1234
        response = MagicMock()
        response.__enter__.return_value = response
        response.read.return_value = b'{"ok":true,"saved_only":true,"applies_routes":false}'
        response.code = 200
        with patch("controls.node_api_headers_for_state", return_value={}), \
             patch("urllib.request.urlopen", return_value=response) as urlopen:
            result = self._run(self.mgr._execute_action(
                "audio.mix_bus.master_gain", "node1", 0.5, selector="bus-1"
            ))
        self.assertTrue(result["ok"])
        self.assertTrue(result["saved_only"])
        self.assertFalse(result["applies_routes"])
        request = urlopen.call_args.args[0]
        self.assertEqual(request.full_url, "http://127.0.0.1:1234/audio/routing-intent/mix-buses/bus-1/controls")
        self.assertEqual(json.loads(request.data), {"master_gain_millidb": -24000})

    def test_mix_bus_control_rejects_implicit_or_non_boolean_mute(self):
        result = self._run(self.mgr._proxy_saved_mix_bus_control(
            "node1", None, "audio.mix_bus.mute", True
        ))
        self.assertFalse(result["ok"])
        self.assertEqual(result["status_code"], 422)
        result = self._run(self.mgr._proxy_saved_mix_bus_control(
            "node1", "bus-1", "audio.mix_bus.mute", 1
        ))
        self.assertFalse(result["ok"])
        self.assertEqual(result["status_code"], 422)

    def test_media_widget_command_reports_target_acceptance(self):
        node = self.state.nodes["node1"]
        node.host = "127.0.0.1"
        node.api_port = 1234

        def response(body):
            item = MagicMock()
            item.__enter__.return_value = item
            item.read.return_value = json.dumps(body).encode()
            item.code = 200
            return item

        with patch("controls.node_api_headers_for_state", return_value={}), \
             patch("urllib.request.urlopen", side_effect=[
                 response({"ok": True, "sessions": [
                     {"id": "ephemeral-session", "application_id": "player.test", "is_current": True}
                 ]}),
                 response({"ok": True, "result": {"accepted": True}}),
             ]) as urlopen:
            result = self._run(self.mgr._execute_action(
                "media.play", "node1", "app:player.test"
            ))

        self.assertTrue(result["ok"])
        self.assertTrue(result["result"]["result"]["accepted"])
        command_request = urlopen.call_args_list[1].args[0]
        self.assertEqual(command_request.full_url, "http://127.0.0.1:1234/audio/media/command")
        self.assertEqual(json.loads(command_request.data), {
            "session_id": "ephemeral-session", "action": "play"
        })

    def test_media_control_surface_uses_explicit_session_binding(self):
        surface = ControlSurface("media-buttons")
        surface.controls["play"] = Control(
            name="play",
            surface_id="media-buttons",
            binding=ControlBinding(
                action="media.play",
                target="node1",
                session="app:player.test",
            ),
        )
        self.mgr.register_surface(surface)
        with patch.object(
            self.mgr,
            "_proxy_media_command",
            new=AsyncMock(return_value={"ok": True}),
        ) as proxy:
            self._run(self.mgr.on_control_changed("media-buttons", "play", True))
        proxy.assert_awaited_once_with("node1", "app:player.test", "play")

    def test_media_widget_command_reports_unsupported_session(self):
        node = self.state.nodes["node1"]
        node.host = "127.0.0.1"
        node.api_port = 1234
        response = MagicMock()
        response.__enter__.return_value = response
        response.read.return_value = b'{"ok":false,"code":"audio-media-command-unsupported"}'
        response.code = 501
        with patch("controls.node_api_headers_for_state", return_value={}), \
             patch("urllib.request.urlopen", return_value=response):
            result = self._run(self.mgr._execute_action(
                "media.next", "node1", "session-1"
            ))

        self.assertFalse(result["ok"])
        self.assertEqual(result["status_code"], 501)
        self.assertEqual(result["code"], "audio-media-command-unsupported")

    def test_media_seek_reports_acceptance_and_target_position(self):
        node = self.state.nodes["node1"]
        node.host = "127.0.0.1"
        node.api_port = 1234

        def response(body, status=200):
            item = MagicMock()
            item.__enter__.return_value = item
            item.read.return_value = json.dumps(body).encode()
            item.code = status
            return item

        with patch("controls.node_api_headers_for_state", return_value={}), \
             patch("urllib.request.urlopen", side_effect=[
                 response({"ok": True, "sessions": [{
                     "id": "session-1", "application_id": "player.test",
                     "capabilities": {"seek": True},
                     "timeline": {"min_seek_ms": 1000, "max_seek_ms": 11000},
                 }]}),
                 response({"ok": True, "result": {
                     "accepted": True, "requested_position_ms": 8500,
                 }}),
             ]) as urlopen:
            result = self._run(self.mgr._execute_action(
                "media.seek", "node1", 0.75, session="app:player.test"
            ))

        self.assertTrue(result["ok"])
        self.assertEqual(result["outcome"], "accepted")
        self.assertEqual(result["result"]["result"]["requested_position_ms"], 8500)
        request = urlopen.call_args_list[1].args[0]
        self.assertEqual(request.full_url, "http://127.0.0.1:1234/audio/media/seek")
        self.assertEqual(json.loads(request.data), {
            "session_id": "session-1", "requested_position_ms": 8500,
        })

    def test_media_seek_reports_unsupported_and_missing_session(self):
        node = self.state.nodes["node1"]
        node.host = "127.0.0.1"
        node.api_port = 1234

        def response(body, status=200):
            item = MagicMock()
            item.__enter__.return_value = item
            item.read.return_value = json.dumps(body).encode()
            item.code = status
            return item

        with patch("controls.node_api_headers_for_state", return_value={}), \
             patch("urllib.request.urlopen", side_effect=[
                 response({"ok": True, "sessions": [{"id": "session-1", "capabilities": {"seek": False}}]}),
             ]):
            result = self._run(self.mgr._execute_action(
                "media.seek", "node1", 0.5, session="session-1"
            ))
        self.assertEqual(result["outcome"], "unsupported")
        self.assertEqual(result["status_code"], 501)

        with patch("controls.node_api_headers_for_state", return_value={}), \
             patch("urllib.request.urlopen", return_value=response({"ok": True, "sessions": []})):
            result = self._run(self.mgr._execute_action(
                "media.seek", "node1", 0.5, session="app:missing.player"
            ))
        self.assertEqual(result["outcome"], "lookup_failure")
        self.assertEqual(result["status_code"], 404)

    def test_media_seek_reports_rejection(self):
        node = self.state.nodes["node1"]
        node.host = "127.0.0.1"
        node.api_port = 1234

        def response(body, status=200):
            item = MagicMock()
            item.__enter__.return_value = item
            item.read.return_value = json.dumps(body).encode()
            item.code = status
            return item

        with patch("controls.node_api_headers_for_state", return_value={}), \
             patch("urllib.request.urlopen", side_effect=[
                 response({"ok": True, "sessions": [{
                     "id": "session-1", "capabilities": {"seek": True},
                     "timeline": {"min_seek_ms": 0, "max_seek_ms": 1000},
                 }]}),
                 response({"ok": False, "code": "audio-media-seek-rejected"}, 502),
             ]):
            result = self._run(self.mgr._execute_action(
                "media.seek", "node1", 0.5, session="session-1"
            ))
        self.assertEqual(result["outcome"], "rejected")
        self.assertEqual(result["status_code"], 502)


    def setUp(self):
        self.state = MockAppState()
        self.scenarios = MockScenarioManager()
        self.audio = MockAudioRouter()
        self.mgr = ControlManager(self.state, self.scenarios, self.audio)

    def _run(self, coro):
        return asyncio.run(coro)

    # ── Surface registration ─────────────────────────────────────────────────

    def test_register_surface(self):
        surface = ControlSurface("test")
        self.mgr.register_surface(surface)
        self.assertIn("test", self.mgr._surfaces)

    def test_list_surfaces(self):
        s1 = ControlSurface("s1")
        s2 = ControlSurface("s2")
        self.mgr.register_surface(s1)
        self.mgr.register_surface(s2)
        result = self.mgr.list_surfaces()
        self.assertEqual(len(result), 2)

    # ── scenario.next action ─────────────────────────────────────────────────

    def test_scenario_next(self):
        surface = ControlSurface("hotkeys")
        surface.controls["next"] = Control(
            name="next", surface_id="hotkeys",
            binding=ControlBinding(action="scenario.next", value=1),
        )
        self.mgr.register_surface(surface)

        self._run(self.mgr.on_control_changed("hotkeys", "next", True))
        self.scenarios.activate.assert_called_once()
        # Should cycle from s1 to s2
        call_arg = self.scenarios.activate.call_args[0][0]
        self.assertEqual(call_arg, "s2")

    def test_scenario_prev(self):
        surface = ControlSurface("hotkeys")
        surface.controls["prev"] = Control(
            name="prev", surface_id="hotkeys",
            binding=ControlBinding(action="scenario.next", value=-1),
        )
        self.mgr.register_surface(surface)

        self._run(self.mgr.on_control_changed("hotkeys", "prev", True))
        self.scenarios.activate.assert_called_once()
        # s1 - 1 wraps to s3
        call_arg = self.scenarios.activate.call_args[0][0]
        self.assertEqual(call_arg, "s3")

    # ── scenario.activate action ─────────────────────────────────────────────

    def test_scenario_activate(self):
        surface = ControlSurface("test")
        surface.controls["btn"] = Control(
            name="btn", surface_id="test",
            binding=ControlBinding(action="scenario.activate", value="s2"),
        )
        self.mgr.register_surface(surface)

        self._run(self.mgr.on_control_changed("test", "btn", True))
        self.scenarios.activate.assert_called_once_with("s2")

    # ── audio.volume action ──────────────────────────────────────────────────

    def test_volume_with_active_target(self):
        surface = ControlSurface("test")
        surface.controls["fader"] = Control(
            name="fader", surface_id="test",
            binding=ControlBinding(action="audio.volume", target="@active"),
        )
        self.mgr.register_surface(surface)

        self._run(self.mgr.on_control_changed("test", "fader", 0.8))
        self.audio.set_volume.assert_called_once_with("ozma-vm1", 0.8)

    def test_volume_with_explicit_target(self):
        surface = ControlSurface("test")
        surface.controls["fader"] = Control(
            name="fader", surface_id="test",
            binding=ControlBinding(action="audio.volume", target="ozma-vm2"),
        )
        self.mgr.register_surface(surface)

        self._run(self.mgr.on_control_changed("test", "fader", 0.6))
        self.audio.set_volume.assert_called_once_with("ozma-vm2", 0.6)

    # ── audio.mute action (toggle) ───────────────────────────────────────────

    def test_mute_toggle(self):
        surface = ControlSurface("test")
        surface.controls["mute"] = Control(
            name="mute", surface_id="test",
            binding=ControlBinding(action="audio.mute", target="@active"),
        )
        self.mgr.register_surface(surface)

        # PW node has mute=False, toggle should set True
        self._run(self.mgr.on_control_changed("test", "mute", True))
        self.audio.set_mute.assert_called_once_with("ozma-vm1", True)

    # ── audio.volume_step action ─────────────────────────────────────────────

    def test_volume_step(self):
        surface = ControlSurface("test")
        surface.controls["up"] = Control(
            name="up", surface_id="test",
            binding=ControlBinding(action="audio.volume_step", target="@active", value=0.05),
        )
        self.mgr.register_surface(surface)

        self._run(self.mgr.on_control_changed("test", "up", True))
        # Should set volume to 0.5 + 0.05 = 0.55
        self.audio.set_volume.assert_called_once()
        actual_vol = self.audio.set_volume.call_args[0][1]
        self.assertAlmostEqual(actual_vol, 0.55)

    # ── @active resolution ───────────────────────────────────────────────────

    def test_active_resolves_to_audio_sink(self):
        result = self.mgr._resolve_target("@active")
        self.assertEqual(result, "ozma-vm1")

    def test_active_returns_none_when_no_active(self):
        self.state.active_node_id = None
        result = self.mgr._resolve_target("@active")
        self.assertIsNone(result)

    def test_explicit_target_passthrough(self):
        result = self.mgr._resolve_target("some-node")
        self.assertEqual(result, "some-node")

    # ── Value transforms ─────────────────────────────────────────────────────

    def test_to_target_transform(self):
        surface = ControlSurface("test")
        surface.controls["fader"] = Control(
            name="fader", surface_id="test",
            binding=ControlBinding(
                action="audio.volume", target="ozma-vm1",
                to_target=lambda v: v / 127.0,
            ),
        )
        self.mgr.register_surface(surface)

        self._run(self.mgr.on_control_changed("test", "fader", 127))
        self.audio.set_volume.assert_called_once_with("ozma-vm1", 1.0)

    # ── No binding → no action ───────────────────────────────────────────────

    def test_no_binding_ignored(self):
        surface = ControlSurface("test")
        surface.controls["btn"] = Control(name="btn", surface_id="test")
        self.mgr.register_surface(surface)

        # Should not raise
        self._run(self.mgr.on_control_changed("test", "btn", True))

    # ── Unknown surface ignored ──────────────────────────────────────────────

    def test_unknown_surface_ignored(self):
        self._run(self.mgr.on_control_changed("nonexistent", "btn", True))

    # ── Display updates ──────────────────────────────────────────────────────

    def test_update_active_displays(self):
        surface = ControlSurface("test")
        updated = []
        display = DisplayControl(
            name="lcd", surface_id="test",
            binding="@active.name",
        )
        display.on_update = lambda text, color: updated.append((text, color))
        surface.displays["lcd"] = display
        self.mgr.register_surface(surface)

        self._run(self.mgr._update_active_displays())
        self.assertEqual(len(updated), 1)
        self.assertEqual(updated[0][0], "Scenario 1")

    # ── Feedback on scenario change ──────────────────────────────────────────

    def test_scenario_feedback_to_buttons(self):
        surface = ControlSurface("test")
        feedback_values = []
        ctrl = Control(
            name="btn_s1", surface_id="test",
            binding=ControlBinding(action="scenario.activate", target="s1"),
        )
        ctrl.on_feedback = lambda v: feedback_values.append(v)
        surface.controls["btn_s1"] = ctrl
        self.mgr.register_surface(surface)

        self._run(self.mgr.on_scenario_changed("s1"))
        self.assertEqual(feedback_values, [True])


if __name__ == "__main__":
    unittest.main()
