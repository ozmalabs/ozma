# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Unit tests for controller/camera_recording.py."""

from __future__ import annotations

import asyncio
import json
import os
import sys
import time
import uuid
from dataclasses import dataclass, field
from pathlib import Path
from unittest.mock import AsyncMock, MagicMock, patch

import pytest

sys.path.insert(0, str(Path(__file__).parents[3] / "controller"))

from camera_recording import (
    CREDENTIAL_FIELD_PREFIX,
    SEGMENT_PROFILE,
    CameraRecordingCryptoError,
    CameraRecordingManager,
    CredentialIntegrityError,
    CredentialKeyUnavailableError,
    CredentialMigrationRequiredError,
    EncryptionNotSupportedError,
    FootageKeyUnavailableError,
    RecordingPolicy,
    RecordingJob,
    RecordingState,
    RecordingTrigger,
    SegmentIdentity,
    SegmentIntegrityError,
    StorageBackend,
    _decrypt_segment,
    _encrypt_segment,
    _key_id,
)


# ---------------------------------------------------------------------------
# Helpers
# ---------------------------------------------------------------------------

def run(coro):
    return asyncio.run(coro)


def make_manager(tmp_path, key_store=None, state_ref=None):
    mgr = CameraRecordingManager(
        data_dir=tmp_path / "recording_data",
        key_store=key_store,
        state_ref=state_ref,
        event_queue=None,
    )
    return mgr


def make_policy(**kwargs):
    defaults = dict(
        name="Test Policy",
        camera_node_id=None,
        trigger=RecordingTrigger.CONTINUOUS,
    )
    defaults.update(kwargs)
    return defaults


def make_identity(
    key: bytes,
    segment_id: str = "seg.mp4",
    policy_id: str = "pol1",
    recorded_at: int = 1700000000,
) -> SegmentIdentity:
    return SegmentIdentity(
        policy_id=policy_id,
        segment_id=segment_id,
        recorded_at=recorded_at,
        key_id=_key_id(key),
    )


def nonce_offset(data: bytes) -> int:
    return len(SEGMENT_PROFILE) + 4 + int.from_bytes(
        data[len(SEGMENT_PROFILE):len(SEGMENT_PROFILE) + 4], "big"
    )


@dataclass
class FakeNode:
    id: str = field(default_factory=lambda: str(uuid.uuid4()))
    name: str = "front_door"
    machine_class: str = "camera"
    camera_streams: list = field(default_factory=list)
    frigate_host: str | None = None
    frigate_port: int | None = None


@dataclass
class FakeState:
    nodes: dict = field(default_factory=dict)


# ---------------------------------------------------------------------------
# Encryption tests
# ---------------------------------------------------------------------------

class TestEncryption:
    def test_encrypt_decrypt_roundtrip(self):
        key = os.urandom(32)
        identity = make_identity(key)
        plaintext = b"segment data goes here" * 100
        encrypted = _encrypt_segment(plaintext, key, identity)
        decrypted = _decrypt_segment(encrypted, key, identity)
        assert decrypted == plaintext

    def test_envelope_has_versioned_profile(self):
        key = os.urandom(32)
        enc = _encrypt_segment(b"test", key, make_identity(key))
        assert enc.startswith(SEGMENT_PROFILE)
        assert b"ozma:camera-segment:v2" in enc

    def test_encrypted_length_longer(self):
        key = os.urandom(32)
        plain = b"test"
        enc = _encrypt_segment(plain, key, make_identity(key))
        assert len(enc) > 12 + len(plain) + 16

    def test_nonce_is_random(self):
        key = os.urandom(32)
        plain = b"same plaintext"
        identity = make_identity(key)
        enc1 = _encrypt_segment(plain, key, identity)
        enc2 = _encrypt_segment(plain, key, identity)
        off = nonce_offset(enc1)
        assert enc1[off:off + 12] != enc2[off:off + 12]

    def test_wrong_key_fails(self):
        key1 = os.urandom(32)
        key2 = os.urandom(32)
        identity = make_identity(key1)
        enc = _encrypt_segment(b"secret", key1, identity)
        with pytest.raises(SegmentIntegrityError):
            _decrypt_segment(enc, key2, identity)

    def test_tampered_ciphertext_fails(self):
        key = os.urandom(32)
        identity = make_identity(key)
        enc = bytearray(_encrypt_segment(b"data", key, identity))
        enc[-1] ^= 0xFF  # flip a bit in ciphertext/tag
        with pytest.raises(SegmentIntegrityError):
            _decrypt_segment(bytes(enc), key, identity)

    def test_tampered_header_rejected(self):
        key = os.urandom(32)
        identity = make_identity(key, policy_id="pol1")
        enc = _encrypt_segment(b"data", key, identity)
        assert b'"pol1"' in enc
        tampered = enc.replace(b'"pol1"', b'"pol2"', 1)
        with pytest.raises(SegmentIntegrityError):
            _decrypt_segment(tampered, key, identity)

    def test_ciphertext_swap_rejected(self):
        key = os.urandom(32)
        id_a = make_identity(key, segment_id="a.mp4", recorded_at=1700000000)
        id_b = make_identity(key, segment_id="b.mp4", recorded_at=1700000060)
        env_a = _encrypt_segment(b"segment A", key, id_a)
        env_b = _encrypt_segment(b"segment B", key, id_b)
        off_a, off_b = nonce_offset(env_a), nonce_offset(env_b)
        swapped = env_a[:off_a] + env_b[off_b:]
        with pytest.raises(SegmentIntegrityError):
            _decrypt_segment(swapped, key, id_a)

    def test_whole_envelope_swap_rejected(self):
        key = os.urandom(32)
        id_a = make_identity(key, segment_id="a.mp4", recorded_at=1700000000)
        id_b = make_identity(key, segment_id="b.mp4", recorded_at=1700000060)
        env_b = _encrypt_segment(b"segment B", key, id_b)
        with pytest.raises(SegmentIntegrityError):
            _decrypt_segment(env_b, key, id_a)

