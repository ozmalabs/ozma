# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Integration tests for zero-cloud P2P Mesh Sync (home directory, block delta, tombstones, conflicts)."""

from __future__ import annotations

import os
import sys
from pathlib import Path

from fastapi import FastAPI
from fastapi.testclient import TestClient

_CONTROLLER_DIR = str(Path(__file__).resolve().parents[3] / "controller")
if _CONTROLLER_DIR not in sys.path:
    sys.path.insert(0, _CONTROLLER_DIR)

from mesh_sync import MeshSyncManager, build_mesh_sync_router  # noqa: E402


def _wire_p2p_pair(tmp_path: Path) -> tuple[TestClient, TestClient, Path, Path]:
    home_a = tmp_path / "machine-a-home"
    home_b = tmp_path / "machine-b-home"
    home_a.mkdir()
    home_b.mkdir()

    clients: dict[str, TestClient] = {}

    async def fetch_json(peer: str, folder_id: str) -> dict:
        resp = clients[peer].get(f"/api/v1/mesh-sync/folders/{folder_id}/index")
        assert resp.status_code == 200
        return resp.json()

    async def fetch_block(peer: str, folder_id: str, block_hash: str) -> bytes:
        resp = clients[peer].get(f"/api/v1/mesh-sync/folders/{folder_id}/blocks/{block_hash}")
        assert resp.status_code == 200
        return resp.content

    mgr_a = MeshSyncManager(
        node_id="workstation-a",
        state_path=tmp_path / "state-a.json",
        peer_fetch_json=fetch_json,
        peer_fetch_block=fetch_block,
    )
    mgr_b = MeshSyncManager(
        node_id="laptop-b",
        state_path=tmp_path / "state-b.json",
        peer_fetch_json=fetch_json,
        peer_fetch_block=fetch_block,
    )

    app_a = FastAPI()
    app_a.include_router(build_mesh_sync_router(mgr_a))
    app_b = FastAPI()
    app_b.include_router(build_mesh_sync_router(mgr_b))

    clients["workstation-a"] = TestClient(app_a)
    clients["laptop-b"] = TestClient(app_b)
    return clients["workstation-a"], clients["laptop-b"], home_a, home_b


def test_zero_cloud_home_directory_sync_delta_and_tombstones(tmp_path: Path) -> None:
    client_a, client_b, home_a, home_b = _wire_p2p_pair(tmp_path)

    # 1. Configure synchronized home directory on both machines (zero cloud).
    assert (
        client_a.post(
            "/api/v1/mesh-sync/home",
            json={"folder_id": "home", "home_path": str(home_a), "peers": ["laptop-b"]},
        ).status_code
        == 201
    )
    assert (
        client_b.post(
            "/api/v1/mesh-sync/home",
            json={"folder_id": "home", "home_path": str(home_b), "peers": ["workstation-a"]},
        ).status_code
        == 201
    )

    # 2. Populate Machine A's home directory, including excluded .cache and an executable script.
    (home_a / ".cache").mkdir()
    (home_a / ".cache" / "ignored.bin").write_bytes(b"should-not-sync")
    (home_a / "Documents").mkdir()
    (home_a / "Documents" / "notes.txt").write_text("hello from workstation-a", encoding="utf-8")
    script = home_a / "bin" / "hello.sh"
    script.parent.mkdir()
    script.write_text("#!/bin/sh\necho hi\n", encoding="utf-8")
    os.chmod(script, 0o755)
    # 600 KiB file -> multiple 256 KiB blocks
    big_data = (b"A" * 256 * 1024) + (b"B" * 256 * 1024) + (b"C" * 88 * 1024)
    (home_a / "big.bin").write_bytes(big_data)

    # 3. Sync Machine B from Machine A -> verify files, exclusions, and permissions.
    sync_b1 = client_b.post("/api/v1/mesh-sync/folders/home/sync", json={"peer": "workstation-a"})
    assert sync_b1.status_code == 200
    body_b1 = sync_b1.json()
    assert body_b1["applied_files"] == 3
    assert body_b1["blocks_fetched"] == 5
    assert not (home_b / ".cache" / "ignored.bin").exists()
    assert (home_b / "Documents" / "notes.txt").read_text(encoding="utf-8") == "hello from workstation-a"
    assert ((home_b / "bin" / "hello.sh").stat().st_mode & 0o111) != 0
    assert (home_b / "big.bin").read_bytes() == big_data

    # 4. Edit only the tail chunk of big.bin on Machine A -> Machine B fetches only the 1 changed block!
    edited_big = (b"A" * 256 * 1024) + (b"B" * 256 * 1024) + (b"Z" * 88 * 1024)
    (home_a / "big.bin").write_bytes(edited_big)
    sync_b2 = client_b.post("/api/v1/mesh-sync/folders/home/sync", json={"peer": "workstation-a"})
    assert sync_b2.status_code == 200
    assert sync_b2.json()["blocks_fetched"] == 1
    assert (home_b / "big.bin").read_bytes() == edited_big

    # 5. Delete notes.txt on Machine A -> tombstone propagates to Machine B.
    (home_a / "Documents" / "notes.txt").unlink()
    sync_b3 = client_b.post("/api/v1/mesh-sync/folders/home/sync", json={"peer": "workstation-a"})
    assert sync_b3.status_code == 200
    assert sync_b3.json()["deleted_files"] == 1
    assert not (home_b / "Documents" / "notes.txt").exists()


def test_concurrent_edit_creates_conflict_copy_without_data_loss(tmp_path: Path) -> None:
    client_a, client_b, home_a, home_b = _wire_p2p_pair(tmp_path)

    (home_a / "shared.txt").write_text("version from A", encoding="utf-8")
    (home_b / "shared.txt").write_text("version from B", encoding="utf-8")

    assert (
        client_a.post(
            "/api/v1/mesh-sync/folders",
            json={"folder_id": "proj", "label": "Proj", "local_path": str(home_a)},
        ).status_code
        == 201
    )
    assert (
        client_b.post(
            "/api/v1/mesh-sync/folders",
            json={"folder_id": "proj", "label": "Proj", "local_path": str(home_b)},
        ).status_code
        == 201
    )

    sync_resp = client_b.post("/api/v1/mesh-sync/folders/proj/sync", json={"peer": "workstation-a"})
    assert sync_resp.status_code == 200
    assert sync_resp.json()["conflicts_detected"] == 1
    assert (home_b / "shared.txt").read_text(encoding="utf-8") == "version from B"

    conflicts = client_b.get("/api/v1/mesh-sync/folders/proj/conflicts").json()["conflicts"]
    assert len(conflicts) == 1
    conflict_copy = home_b / conflicts[0]["conflict_copy_path"]
    assert conflict_copy.read_text(encoding="utf-8") == "version from A"
