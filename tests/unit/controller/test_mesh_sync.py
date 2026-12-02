# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Integration tests for zero-cloud P2P Mesh Sync v2.

Covers:
- Home directory sync, excludes, permissions, tombstones, and conflict copies
- FastCDC content-defined chunking (prepend invariance)
- 3-node Vector Clock causality (`A -> B -> C` and concurrent `A || C`)
- Merkle bucket diffing (skipping in-sync folders, fetching only changed buckets)
- Stat-cache fast-path (`mtime_ns`, `inode`)
- Rename/move block reuse
- Multi-peer swarming across 3 nodes
- Non-materialized (on-demand) files, hydration, and dehydration
"""

from __future__ import annotations

import hashlib
import os
import random
import sys
from pathlib import Path
from typing import Any

from fastapi import FastAPI
from fastapi.testclient import TestClient

_CONTROLLER_DIR = str(Path(__file__).resolve().parents[3] / "controller")
if _CONTROLLER_DIR not in sys.path:
    sys.path.insert(0, _CONTROLLER_DIR)

import mesh_sync  # noqa: E402
from mesh_sync import MeshSyncManager, build_mesh_sync_router  # noqa: E402


def _wire_p2p_mesh(
    tmp_path: Path,
    node_ids: list[str],
    *,
    use_merkle: bool = False,
) -> tuple[dict[str, TestClient], dict[str, MeshSyncManager], dict[str, Path], list[tuple[str, str]]]:
    """Wire N nodes together over in-memory FastAPI TestClients."""
    clients: dict[str, TestClient] = {}
    managers: dict[str, MeshSyncManager] = {}
    homes: dict[str, Path] = {}
    http_log: list[tuple[str, str]] = []

    async def fetch_json(peer: str, folder_id: str) -> dict[str, Any]:
        url = f"/api/v1/mesh-sync/folders/{folder_id}/index"
        http_log.append((peer, url))
        resp = clients[peer].get(url)
        assert resp.status_code == 200
        return resp.json()

    async def fetch_merkle(peer: str, folder_id: str) -> dict[str, Any]:
        url = f"/api/v1/mesh-sync/folders/{folder_id}/merkle"
        http_log.append((peer, url))
        resp = clients[peer].get(url)
        assert resp.status_code == 200
        return resp.json()

    async def fetch_index(peer: str, folder_id: str, buckets: list[str] | None) -> dict[str, Any]:
        qs = f"?buckets={','.join(buckets)}" if buckets is not None else ""
        url = f"/api/v1/mesh-sync/folders/{folder_id}/index{qs}"
        http_log.append((peer, url))
        resp = clients[peer].get(url)
        assert resp.status_code == 200
        return resp.json()

    async def fetch_block(peer: str, folder_id: str, block_hash: str) -> bytes:
        url = f"/api/v1/mesh-sync/folders/{folder_id}/blocks/{block_hash}"
        http_log.append((peer, url))
        resp = clients[peer].get(url)
        assert resp.status_code == 200
        return resp.content

    for nid in node_ids:
        home = tmp_path / f"{nid}-home"
        home.mkdir(parents=True, exist_ok=True)
        homes[nid] = home
        mgr = MeshSyncManager(
            node_id=nid,
            state_path=tmp_path / f"state-{nid}.json",
            peer_fetch_json=fetch_json,
            peer_fetch_merkle=fetch_merkle if use_merkle else None,
            peer_fetch_index=fetch_index if use_merkle else None,
            peer_fetch_block=fetch_block,
        )
        managers[nid] = mgr
        app = FastAPI()
        app.include_router(build_mesh_sync_router(mgr))
        clients[nid] = TestClient(app)

    return clients, managers, homes, http_log


def _wire_p2p_pair(tmp_path: Path) -> tuple[TestClient, TestClient, Path, Path]:
    clients, _, homes, _ = _wire_p2p_mesh(tmp_path, ["workstation-a", "laptop-b"])
    return clients["workstation-a"], clients["laptop-b"], homes["workstation-a"], homes["laptop-b"]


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
    # 600 KiB file -> multiple FastCDC blocks
    big_data = (b"A" * 256 * 1024) + (b"B" * 256 * 1024) + (b"C" * 88 * 1024)
    (home_a / "big.bin").write_bytes(big_data)

    # 3. Sync Machine B from Machine A -> verify files, exclusions, and permissions.
    sync_b1 = client_b.post("/api/v1/mesh-sync/folders/home/sync", json={"peer": "workstation-a"})
    assert sync_b1.status_code == 200
    body_b1 = sync_b1.json()
    assert body_b1["applied_files"] == 3
    assert body_b1["blocks_fetched"] == 4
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


def test_fastcdc_prepend_invariance_reuses_downstream_chunks(tmp_path: Path) -> None:
    client_a, client_b, home_a, home_b = _wire_p2p_pair(tmp_path)
    chunk_size = 8192  # min=2048, avg=8192, max=16384
    payload = random.Random(42).randbytes(128 * 1024)
    (home_a / "stream.bin").write_bytes(payload)

    assert (
        client_a.post(
            "/api/v1/mesh-sync/folders",
            json={"folder_id": "cdc", "label": "CDC", "local_path": str(home_a), "chunk_size": chunk_size},
        ).status_code
        == 201
    )
    assert (
        client_b.post(
            "/api/v1/mesh-sync/folders",
            json={"folder_id": "cdc", "label": "CDC", "local_path": str(home_b), "chunk_size": chunk_size},
        ).status_code
        == 201
    )

    sync1 = client_b.post("/api/v1/mesh-sync/folders/cdc/sync", json={"peer": "workstation-a"})
    assert sync1.status_code == 200
    initial_blocks = sync1.json()["blocks_fetched"]
    assert initial_blocks >= 8
    assert (home_b / "stream.bin").read_bytes() == payload

    # Prepend 128 bytes at offset 0 -> FastCDC re-synchronizes and reuses most downstream blocks!
    prepended = b"PREPEND_HEADER__" * 8 + payload
    assert len(prepended) == len(payload) + 128
    (home_a / "stream.bin").write_bytes(prepended)

    idx_after = client_a.get("/api/v1/mesh-sync/folders/cdc/index").json()
    total_blocks_after = len(idx_after["entries"]["stream.bin"]["blocks"])

    sync2 = client_b.post("/api/v1/mesh-sync/folders/cdc/sync", json={"peer": "workstation-a"})
    assert sync2.status_code == 200
    fetched_after_prepend = sync2.json()["blocks_fetched"]
    assert 1 <= fetched_after_prepend < total_blocks_after
    assert fetched_after_prepend <= 3
    assert (home_b / "stream.bin").read_bytes() == prepended


def test_three_node_vector_clock_causality_and_conflict(tmp_path: Path) -> None:
    clients, _, homes, _ = _wire_p2p_mesh(tmp_path, ["node-a", "node-b", "node-c"])
    for nid in ("node-a", "node-b", "node-c"):
        assert (
            clients[nid]
            .post(
                "/api/v1/mesh-sync/folders",
                json={"folder_id": "docs", "label": "Docs", "local_path": str(homes[nid])},
            )
            .status_code
            == 201
        )

    # A creates -> B syncs & edits -> C syncs -> A syncs from C (A -> B -> C causal chain, 0 conflicts)
    (homes["node-a"] / "spec.md").write_text("v1 from A", encoding="utf-8")
    assert clients["node-b"].post("/api/v1/mesh-sync/folders/docs/sync", json={"peer": "node-a"}).json()["applied_files"] == 1

    (homes["node-b"] / "spec.md").write_text("v2 from B", encoding="utf-8")
    assert clients["node-c"].post("/api/v1/mesh-sync/folders/docs/sync", json={"peer": "node-b"}).json()["applied_files"] == 1

    sync_a_from_c = clients["node-a"].post("/api/v1/mesh-sync/folders/docs/sync", json={"peer": "node-c"}).json()
    assert sync_a_from_c["conflicts_detected"] == 0
    assert sync_a_from_c["applied_files"] == 1
    assert (homes["node-a"] / "spec.md").read_text(encoding="utf-8") == "v2 from B"

    # Concurrent edits on A and C (A || C) -> creates .ozma-conflict-* without data loss
    (homes["node-a"] / "spec.md").write_text("v3 from A", encoding="utf-8")
    (homes["node-c"] / "spec.md").write_text("v3 from C", encoding="utf-8")

    conflict_sync = clients["node-c"].post("/api/v1/mesh-sync/folders/docs/sync", json={"peer": "node-a"}).json()
    assert conflict_sync["conflicts_detected"] == 1
    assert (homes["node-c"] / "spec.md").read_text(encoding="utf-8") == "v3 from C"
    conflicts = clients["node-c"].get("/api/v1/mesh-sync/folders/docs/conflicts").json()["conflicts"]
    assert len(conflicts) == 1
    assert ".ozma-conflict-node-a-" in conflicts[0]["conflict_copy_path"]
    assert (homes["node-c"] / conflicts[0]["conflict_copy_path"]).read_text(encoding="utf-8") == "v3 from A"


def test_merkle_bucket_diffing_skips_insync_and_fetches_only_changed_bucket(tmp_path: Path) -> None:
    clients, _, homes, http_log = _wire_p2p_mesh(tmp_path, ["node-a", "node-b"], use_merkle=True)

    # Create 24 files across multiple Merkle buckets
    for i in range(24):
        (homes["node-a"] / f"file_{i:02d}.txt").write_text(f"initial-{i}", encoding="utf-8")

    for nid in ("node-a", "node-b"):
        assert (
            clients[nid]
            .post(
                "/api/v1/mesh-sync/folders",
                json={"folder_id": "merkle", "label": "Merkle", "local_path": str(homes[nid])},
            )
            .status_code
            == 201
        )

    # Initial sync brings B in sync with A
    s1 = clients["node-b"].post("/api/v1/mesh-sync/folders/merkle/sync", json={"peer": "node-a"}).json()
    assert s1["applied_files"] == 24

    # In-sync check: root hashes match -> 0 /index requests and 0 entries fetched!
    merkle_a = clients["node-a"].get("/api/v1/mesh-sync/folders/merkle/merkle").json()
    merkle_b = clients["node-b"].get("/api/v1/mesh-sync/folders/merkle/merkle").json()
    assert merkle_a["root_hash"] == merkle_b["root_hash"]

    http_log.clear()
    s2 = clients["node-b"].post("/api/v1/mesh-sync/folders/merkle/sync", json={"peer": "node-a"}).json()
    assert s2["entries_fetched"] == 0
    assert s2["applied_files"] == 0
    assert any("/merkle" in url for _, url in http_log)
    assert not any("/index" in url for _, url in http_log)

    # Change 1 file on A -> B only requests 1 bucket from /index?buckets=<b_id>
    (homes["node-a"] / "file_00.txt").write_text("updated-0", encoding="utf-8")
    http_log.clear()
    s3 = clients["node-b"].post("/api/v1/mesh-sync/folders/merkle/sync", json={"peer": "node-a"}).json()
    assert s3["applied_files"] == 1
    assert 1 <= s3["entries_fetched"] < 24
    index_calls = [url for _, url in http_log if "/index" in url]
    assert len(index_calls) == 1
    assert "?buckets=" in index_calls[0]
    requested_buckets = index_calls[0].split("?buckets=")[1].split(",")
    assert len(requested_buckets) == 1
    assert (homes["node-b"] / "file_00.txt").read_text(encoding="utf-8") == "updated-0"


def test_stat_cache_fast_path_skips_unchanged_files(tmp_path: Path, monkeypatch: Any) -> None:
    _, managers, homes, _ = _wire_p2p_mesh(tmp_path, ["node-a"])
    mgr = managers["node-a"]
    f = homes["node-a"] / "cached.txt"
    f.write_text("hello stat cache", encoding="utf-8")

    chunk_calls = 0
    orig_chunk = mesh_sync._chunk_file

    def counting_chunk(path: Path, chunk_size: int) -> tuple[str, list[str], dict[str, bytes]]:
        nonlocal chunk_calls
        chunk_calls += 1
        return orig_chunk(path, chunk_size)

    monkeypatch.setattr(mesh_sync, "_chunk_file", counting_chunk)

    mgr.create_folder(folder_id="fast", label="Fast", local_path=str(homes["node-a"]))
    assert chunk_calls == 1

    # Second scan with unchanged file must hit stat-cache and NOT re-chunk
    mgr.scan_folder("fast")
    assert chunk_calls == 1

    # Modifying the file updates mtime_ns/size and triggers re-chunking
    f.write_text("hello stat cache modified!", encoding="utf-8")
    mgr.scan_folder("fast")
    assert chunk_calls == 2


def test_rename_move_reuses_existing_blocks(tmp_path: Path) -> None:
    clients, _, homes, _ = _wire_p2p_mesh(tmp_path, ["node-a", "node-b"])
    data = random.Random(7).randbytes(64 * 1024)
    (homes["node-a"] / "original.bin").write_bytes(data)

    for nid in ("node-a", "node-b"):
        clients[nid].post(
            "/api/v1/mesh-sync/folders",
            json={"folder_id": "ren", "label": "Ren", "local_path": str(homes[nid]), "chunk_size": 8192},
        )

    s1 = clients["node-b"].post("/api/v1/mesh-sync/folders/ren/sync", json={"peer": "node-a"}).json()
    assert s1["blocks_fetched"] > 0

    # Rename on A -> B deletes original.bin and writes moved/renamed.bin with 0 block fetches!
    (homes["node-a"] / "moved").mkdir()
    (homes["node-a"] / "original.bin").rename(homes["node-a"] / "moved" / "renamed.bin")

    s2 = clients["node-b"].post("/api/v1/mesh-sync/folders/ren/sync", json={"peer": "node-a"}).json()
    assert s2["deleted_files"] == 1
    assert s2["applied_files"] == 1
    assert s2["blocks_fetched"] == 0
    assert not (homes["node-b"] / "original.bin").exists()
    assert (homes["node-b"] / "moved" / "renamed.bin").read_bytes() == data


def test_multi_peer_swarming_pulls_blocks_across_nodes(tmp_path: Path) -> None:
    clients, _, homes, _ = _wire_p2p_mesh(tmp_path, ["node-a", "node-b", "node-c"])
    payload = random.Random(99).randbytes(128 * 1024)
    (homes["node-a"] / "swarm.bin").write_bytes(payload)

    for nid in ("node-a", "node-b", "node-c"):
        clients[nid].post(
            "/api/v1/mesh-sync/folders",
            json={
                "folder_id": "swarm",
                "label": "Swarm",
                "local_path": str(homes[nid]),
                "chunk_size": 8192,
                "peers": [p for p in ("node-a", "node-b", "node-c") if p != nid],
            },
        )

    # Node B syncs from Node A first so both A and B hold all blocks
    assert clients["node-b"].post("/api/v1/mesh-sync/folders/swarm/sync", json={"peer": "node-a"}).status_code == 200

    # Node C swarms from both A and B -> blocks are pulled across both peers!
    swarm_resp = clients["node-c"].post(
        "/api/v1/mesh-sync/folders/swarm/swarm",
        json={"peers": ["node-a", "node-b"]},
    )
    assert swarm_resp.status_code == 200
    body = swarm_resp.json()
    assert body["applied_files"] == 1
    assert body["blocks_fetched"] >= 8
    assert body["blocks_per_peer"]["node-a"] > 0
    assert body["blocks_per_peer"]["node-b"] > 0
    assert (homes["node-c"] / "swarm.bin").read_bytes() == payload


def test_non_materialized_on_demand_read_hydrate_and_dehydrate(tmp_path: Path) -> None:
    clients, managers, homes, _ = _wire_p2p_mesh(tmp_path, ["node-a", "node-b"])
    secret_bytes = random.Random(123).randbytes(32 * 1024)
    (homes["node-a"] / "remote-only.bin").write_bytes(secret_bytes)

    assert (
        clients["node-a"]
        .post(
            "/api/v1/mesh-sync/folders",
            json={"folder_id": "virt", "label": "Virt", "local_path": str(homes["node-a"]), "chunk_size": 8192},
        )
        .status_code
        == 201
    )
    assert (
        clients["node-b"]
        .post(
            "/api/v1/mesh-sync/folders",
            json={
                "folder_id": "virt",
                "label": "Virt",
                "local_path": str(homes["node-b"]),
                "chunk_size": 8192,
                "materialize_on_sync": False,
                "peers": ["node-a"],
            },
        )
        .status_code
        == 201
    )

    # 1. Sync with materialize_on_sync=False -> 0 blocks fetched, 0 local blocks, 0 bytes on disk
    sync_resp = clients["node-b"].post("/api/v1/mesh-sync/folders/virt/sync", json={"peer": "node-a"}).json()
    assert sync_resp["applied_files"] == 1
    assert sync_resp["blocks_fetched"] == 0
    assert not (homes["node-b"] / "remote-only.bin").exists()
    assert len(managers["node-b"]._blocks["virt"]) == 0

    idx_b = clients["node-b"].get("/api/v1/mesh-sync/folders/virt/index").json()
    assert idx_b["entries"]["remote-only.bin"]["materialized"] is False
    assert idx_b["entries"]["remote-only.bin"]["deleted"] is False

    # 2. On-demand read streams blocks from A while keeping 0 local blocks allocated on B
    read_resp = clients["node-b"].get("/api/v1/mesh-sync/folders/virt/files", params={"path": "remote-only.bin"})
    assert read_resp.status_code == 200
    assert read_resp.content == secret_bytes
    assert not (homes["node-b"] / "remote-only.bin").exists()
    assert len(managers["node-b"]._blocks["virt"]) == 0

    # 3. Read with hydrate=true materializes it locally
    hydrate_resp = clients["node-b"].get(
        "/api/v1/mesh-sync/folders/virt/files",
        params={"path": "remote-only.bin", "hydrate": "true"},
    )
    assert hydrate_resp.status_code == 200
    assert hydrate_resp.content == secret_bytes
    assert (homes["node-b"] / "remote-only.bin").read_bytes() == secret_bytes
    assert len(managers["node-b"]._blocks["virt"]) > 0
    assert managers["node-b"]._indices["virt"]["remote-only.bin"].materialized is True

    # 4. Dehydrate evicts local file and blocks back to 0 without losing it from index
    dehydrate_resp = clients["node-b"].post(
        "/api/v1/mesh-sync/folders/virt/dehydrate",
        json={"path": "remote-only.bin"},
    )
    assert dehydrate_resp.status_code == 200
    assert dehydrate_resp.json()["materialized"] is False
    assert dehydrate_resp.json()["evicted_blocks"] > 0
    assert not (homes["node-b"] / "remote-only.bin").exists()
    assert len(managers["node-b"]._blocks["virt"]) == 0

    idx_after = clients["node-b"].get("/api/v1/mesh-sync/folders/virt/index").json()
    assert "remote-only.bin" in idx_after["entries"]
    assert idx_after["entries"]["remote-only.bin"]["deleted"] is False
    assert idx_after["entries"]["remote-only.bin"]["materialized"] is False


def test_semantic_classification_git_lfs_large_ref_build_and_hot_workspace(tmp_path: Path) -> None:
    _, managers, homes, _ = _wire_p2p_mesh(tmp_path, ["node-a"])
    root = homes["node-a"]

    # Git repo metadata
    git_dir = root / "repo" / ".git"
    git_dir.mkdir(parents=True)
    (git_dir / "HEAD").write_text("ref: refs/heads/main\n", encoding="utf-8")
    (git_dir / "config").write_text(
        '[core]\n\tbare = false\n[remote "origin"]\n\turl = https://github.com/ozma/ozma.git\n',
        encoding="utf-8",
    )

    # Git LFS pointer
    lfs_oid = "sha256:" + ("a" * 64)
    (root / "repo" / "weights.bin").write_text(
        f"version https://git-lfs.github.com/spec/v1\noid {lfs_oid}\nsize 4294967296\n",
        encoding="utf-8",
    )

    # Large reference (.gguf)
    (root / "models").mkdir()
    (root / "models" / "qwen.gguf").write_bytes(b"GGUF" + b"\x00" * 128)

    # Build artifact
    (root / "target" / "debug").mkdir(parents=True)
    (root / "target" / "debug" / "ozma-node").write_bytes(b"\x7fELF")

    # Hot workspace
    (root / "notes.txt").write_text("daily standup notes", encoding="utf-8")

    mgr = managers["node-a"]
    mgr.create_folder(folder_id="sem", label="Semantic", local_path=str(root))
    idx = mgr.get_index("sem")["entries"]

    assert idx["repo/.git/HEAD"]["file_class"] == "git_repo"
    assert idx["repo/.git/HEAD"]["git_head"] == "ref: refs/heads/main"
    assert idx["repo/.git/HEAD"]["git_remote"] == "https://github.com/ozma/ozma.git"
    assert idx["repo/.git/config"]["file_class"] == "git_repo"
    assert idx["repo/.git/config"]["git_remote"] == "https://github.com/ozma/ozma.git"

    assert idx["repo/weights.bin"]["file_class"] == "git_lfs_pointer"
    assert idx["repo/weights.bin"]["lfs_oid"] == lfs_oid

    assert idx["models/qwen.gguf"]["file_class"] == "large_reference"
    assert idx["target/debug/ozma-node"]["file_class"] == "build_artifact"
    assert idx["notes.txt"]["file_class"] == "hot_workspace"


def test_semantic_auto_policy_skips_large_ref_and_public_hash_while_materializing_hot_workspace(
    tmp_path: Path,
) -> None:
    clients, managers, homes, _ = _wire_p2p_mesh(tmp_path, ["node-a", "node-b"])

    notes_bytes = b"hot workspace notes"
    gguf_bytes = b"GGUF" + random.Random(11).randbytes(24 * 1024)
    public_bytes = b"PUBLIC_DATASET_" + random.Random(22).randbytes(24 * 1024)
    public_sha = hashlib.sha256(public_bytes).hexdigest()

    (homes["node-a"] / "notes.txt").write_bytes(notes_bytes)
    (homes["node-a"] / "models").mkdir()
    (homes["node-a"] / "models" / "model.gguf").write_bytes(gguf_bytes)
    (homes["node-a"] / "assets").mkdir()
    (homes["node-a"] / "assets" / "dataset.bin").write_bytes(public_bytes)

    assert (
        clients["node-a"]
        .post(
            "/api/v1/mesh-sync/public-hashes",
            json={
                "sha256": public_sha,
                "urls": ["https://mirror.example.org/dataset.bin"],
                "label": "dataset",
                "size": len(public_bytes),
            },
        )
        .status_code
        == 201
    )
    assert (
        clients["node-a"]
        .post(
            "/api/v1/mesh-sync/folders",
            json={
                "folder_id": "auto",
                "label": "Auto",
                "local_path": str(homes["node-a"]),
                "chunk_size": 8192,
            },
        )
        .status_code
        == 201
    )
    assert (
        clients["node-b"]
        .post(
            "/api/v1/mesh-sync/folders",
            json={
                "folder_id": "auto",
                "label": "Auto",
                "local_path": str(homes["node-b"]),
                "chunk_size": 8192,
                "materialize_on_sync": True,
                "semantic_auto_policy": True,
                "peers": ["node-a"],
            },
        )
        .status_code
        == 201
    )

    sync_resp = clients["node-b"].post("/api/v1/mesh-sync/folders/auto/sync", json={"peer": "node-a"})
    assert sync_resp.status_code == 200
    body = sync_resp.json()
    assert body["applied_files"] == 3
    # Only notes.txt (1 block) should be fetched; .gguf and public_hash_asset stay non-materialized!
    assert body["blocks_fetched"] == 1
    assert len(managers["node-b"]._blocks["auto"]) == 1

    assert (homes["node-b"] / "notes.txt").read_bytes() == notes_bytes
    assert not (homes["node-b"] / "models" / "model.gguf").exists()
    assert not (homes["node-b"] / "assets" / "dataset.bin").exists()

    idx_b = clients["node-b"].get("/api/v1/mesh-sync/folders/auto/index").json()["entries"]
    assert idx_b["notes.txt"]["materialized"] is True
    assert idx_b["notes.txt"]["file_class"] == "hot_workspace"
    assert idx_b["models/model.gguf"]["materialized"] is False
    assert idx_b["models/model.gguf"]["file_class"] == "large_reference"
    assert idx_b["assets/dataset.bin"]["materialized"] is False
    assert idx_b["assets/dataset.bin"]["file_class"] == "public_hash_asset"


def test_public_hash_asset_reads_from_public_mirror_and_rejects_tampered_bytes(
    tmp_path: Path,
) -> None:
    clients, managers, homes, http_log = _wire_p2p_mesh(tmp_path, ["node-a", "node-b"])

    asset_bytes = b"VERIFIED_PUBLIC_WEIGHTS_" + random.Random(77).randbytes(32 * 1024)
    asset_sha = hashlib.sha256(asset_bytes).hexdigest()
    mirror_url = "https://cdn.example.org/weights/v1.bin"
    (homes["node-a"] / "weights.bin").write_bytes(asset_bytes)

    public_calls: list[tuple[list[str], str]] = []
    mirror_mode = "valid"

    async def fake_public_fetch(urls: list[str], expected_sha256: str) -> bytes:
        public_calls.append((list(urls), expected_sha256))
        if mirror_mode == "valid":
            return asset_bytes
        if mirror_mode == "tampered":
            return b"TAMPERED_MALICIOUS_PAYLOAD"
        raise RuntimeError("mirror temporarily unreachable")

    managers["node-b"]._public_fetch_bytes = fake_public_fetch

    for nid in ("node-a", "node-b"):
        reg = clients[nid].post(
            "/api/v1/mesh-sync/public-hashes",
            json={"sha256": asset_sha, "urls": [mirror_url], "label": "weights"},
        )
        assert reg.status_code == 201
        listed = clients[nid].get("/api/v1/mesh-sync/public-hashes")
        assert listed.status_code == 200
        assert any(e["sha256"] == asset_sha for e in listed.json()["entries"])

    assert (
        clients["node-a"]
        .post(
            "/api/v1/mesh-sync/folders",
            json={"folder_id": "pub", "label": "Pub", "local_path": str(homes["node-a"]), "chunk_size": 8192},
        )
        .status_code
        == 201
    )
    assert (
        clients["node-b"]
        .post(
            "/api/v1/mesh-sync/folders",
            json={
                "folder_id": "pub",
                "label": "Pub",
                "local_path": str(homes["node-b"]),
                "chunk_size": 8192,
                "materialize_on_sync": True,
                "semantic_auto_policy": True,
                "peers": ["node-a"],
            },
        )
        .status_code
        == 201
    )

    sync_resp = clients["node-b"].post("/api/v1/mesh-sync/folders/pub/sync", json={"peer": "node-a"})
    assert sync_resp.status_code == 200
    assert sync_resp.json()["blocks_fetched"] == 0

    # 1. Read via public mirror -> 200 OK, 0 peer block fetches!
    http_log.clear()
    read_ok = clients["node-b"].get("/api/v1/mesh-sync/folders/pub/files", params={"path": "weights.bin"})
    assert read_ok.status_code == 200
    assert read_ok.content == asset_bytes
    assert len(public_calls) == 1
    assert public_calls[0] == ([mirror_url], asset_sha)
    assert not any("/blocks/" in url for _, url in http_log)

    # 2. Tampered mirror bytes -> rejected with 502 and 0 peer block fetches!
    mirror_mode = "tampered"
    http_log.clear()
    read_tampered = clients["node-b"].get(
        "/api/v1/mesh-sync/folders/pub/files", params={"path": "weights.bin"}
    )
    assert read_tampered.status_code == 502
    assert read_tampered.json()["detail"]["code"] == "mesh_sync.public_hash_mismatch"
    assert not any("/blocks/" in url for _, url in http_log)

    # 3. Mirror unreachable -> falls back cleanly to mesh peer blocks
    mirror_mode = "error"
    http_log.clear()
    read_fallback = clients["node-b"].get(
        "/api/v1/mesh-sync/folders/pub/files", params={"path": "weights.bin"}
    )
    assert read_fallback.status_code == 200
    assert read_fallback.content == asset_bytes
    assert any("/blocks/" in url for _, url in http_log)