# ---------------------------------------------------------------------------
# RecordingPolicy model
# ---------------------------------------------------------------------------

class TestRecordingPolicy:
    def test_defaults(self):
        p = RecordingPolicy(
            id="abc",
            name="Test",
            camera_node_id=None,
            trigger=RecordingTrigger.CONTINUOUS,
        )
        assert p.backend == StorageBackend.LOCAL
        assert p.encrypted is False
        assert p.segment_seconds == 60
        assert p.retention_days == 30
        assert p.enabled is True

    def test_to_dict_redacts_secret(self):
        p = RecordingPolicy(
            id="abc", name="S3 policy", camera_node_id=None,
            trigger=RecordingTrigger.CONTINUOUS,
            backend=StorageBackend.S3,
            backend_config={"access_key_id": "AKID", "secret_access_key": "secret123"},
        )
        d = p.to_dict()
        assert d["backend_config"]["secret_access_key"] == "***"
        assert d["backend_config"]["access_key_id"] == "AKID"

    def test_from_dict_roundtrip(self):
        p = RecordingPolicy(
            id="xyz", name="My policy", camera_node_id="node1",
            trigger=RecordingTrigger.OBJECT,
            object_classes=["person", "car"],
            backend=StorageBackend.S3,
            backend_config={"bucket": "cams"},
            encrypted=True,
            retention_days=7,
        )
        d = p.to_dict()
        # to_dict redacts credentials but from_dict reads raw backend_config
        # so simulate what persistence does (stores raw)
        raw = {**d, "backend_config": p.backend_config}
        restored = RecordingPolicy.from_dict(raw)
        assert restored.id == p.id
        assert restored.name == p.name
        assert restored.trigger == RecordingTrigger.OBJECT
        assert restored.object_classes == ["person", "car"]
        assert restored.encrypted is True

    def test_all_triggers(self):
        for trigger in RecordingTrigger:
            p = RecordingPolicy(id="x", name="t", camera_node_id=None, trigger=trigger)
            assert p.trigger == trigger

    def test_all_backends(self):
        for backend in StorageBackend:
            p = RecordingPolicy(id="x", name="t", camera_node_id=None,
                                trigger=RecordingTrigger.CONTINUOUS, backend=backend)
            assert p.backend == backend


# ---------------------------------------------------------------------------
# RecordingJob model
# ---------------------------------------------------------------------------

class TestRecordingJob:
    def test_to_dict(self):
        job = RecordingJob(
            id="job1", policy_id="pol1", camera_node_id="node1",
        )
        d = job.to_dict()
        assert d["id"] == "job1"
        assert d["state"] == RecordingState.IDLE
        assert d["segments_written"] == 0
        assert "_proc" not in d

    def test_error_state(self):
        job = RecordingJob(
            id="j", policy_id="p", camera_node_id="n",
            state=RecordingState.ERROR,
            last_error="ffmpeg not found",
        )
        d = job.to_dict()
        assert d["last_error"] == "ffmpeg not found"


# ---------------------------------------------------------------------------
# Manager CRUD
# ---------------------------------------------------------------------------

