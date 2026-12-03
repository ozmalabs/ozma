# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Typed response models for the mobile-facing controller endpoints.

Each test asserts the modelled route returns every key the handler produces
(no field loss) and keeps its status-code behaviour.
"""
import importlib.util
import json
import sys
from pathlib import Path
from types import SimpleNamespace

import pytest

sys.path.insert(0, str(Path(__file__).parent.parent.parent.parent / "controller"))
pytestmark = pytest.mark.unit

ROOT = Path(__file__).parent.parent.parent.parent


def _build_app(
    tmp_path,
    *,
    keypair=None,
    auth_config=None,
    user_manager=None,
    notifier=None,
    camera_mgr=None,
    mobile_cam=None,
):
    from api import build_app
    from scenarios import ScenarioManager
    from state import AppState

    state = AppState(node_token_store_path=tmp_path / "node-tokens.json")
    scenarios = ScenarioManager(tmp_path / "scenarios.json", state)
    mesh_ca = SimpleNamespace(controller_keypair=keypair) if keypair else None
    app = build_app(
        state,
        scenarios,
        auth_config=auth_config,
        user_manager=user_manager,
        notifier=notifier,
        camera_mgr=camera_mgr,
        mobile_cam=mobile_cam,
        mesh_ca=mesh_ca,
    )
    return app, state, scenarios


@pytest.fixture
def keypair():
    from transport import IdentityKeyPair

    return IdentityKeyPair.generate()


def _client(app):
    from fastapi.testclient import TestClient

    return TestClient(app)


# ── Auth ────────────────────────────────────────────────────────────────────


class TestTokenResponse:
    def test_legacy_password_login_omits_user(self, tmp_path, keypair):
        from auth import AuthConfig, hash_password

        app, _, _ = _build_app(
            tmp_path,
            keypair=keypair,
            auth_config=AuthConfig(
                enabled=False, password_hash=hash_password("secret")
            ),
        )
        response = _client(app).post(
            "/api/v1/auth/token", json={"password": "secret"}
        )
        assert response.status_code == 200
        body = response.json()
        assert set(body) == {"token", "expires_in", "scopes"}
        assert body["token"]
        assert body["scopes"]

    def test_named_login_returns_full_user(self, tmp_path, keypair):
        from auth import AuthConfig
        from users import UserManager

        users = UserManager(tmp_path / "users.json")
        user = users.create_user("alice", "Alice", password="pw", role="member")
        app, _, _ = _build_app(
            tmp_path,
            keypair=keypair,
            auth_config=AuthConfig(enabled=False),
            user_manager=users,
        )
        response = _client(app).post(
            "/api/v1/auth/token", json={"username": "alice", "password": "pw"}
        )
        assert response.status_code == 200
        assert response.json()["user"] == user.to_dict()

    def test_bad_password_stays_401(self, tmp_path, keypair):
        from auth import AuthConfig, hash_password

        app, _, _ = _build_app(
            tmp_path,
            keypair=keypair,
            auth_config=AuthConfig(
                enabled=False, password_hash=hash_password("secret")
            ),
        )
        response = _client(app).post(
            "/api/v1/auth/token", json={"password": "wrong"}
        )
        assert response.status_code == 401


# ── Nodes ───────────────────────────────────────────────────────────────────


def _node():
    from state import NodeInfo

    node = NodeInfo(
        id="node-1",
        host="10.0.0.5",
        port=7331,
        role="compute",
        hw="milkv-duos",
        fw_version="1.2.3",
        proto_version=1,
        proto_major=1,
        proto_minor=4,
        capabilities=["hid", "video"],
        machine_class="workstation",
        display_outputs=[{"source_type": "vnc", "width": 1920, "height": 1080, "name": "main"}],
        vnc_host="10.0.0.5",
        vnc_port=5901,
        api_port=7382,
        audio_type="pipewire",
        audio_sink="ozma-mix",
        capture_device="/dev/video10",
        camera_streams=[{"name": "front_door", "hls": "http://cam/stream.m3u8"}],
        frigate_host="frigate.local",
        frigate_port=5000,
        owner_user_id="user-1",
        direct_registered=True,
        seat_count=2,
        seat_config={"seats": 2},
        owner_id="user-1",
        shared_with=["user-2"],
        share_permissions={"user-2": "use"},
        parent_node_id="parent-1",
        seat_id="node-1-seat-0",
        mesh_transports=["wg", "quic"],
        mesh_quic_port=7443,
        mesh_quic_fingerprint="sha256:abc",
        sunshine_port=47989,
        vm_guest_ip="10.0.0.9",
        pci_devices=["0000:01:00.0"],
    )
    node.last_seen = 1234.5
    return node


class TestNodeResponses:
    def _expected(self, node):
        return {
            **node.to_dict(),
            "hid_active": True,
            "displays": [
                {"index": 0, "width": 1920, "height": 1080, "name": "main"}
            ],
        }

    def test_list_and_detail_preserve_every_field(self, tmp_path):
        node = _node()
        app, state, _ = _build_app(tmp_path)
        state.nodes = {node.id: node}
        state.active_node_id = node.id
        client = _client(app)

        listed = client.get("/api/v1/nodes")
        assert listed.status_code == 200
        body = listed.json()
        assert body["active_node_id"] == node.id
        assert body["nodes"] == [self._expected(node)]

        detail = client.get(f"/api/v1/nodes/{node.id}")
        assert detail.status_code == 200
        assert detail.json() == self._expected(node)

    def test_missing_node_stays_404(self, tmp_path):
        app, _, _ = _build_app(tmp_path)
        response = _client(app).get("/api/v1/nodes/missing")
        assert response.status_code == 404


# ── Scenarios ───────────────────────────────────────────────────────────────


class TestScenarioResponses:
    def test_list_and_detail_preserve_optional_blocks(self, tmp_path):
        from scenarios import Scenario, TransitionConfig

        scenario = Scenario(
            id="work",
            name="Work",
            node_id="node-1",
            color="#112233",
            transition_in=TransitionConfig(style="fade", duration_ms=250),
            capture_source="hdmi-0",
            capture_sources=["hdmi-0", "hdmi-1"],
            wallpaper={"mode": "gradient", "color": "#000000"},
        )
        app, _, scenarios = _build_app(tmp_path)
        scenarios._scenarios = {scenario.id: scenario}
        scenarios._active_id = scenario.id
        client = _client(app)

        listed = client.get("/api/v1/scenarios")
        assert listed.status_code == 200
        assert listed.json() == {
            "scenarios": [scenario.to_dict()],
            "active_id": scenario.id,
        }

        detail = client.get("/api/v1/scenarios/work")
        assert detail.status_code == 200
        assert detail.json() == scenario.to_dict()

    def test_missing_scenario_stays_404(self, tmp_path):
        app, _, _ = _build_app(tmp_path)
        assert _client(app).get("/api/v1/scenarios/missing").status_code == 404


# ── Cameras / WHIP ──────────────────────────────────────────────────────────


def _camera_manager():
    from camera_manager import CameraManager, CameraSource, PrivacyConfig, PrivacyZone

    camera = CameraSource(
        id="cam-1",
        name="Front Door",
        camera_type="rtsp",
        path="rtsp://camera/stream",
        width=1280,
        height=720,
        fps=25,
        tags=["door"],
    )
    camera.privacy = PrivacyConfig(
        level="network",
        acknowledged=True,
        acknowledged_by="alice",
        zones=[PrivacyZone(x=0.1, y=0.2, width=0.3, height=0.4, mode="blur")],
    )
    manager = CameraManager.__new__(CameraManager)
    manager._cameras = {camera.id: camera}
    return manager, camera


class TestCameraResponses:
    def test_list_and_detail_preserve_every_field(self, tmp_path):
        manager, camera = _camera_manager()
        app, _, _ = _build_app(tmp_path, camera_mgr=manager)
        client = _client(app)

        listed = client.get("/api/v1/cameras")
        assert listed.status_code == 200
        assert listed.json() == {
            "cameras": [camera.to_dict()],
            "privacy_notice": (
                "Camera streams may record individuals. Ensure all parties are "
                "aware of recording. Access is logged."
            ),
        }

        detail = client.get(f"/api/v1/cameras/{camera.id}")
        assert detail.status_code == 200
        assert detail.json() == camera.to_dict()

    def test_empty_camera_list_omits_privacy_notice(self, tmp_path):
        app, _, _ = _build_app(tmp_path)
        response = _client(app).get("/api/v1/cameras")
        assert response.status_code == 200
        assert response.json() == {"cameras": []}

    def test_missing_camera_stays_404(self, tmp_path):
        manager, _ = _camera_manager()
        app, _, _ = _build_app(tmp_path, camera_mgr=manager)
        assert _client(app).get("/api/v1/cameras/missing").status_code == 404

    def test_whip_alias_and_session_detail(self, tmp_path):
        session = {
            "session_id": "sess-1",
            "camera_id": "phone",
            "name": "Phone",
            "created_at": 1234.5,
            "relay_rtmp_url": "rtmp://relay/live",
            "bytes_received": 99,
            "status": "active",
        }

        class FakeMobileCam:
            async def list_sessions(self):
                return [session]

            async def get_session(self, session_id):
                if session_id != "sess-1":
                    return None
                return SimpleNamespace(to_dict=lambda: session)

        app, _, _ = _build_app(tmp_path, mobile_cam=FakeMobileCam())
        client = _client(app)

        aliased = client.get("/api/v1/cameras/whip")
        assert aliased.status_code == 200
        assert aliased.json() == {"sessions": [session]}

        detail = client.get("/api/v1/cameras/whip/sess-1")
        assert detail.status_code == 200
        assert detail.json() == session


# ── Notifications ───────────────────────────────────────────────────────────


class TestNotificationResponses:
    def test_mobile_shape_has_limit_and_offset(self, tmp_path):
        app, _, _ = _build_app(tmp_path, notifier=SimpleNamespace())
        response = _client(app).get("/api/v1/notifications?format=mobile")
        assert response.status_code == 200
        assert response.json() == {
            "notifications": [],
            "unread_count": 0,
            "limit": 50,
            "offset": 0,
        }

    def test_channel_shape_unchanged(self, tmp_path):
        app, _, _ = _build_app(tmp_path, notifier=SimpleNamespace())
        response = _client(app).get("/api/v1/notifications")
        assert response.status_code == 200
        assert response.json() == {"channels": [], "recent": []}

    def test_missing_notifier_stays_503(self, tmp_path):
        app, _, _ = _build_app(tmp_path)
        assert _client(app).get("/api/v1/notifications").status_code == 503


# ── Guests ──────────────────────────────────────────────────────────────────


class TestGuestResponses:
    def test_create_list_and_get_preserve_fields(self, tmp_path):
        app, _, _ = _build_app(tmp_path)
        client = _client(app)

        created = client.post(
            "/api/v1/guests/invite",
            json={"label": "Visitor", "camera_ids": ["cam-1"], "ttl": 3600},
        )
        assert created.status_code == 200
        body = created.json()
        assert set(body) == {"ok", "invite"}
        invite = body["invite"]
        assert set(invite) == {
            "id",
            "invite_url",
            "expires_at",
            "camera_ids",
            "label",
            "created_by",
            "created_at",
            "accepted_at",
            "accepted_by_email",
            "revoked",
        }
        assert "token" not in invite
        assert invite["label"] == "Visitor"

        listed = client.get("/api/v1/guests")
        assert listed.status_code == 200
        assert listed.json() == {"invites": [invite]}

        detail = client.get(f"/api/v1/guests/invite/{invite['id']}")
        assert detail.status_code == 200
        assert detail.json() == invite

    def test_missing_invite_stays_404(self, tmp_path):
        app, _, _ = _build_app(tmp_path)
        assert _client(app).get("/api/v1/guests/invite/missing").status_code == 404


# ── Push ────────────────────────────────────────────────────────────────────


class TestPushResponses:
    def test_register_and_list_preserve_fields(self, tmp_path):
        app, _, _ = _build_app(tmp_path)
        client = _client(app)

        registered = client.post(
            "/api/v1/push/register",
            json={"device_token": "tok-1", "platform": "ios", "device_name": "iPhone"},
        )
        assert registered.status_code == 200
        body = registered.json()
        assert set(body) == {"ok", "registration_id"}

        listed = client.get("/api/v1/push/registrations")
        assert listed.status_code == 200
        registrations = listed.json()["registrations"]
        assert len(registrations) == 1
        assert set(registrations[0]) == {
            "id",
            "device_token",
            "platform",
            "device_name",
            "registered_at",
            "last_used",
        }
        assert registrations[0]["device_token"] == "tok-1"

    def test_invalid_platform_stays_400(self, tmp_path):
        app, _, _ = _build_app(tmp_path)
        response = _client(app).post(
            "/api/v1/push/register",
            json={"device_token": "tok-1", "platform": "windows"},
        )
        assert response.status_code == 400


# ── OpenAPI determinism ─────────────────────────────────────────────────────


def test_openapi_generation_is_deterministic():
    spec = importlib.util.spec_from_file_location(
        "gen_controller_openapi", ROOT / "scripts" / "gen-controller-openapi.py"
    )
    module = importlib.util.module_from_spec(spec)
    assert spec.loader is not None
    spec.loader.exec_module(module)

    first = json.dumps(module._build_spec(), indent=2, sort_keys=True)
    second = json.dumps(module._build_spec(), indent=2, sort_keys=True)
    assert first == second