class TestManagerCRUD:
    def test_add_policy(self, tmp_path):
        mgr = make_manager(tmp_path)
        p = mgr.add_policy(**make_policy())
        assert p.id in mgr._policies
        assert p.name == "Test Policy"

    def test_get_policy(self, tmp_path):
        mgr = make_manager(tmp_path)
        p = mgr.add_policy(**make_policy())
        found = mgr.get_policy(p.id)
        assert found is p

    def test_get_policy_missing(self, tmp_path):
        mgr = make_manager(tmp_path)
        assert mgr.get_policy("nonexistent") is None

    def test_update_policy(self, tmp_path):
        mgr = make_manager(tmp_path)
        p = mgr.add_policy(**make_policy())
        updated = mgr.update_policy(p.id, name="Renamed", retention_days=14)
        assert updated.name == "Renamed"
        assert updated.retention_days == 14

    def test_update_policy_missing(self, tmp_path):
        mgr = make_manager(tmp_path)
        assert mgr.update_policy("bogus", name="X") is None

    def test_remove_policy(self, tmp_path):
        mgr = make_manager(tmp_path)
        p = mgr.add_policy(**make_policy())
        assert mgr.remove_policy(p.id) is True
        assert p.id not in mgr._policies

    def test_remove_policy_missing(self, tmp_path):
        mgr = make_manager(tmp_path)
        assert mgr.remove_policy("bogus") is False

    def test_list_policies(self, tmp_path):
        mgr = make_manager(tmp_path)
        mgr.add_policy(**make_policy(name="P1"))
        mgr.add_policy(**make_policy(name="P2"))
        policies = mgr.list_policies()
        assert len(policies) == 2
        names = {p.name for p in policies}
        assert "P1" in names and "P2" in names


# ---------------------------------------------------------------------------
# Persistence
# ---------------------------------------------------------------------------

class TestPersistence:
    def test_save_and_load(self, tmp_path):
        mgr1 = make_manager(tmp_path)
        mgr1.add_policy(**make_policy(
            name="Saved Policy",
            trigger=RecordingTrigger.MOTION,
            backend=StorageBackend.NAS,
            backend_config={"path": "/mnt/nas"},
        ))
        mgr1._save()

        mgr2 = make_manager(tmp_path)
        mgr2._load()
        policies = mgr2.list_policies()
        assert len(policies) == 1
        assert policies[0].name == "Saved Policy"
        assert policies[0].trigger == RecordingTrigger.MOTION
        assert policies[0].backend_config["path"] == "/mnt/nas"

    def test_credentials_roundtrip_in_memory(self, tmp_path):
        mgr = make_manager(tmp_path)
        mgr.add_policy(**make_policy(
            backend=StorageBackend.S3,
            backend_config={"bucket": "my-bucket", "secret_access_key": "topsecret"},
        ))
        # Load fresh instance — sealed values are transparently opened.
        mgr2 = make_manager(tmp_path)
        mgr2._load()
        pol = mgr2.list_policies()[0]
        assert pol.backend_config["secret_access_key"] == "topsecret"

    def test_load_empty(self, tmp_path):
        mgr = make_manager(tmp_path)
        mgr._load()  # no file exists — should not raise
        assert len(mgr._policies) == 0

    def test_file_permissions(self, tmp_path):
        mgr = make_manager(tmp_path)
        mgr.add_policy(**make_policy())
        mgr._save()
        stat = (tmp_path / "recording_data" / "policies.json").stat()
        assert oct(stat.st_mode)[-3:] == "600"


# ---------------------------------------------------------------------------
# Backend credential sealing and migration
# ---------------------------------------------------------------------------

def legacy_policy_dict() -> dict:
    return {
        "id": "legacy-policy",
        "name": "Legacy S3",
        "camera_node_id": None,
        "trigger": "continuous",
        "object_classes": [],
        "event_types": [],
        "segment_seconds": 60,
        "pre_buffer_seconds": 5,
        "post_buffer_seconds": 30,
        "backend": "s3",
        "backend_config": {
            "bucket": "cams",
            "access_key_id": "LEGACYACCESS",
            "secret_access_key": "legacy-secret",
        },
        "encrypted": False,
        "retention_days": 30,
        "enabled": True,
        "created_at": time.time(),
    }


class TestCredentialSealing:
    def test_credentials_not_plaintext_on_disk(self, tmp_path):
        mgr = make_manager(tmp_path)
        mgr.add_policy(**make_policy(
            backend=StorageBackend.S3,
            backend_config={
                "bucket": "cams",
                "access_key_id": "AKIDPLAIN",
                "secret_access_key": "topsecret",
            },
        ))
        data_dir = tmp_path / "recording_data"
        text = (data_dir / "policies.json").read_text()
        assert "topsecret" not in text
        assert "AKIDPLAIN" not in text
        assert CREDENTIAL_FIELD_PREFIX in text

        key_path = data_dir / "recording_credentials.key"
        assert key_path.exists()
        assert oct(key_path.stat().st_mode)[-3:] == "600"
        assert oct((data_dir / "policies.json").stat().st_mode)[-3:] == "600"

        mgr2 = make_manager(tmp_path)
        mgr2._load()
        config = mgr2.list_policies()[0].backend_config
        assert config["secret_access_key"] == "topsecret"
        assert config["access_key_id"] == "AKIDPLAIN"

    def test_legacy_plaintext_credentials_migrated(self, tmp_path):
        data_dir = tmp_path / "recording_data"
        data_dir.mkdir()
        (data_dir / "policies.json").write_text(json.dumps([legacy_policy_dict()]))

        mgr = make_manager(tmp_path)
        mgr._load()
        policy = mgr.get_policy("legacy-policy")
        assert policy is not None
        assert policy.backend_config["secret_access_key"] == "legacy-secret"

        text = (data_dir / "policies.json").read_text()
        assert "legacy-secret" not in text
        assert "LEGACYACCESS" not in text
        assert CREDENTIAL_FIELD_PREFIX in text
        assert (data_dir / "recording_credentials.key").exists()

    def test_tampered_sealed_credential_rejected(self, tmp_path):
        mgr = make_manager(tmp_path)
        mgr.add_policy(**make_policy(
            backend=StorageBackend.S3,
            backend_config={"bucket": "cams", "secret_access_key": "topsecret"},
        ))
        path = tmp_path / "recording_data" / "policies.json"
        items = json.loads(path.read_text())
        sealed = items[0]["backend_config"]["secret_access_key"]
        middle = len(CREDENTIAL_FIELD_PREFIX) + 40
        replacement = "A" if sealed[middle] != "A" else "B"
        items[0]["backend_config"]["secret_access_key"] = (
            sealed[:middle] + replacement + sealed[middle + 1:]
        )
        path.write_text(json.dumps(items))

        mgr2 = make_manager(tmp_path)
        with pytest.raises(CredentialIntegrityError):
            mgr2._load()

    def test_missing_credential_key_not_silently_recreated(self, tmp_path):
        mgr = make_manager(tmp_path)
        mgr.add_policy(**make_policy(
            backend=StorageBackend.S3,
            backend_config={"bucket": "cams", "secret_access_key": "topsecret"},
        ))
        key_path = tmp_path / "recording_data" / "recording_credentials.key"
        key_path.unlink()

        mgr2 = make_manager(tmp_path)
        with pytest.raises(CredentialKeyUnavailableError):
            mgr2._load()
        assert not key_path.exists()

    def test_unsafe_credential_key_permissions_rejected(self, tmp_path):
        mgr = make_manager(tmp_path)
        mgr.add_policy(**make_policy(
            backend=StorageBackend.S3,
            backend_config={"bucket": "cams", "secret_access_key": "topsecret"},
        ))
        key_path = tmp_path / "recording_data" / "recording_credentials.key"
        key_path.chmod(0o644)

        mgr2 = make_manager(tmp_path)
        with pytest.raises(CredentialKeyUnavailableError):
            mgr2._load()

    def test_migration_key_failure_is_typed(self, tmp_path):
        data_dir = tmp_path / "recording_data"
        data_dir.mkdir()
        (data_dir / "policies.json").write_text(json.dumps([legacy_policy_dict()]))

        mgr = make_manager(tmp_path)

        def _no_key(**_kwargs: object) -> bytes:
            raise CredentialKeyUnavailableError("no key")

        mgr._credential_key = _no_key  # type: ignore[method-assign]
        with pytest.raises(CredentialMigrationRequiredError):
            mgr._load()

    def test_key_file_never_created_without_credentials(self, tmp_path):
        mgr = make_manager(tmp_path)
        mgr.add_policy(**make_policy(
            backend=StorageBackend.NAS,
            backend_config={"path": str(tmp_path / "nas")},
        ))
        assert not (tmp_path / "recording_data" / "recording_credentials.key").exists()


# ---------------------------------------------------------------------------
# Status
# ---------------------------------------------------------------------------

class TestStatus:
    def test_get_status_empty(self, tmp_path):
        mgr = make_manager(tmp_path)
        status = mgr.get_status()
        assert status["policies"] == 0
        assert status["active_jobs"] == 0
        assert status["jobs"] == []

    def test_get_status_with_policies(self, tmp_path):
        mgr = make_manager(tmp_path)
        mgr.add_policy(**make_policy())
        mgr.add_policy(**make_policy(name="P2"))
        status = mgr.get_status()
        assert status["policies"] == 2

    def test_list_jobs_empty(self, tmp_path):
        mgr = make_manager(tmp_path)
        assert mgr.list_jobs() == []


# ---------------------------------------------------------------------------
# Continuous reconcile
# ---------------------------------------------------------------------------

class TestContinuousReconcile:
    def test_no_state_ref_noop(self, tmp_path):
        mgr = make_manager(tmp_path)
        mgr.add_policy(**make_policy())
        run(mgr._reconcile_continuous())
        assert len(mgr._active_jobs) == 0

    def test_skips_non_camera_nodes(self, tmp_path):
        node = FakeNode(machine_class="workstation")
        state = FakeState(nodes={node.id: node})
        mgr = make_manager(tmp_path, state_ref=state)
        mgr.add_policy(**make_policy())
        run(mgr._reconcile_continuous())
        assert len(mgr._active_jobs) == 0

    def test_skips_motion_trigger(self, tmp_path):
        node = FakeNode()
        state = FakeState(nodes={node.id: node})
        mgr = make_manager(tmp_path, state_ref=state)
        mgr.add_policy(**make_policy(trigger=RecordingTrigger.MOTION))
        run(mgr._reconcile_continuous())
        assert len(mgr._active_jobs) == 0

    def test_starts_job_for_camera_node(self, tmp_path):
        node = FakeNode(
            camera_streams=[{"rtsp_inbound": "rtsp://cam:554/stream"}],
        )
        state = FakeState(nodes={node.id: node})
        mgr = make_manager(tmp_path, state_ref=state)
        mgr.add_policy(**make_policy())

        # Patch _start_job to avoid actually launching ffmpeg
        started = []
        async def fake_start(policy, n):
            job = RecordingJob(id="j", policy_id=policy.id, camera_node_id=n.id)
            mgr._active_jobs[f"{policy.id}:{n.id}"] = job
            started.append((policy.id, n.id))
            return job
        mgr._start_job = fake_start

        run(mgr._reconcile_continuous())
        assert len(started) == 1
        assert started[0][1] == node.id

    def test_skips_specific_camera_node_mismatch(self, tmp_path):
        node = FakeNode()
        state = FakeState(nodes={node.id: node})
        mgr = make_manager(tmp_path, state_ref=state)
        mgr.add_policy(**make_policy(camera_node_id="different_node"))
        run(mgr._reconcile_continuous())
        assert len(mgr._active_jobs) == 0

    def test_no_duplicate_jobs(self, tmp_path):
        node = FakeNode(
            camera_streams=[{"rtsp_inbound": "rtsp://cam:554/stream"}],
        )
        state = FakeState(nodes={node.id: node})
        mgr = make_manager(tmp_path, state_ref=state)
        pol = mgr.add_policy(**make_policy())
        # Pre-insert an existing job
        job_key = f"{pol.id}:{node.id}"
        mgr._active_jobs[job_key] = RecordingJob(id="existing", policy_id=pol.id, camera_node_id=node.id)

        started = []
        async def fake_start(policy, n):
            started.append(1)
            return None
        mgr._start_job = fake_start

        run(mgr._reconcile_continuous())
        assert len(started) == 0  # already running — no new job


# ---------------------------------------------------------------------------
# Event-triggered recording
# ---------------------------------------------------------------------------

class TestEventTriggering:
    def test_motion_trigger_starts_job(self, tmp_path):
        node = FakeNode()
        state = FakeState(nodes={node.id: node})
        mgr = make_manager(tmp_path, state_ref=state)
        mgr.add_policy(**make_policy(trigger=RecordingTrigger.MOTION))

        started = []
        async def fake_start(policy, n):
            job = RecordingJob(id="j", policy_id=policy.id, camera_node_id=n.id)
            mgr._active_jobs[f"{policy.id}:{n.id}"] = job
            started.append(n.id)
            return job
        mgr._start_job = fake_start

        run(mgr.on_event("frigate.motion_started", {"node_id": node.id}))
        assert node.id in started

    def test_object_trigger_all_classes(self, tmp_path):
        node = FakeNode()
        state = FakeState(nodes={node.id: node})
        mgr = make_manager(tmp_path, state_ref=state)
        mgr.add_policy(**make_policy(trigger=RecordingTrigger.OBJECT, object_classes=[]))

        started = []
        async def fake_start(policy, n):
            job = RecordingJob(id="j", policy_id=policy.id, camera_node_id=n.id)
            mgr._active_jobs[f"{policy.id}:{n.id}"] = job
            started.append(n.id)
            return job
        mgr._start_job = fake_start

        run(mgr.on_event("frigate.object_entered", {"node_id": node.id, "label": "car"}))
        assert node.id in started

    def test_object_trigger_filtered_class_matches(self, tmp_path):
        node = FakeNode()
        state = FakeState(nodes={node.id: node})
        mgr = make_manager(tmp_path, state_ref=state)
        mgr.add_policy(**make_policy(
            trigger=RecordingTrigger.OBJECT,
            object_classes=["person"],
        ))
        started = []
        async def fake_start(policy, n):
            job = RecordingJob(id="j", policy_id=policy.id, camera_node_id=n.id)
            mgr._active_jobs[f"{policy.id}:{n.id}"] = job
            started.append(n.id)
            return job
        mgr._start_job = fake_start

        # "person" matches
        run(mgr.on_event("frigate.object_entered", {"node_id": node.id, "label": "person"}))
        assert len(started) == 1

    def test_object_trigger_filtered_class_no_match(self, tmp_path):
        node = FakeNode()
        state = FakeState(nodes={node.id: node})
        mgr = make_manager(tmp_path, state_ref=state)
        mgr.add_policy(**make_policy(
            trigger=RecordingTrigger.OBJECT,
            object_classes=["person"],
        ))
        started = []
        async def fake_start(policy, n):
            started.append(1)
            return None
        mgr._start_job = fake_start

        # "car" does not match the "person" filter
        run(mgr.on_event("frigate.object_entered", {"node_id": node.id, "label": "car"}))
        assert len(started) == 0

    def test_event_trigger_prefix_match(self, tmp_path):
        node = FakeNode()
        state = FakeState(nodes={node.id: node})
        mgr = make_manager(tmp_path, state_ref=state)
        mgr.add_policy(**make_policy(
            trigger=RecordingTrigger.EVENT,
            event_types=["doorbell."],
        ))
        started = []
        async def fake_start(policy, n):
            job = RecordingJob(id="j", policy_id=policy.id, camera_node_id=n.id)
            mgr._active_jobs[f"{policy.id}:{n.id}"] = job
            started.append(n.id)
            return job
        mgr._start_job = fake_start

        run(mgr.on_event("doorbell.press", {"node_id": node.id}))
        assert node.id in started

    def test_event_trigger_no_match(self, tmp_path):
        node = FakeNode()
        state = FakeState(nodes={node.id: node})
        mgr = make_manager(tmp_path, state_ref=state)
        mgr.add_policy(**make_policy(
            trigger=RecordingTrigger.EVENT,
            event_types=["doorbell."],
        ))
        started = []
        async def fake_start(policy, n):
            started.append(1)
            return None
        mgr._start_job = fake_start

        run(mgr.on_event("alert.created", {"node_id": node.id}))
        assert len(started) == 0

    def test_disabled_policy_skipped(self, tmp_path):
        node = FakeNode()
        state = FakeState(nodes={node.id: node})
        mgr = make_manager(tmp_path, state_ref=state)
        mgr.add_policy(**make_policy(
            trigger=RecordingTrigger.MOTION,
            enabled=False,
        ))
        started = []
        async def fake_start(policy, n):
            started.append(1)
            return None
        mgr._start_job = fake_start

        run(mgr.on_event("frigate.motion_started", {"node_id": node.id}))
        assert len(started) == 0

    def test_camera_node_id_filter(self, tmp_path):
        node = FakeNode()
        state = FakeState(nodes={node.id: node})
        mgr = make_manager(tmp_path, state_ref=state)
        # Policy only for a different camera
        mgr.add_policy(**make_policy(
            trigger=RecordingTrigger.MOTION,
            camera_node_id="other_camera",
        ))
        started = []
        async def fake_start(policy, n):
            started.append(1)
            return None
        mgr._start_job = fake_start

        run(mgr.on_event("frigate.motion_started", {"node_id": node.id}))
        assert len(started) == 0

    def test_no_duplicate_event_jobs(self, tmp_path):
        node = FakeNode()
        state = FakeState(nodes={node.id: node})
        mgr = make_manager(tmp_path, state_ref=state)
        pol = mgr.add_policy(**make_policy(trigger=RecordingTrigger.MOTION))
        # Pre-insert existing job
        job_key = f"{pol.id}:{node.id}"
        mgr._active_jobs[job_key] = RecordingJob(id="existing", policy_id=pol.id, camera_node_id=node.id)

        started = []
        async def fake_start(policy, n):
            started.append(1)
            return None
        mgr._start_job = fake_start

        run(mgr.on_event("frigate.motion_started", {"node_id": node.id}))
        assert len(started) == 0


# ---------------------------------------------------------------------------
# RTSP URL resolution
# ---------------------------------------------------------------------------

class TestRTSPResolution:
    def test_prefers_record_quality(self):
        node = FakeNode(camera_streams=[
            {"name": "front_door_detect", "rtsp_inbound": "rtsp://cam/detect"},
            {"name": "front_door_record", "rtsp_inbound": "rtsp://cam/record"},
        ])
        mgr = CameraRecordingManager(data_dir=Path("/tmp"), key_store=None)
        url = mgr._get_rtsp_url(node, quality="record")
        assert url == "rtsp://cam/record"

    def test_falls_back_to_first_stream(self):
        node = FakeNode(camera_streams=[
            {"name": "main", "rtsp_inbound": "rtsp://cam/main"},
        ])
        mgr = CameraRecordingManager(data_dir=Path("/tmp"), key_store=None)
        url = mgr._get_rtsp_url(node)
        assert url == "rtsp://cam/main"

    def test_no_streams_returns_none(self):
        node = FakeNode(camera_streams=[])
        mgr = CameraRecordingManager(data_dir=Path("/tmp"), key_store=None)
        assert mgr._get_rtsp_url(node) is None

    def test_stream_without_rtsp_skipped(self):
        node = FakeNode(camera_streams=[
            {"name": "hls_only", "hls": "http://cam/stream.m3u8"},
        ])
        mgr = CameraRecordingManager(data_dir=Path("/tmp"), key_store=None)
        assert mgr._get_rtsp_url(node) is None


# ---------------------------------------------------------------------------
# Camera name helper
# ---------------------------------------------------------------------------

class TestCameraName:
    def test_spaces_replaced(self):
        mgr = CameraRecordingManager(data_dir=Path("/tmp"), key_store=None)
        node = FakeNode(name="Front Door")
        assert mgr._camera_name(node) == "front_door"

    def test_hyphens_replaced(self):
        mgr = CameraRecordingManager(data_dir=Path("/tmp"), key_store=None)
        node = FakeNode(name="back-yard")
        assert mgr._camera_name(node) == "back_yard"


# ---------------------------------------------------------------------------
# Frigate local backend configuration
# ---------------------------------------------------------------------------

class TestFrigateLocalBackend:
    def test_frigate_api_url(self):
        mgr = CameraRecordingManager(data_dir=Path("/tmp"), key_store=None)
        node = FakeNode(frigate_host="192.168.1.10", frigate_port=5000)
        assert mgr._frigate_api_for(node) == "http://192.168.1.10:5000"

    def test_frigate_api_no_host(self):
        mgr = CameraRecordingManager(data_dir=Path("/tmp"), key_store=None)
        node = FakeNode(frigate_host=None)
        assert mgr._frigate_api_for(node) is None

    def test_frigate_api_default_port(self):
        mgr = CameraRecordingManager(data_dir=Path("/tmp"), key_store=None)
        node = FakeNode(frigate_host="192.168.1.10", frigate_port=None)
        assert mgr._frigate_api_for(node) == "http://192.168.1.10:5000"


# ---------------------------------------------------------------------------
# Key store integration (subkey derivation)
# ---------------------------------------------------------------------------

class TestKeyStoreIntegration:
    def test_encrypted_upload_derives_footage_key(self, tmp_path):
        """_upload_loop should call key_store.derive_subkey("footage") when encrypted=True."""
        fake_key = os.urandom(32)
        key_store = MagicMock()
        key_store.derive_subkey.return_value = fake_key

        mgr = make_manager(tmp_path, key_store=key_store)
        pol = mgr.add_policy(**make_policy(
            backend=StorageBackend.NAS,
            backend_config={"path": str(tmp_path / "nas")},
            encrypted=True,
        ))
        job = RecordingJob(id="j1", policy_id=pol.id, camera_node_id="node1")
        seg_dir = tmp_path / "segs"
        seg_dir.mkdir()
        seg_path = seg_dir / "20240101_120000.mp4"
        seg_path.write_bytes(b"fake segment data")

        async def run_loop():
            task = asyncio.create_task(mgr._upload_loop(job, pol, seg_dir))
            await asyncio.sleep(0.05)
            task.cancel()
            await asyncio.gather(task, return_exceptions=True)

        run(run_loop())
        key_store.derive_subkey.assert_called_once_with("footage")
        enc_file = tmp_path / "nas" / "20240101_120000.mp4.enc"
        identity = mgr._segment_identity(seg_path, pol, fake_key)
        assert _decrypt_segment(enc_file.read_bytes(), fake_key, identity) == b"fake segment data"

    def test_no_key_store_upload_never_uploads_plaintext(self, tmp_path):
        """Encrypted policy with no key store aborts and writes nothing."""
        mgr = make_manager(tmp_path, key_store=None)
        nas_dir = tmp_path / "nas"
        pol = mgr.add_policy(**make_policy(
            backend=StorageBackend.NAS,
            backend_config={"path": str(nas_dir)},
            encrypted=True,
        ))
        job = RecordingJob(id="j1", policy_id=pol.id, camera_node_id="node1")
        seg_dir = tmp_path / "segs"
        seg_dir.mkdir()
        for name in ("20240101_120000.mp4", "20240101_120100.mp4"):
            (seg_dir / name).write_bytes(b"plaintext video")

        async def run_loop():
            await mgr._upload_loop(job, pol, seg_dir)

        run(run_loop())
        assert job.state == RecordingState.ERROR
        assert "encryption requested" in job.last_error.lower()
        assert not nas_dir.exists() or not list(nas_dir.iterdir())

    def test_locked_key_store_aborts_upload(self, tmp_path):
        key_store = MagicMock()
        key_store.derive_subkey.side_effect = RuntimeError("key store is locked")
        mgr = make_manager(tmp_path, key_store=key_store)
        nas_dir = tmp_path / "nas"
        pol = mgr.add_policy(**make_policy(
            backend=StorageBackend.NAS,
            backend_config={"path": str(nas_dir)},
            encrypted=True,
        ))
        job = RecordingJob(id="j1", policy_id=pol.id, camera_node_id="node1")
        seg_dir = tmp_path / "segs"
        seg_dir.mkdir()
        (seg_dir / "20240101_120000.mp4").write_bytes(b"plaintext video")

        run(mgr._upload_loop(job, pol, seg_dir))
        assert job.state == RecordingState.ERROR
        assert "Cannot derive footage key" in job.last_error
        assert not nas_dir.exists()

    def test_require_footage_key_typed_errors(self, tmp_path):
        mgr = make_manager(tmp_path, key_store=None)
        encrypted = RecordingPolicy(
            id="p", name="p", camera_node_id=None,
            trigger=RecordingTrigger.CONTINUOUS,
            backend=StorageBackend.NAS, encrypted=True,
        )
        with pytest.raises(FootageKeyUnavailableError):
            mgr._require_footage_key(encrypted)

        local = RecordingPolicy(
            id="p", name="p", camera_node_id=None,
            trigger=RecordingTrigger.CONTINUOUS,
            backend=StorageBackend.LOCAL, encrypted=True,
        )
        with pytest.raises(EncryptionNotSupportedError):
            mgr._require_footage_key(local)

    def test_encrypted_local_backend_refuses_to_start(self, tmp_path):
        node = FakeNode(camera_streams=[{"rtsp_inbound": "rtsp://cam/record"}])
        mgr = make_manager(tmp_path, key_store=None)
        pol = mgr.add_policy(**make_policy(
            backend=StorageBackend.LOCAL, encrypted=True,
        ))
        assert run(mgr._start_job(pol, node)) is None
        assert mgr._active_jobs == {}

    def test_upload_segment_without_key_raises(self, tmp_path):
        mgr = make_manager(tmp_path, key_store=None)
        pol = RecordingPolicy(
            id="p", name="p", camera_node_id=None,
            trigger=RecordingTrigger.CONTINUOUS,
            backend=StorageBackend.NAS,
            backend_config={"path": str(tmp_path / "nas")},
            encrypted=True,
        )
        seg = tmp_path / "20240101_120000.mp4"
        seg.write_bytes(b"plaintext")
        with pytest.raises(FootageKeyUnavailableError):
            run(mgr._upload_segment(seg, pol, None))
        assert not (tmp_path / "nas").exists()

# ---------------------------------------------------------------------------
# NAS backend
# ---------------------------------------------------------------------------

class TestNASBackend:
    def test_nas_write_plaintext(self, tmp_path):
        from camera_recording import _write_to_nas
        seg = tmp_path / "seg.mp4"
        seg.write_bytes(b"video data")
        dest = tmp_path / "nas"
        run(_write_to_nas(seg, {"path": str(dest)}, encrypted=False, footage_key=None))
        assert (dest / "seg.mp4").read_bytes() == b"video data"

    def test_nas_write_encrypted(self, tmp_path):
        from camera_recording import _write_to_nas
        key = os.urandom(32)
        seg = tmp_path / "seg.mp4"
        seg.write_bytes(b"secret video")
        dest = tmp_path / "nas"
        identity = make_identity(key, segment_id="seg.mp4")
        run(_write_to_nas(
            seg, {"path": str(dest)}, encrypted=True,
            footage_key=key, identity=identity,
        ))
        enc_file = dest / "seg.mp4.enc"
        assert enc_file.exists()
        decrypted = _decrypt_segment(enc_file.read_bytes(), key, identity)
        assert decrypted == b"secret video"

    def test_nas_encrypted_without_key_fails_closed(self, tmp_path):
        from camera_recording import _write_to_nas
        seg = tmp_path / "seg.mp4"
        seg.write_bytes(b"secret video")
        dest = tmp_path / "nas"
        with pytest.raises(FootageKeyUnavailableError):
            run(_write_to_nas(seg, {"path": str(dest)}, encrypted=True, footage_key=None))
        assert not (dest / "seg.mp4").exists()
        assert not (dest / "seg.mp4.enc").exists()

    def test_nas_encrypted_without_identity_fails_closed(self, tmp_path):
        from camera_recording import _write_to_nas
        key = os.urandom(32)
        seg = tmp_path / "seg.mp4"
        seg.write_bytes(b"secret video")
        dest = tmp_path / "nas"
        with pytest.raises(CameraRecordingCryptoError):
            run(_write_to_nas(seg, {"path": str(dest)}, encrypted=True, footage_key=key))
        assert not dest.exists()

    def test_nas_creates_directory(self, tmp_path):
        from camera_recording import _write_to_nas
        seg = tmp_path / "seg.mp4"
        seg.write_bytes(b"data")
        dest = tmp_path / "deep" / "nested" / "dir"
        run(_write_to_nas(seg, {"path": str(dest)}, encrypted=False, footage_key=None))
        assert (dest / "seg.mp4").exists()


# ---------------------------------------------------------------------------
# Lifecycle
# ---------------------------------------------------------------------------

class TestLifecycle:
    def test_start_stop(self, tmp_path):
        mgr = make_manager(tmp_path)

        async def run_lifecycle():
            await mgr.start()
            assert len(mgr._tasks) == 3
            await mgr.stop()
            assert len(mgr._tasks) == 0

        run(run_lifecycle())

    def test_stop_cancels_tasks(self, tmp_path):
        mgr = make_manager(tmp_path)

        async def run_lifecycle():
            await mgr.start()
            tasks = list(mgr._tasks)
            await mgr.stop()
            for t in tasks:
                assert t.cancelled() or t.done()

        run(run_lifecycle())
