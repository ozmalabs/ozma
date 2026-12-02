# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Unit and FastAPI integration tests for Ozma Cloud Drive."""

from __future__ import annotations

import hashlib
import sys
from pathlib import Path

from fastapi import FastAPI
from fastapi.testclient import TestClient

_CONTROLLER_DIR = str(Path(__file__).resolve().parents[3] / "controller")
if _CONTROLLER_DIR not in sys.path:
    sys.path.insert(0, _CONTROLLER_DIR)

from cloud_drive import CloudDriveManager, build_cloud_drive_router  # noqa: E402
from connect import OzmaConnect  # noqa: E402


class FakeClock:
    def __init__(self, initial: float = 1_700_000_000.0) -> None:
        self.now = initial

    def __call__(self) -> float:
        return self.now

    def advance(self, seconds: float) -> None:
        self.now += seconds


def _make_client(
    tmp_path: Path,
    *,
    clock: FakeClock | None = None,
    rclone_calls: list[list[str]] | None = None,
    rclone_rc: int = 0,
) -> tuple[TestClient, CloudDriveManager]:
    calls = rclone_calls if rclone_calls is not None else []

    async def fake_exec_rclone(args: list[str]) -> tuple[int, str, str]:
        calls.append(args)
        if rclone_rc != 0:
            return rclone_rc, "", "mock rclone error"
        return 0, "ok", ""

    mgr = CloudDriveManager(
        state_path=tmp_path / "cloud_drive_state.json",
        exec_rclone=fake_exec_rclone,
        now_fn=clock or FakeClock(),
    )
    app = FastAPI()
    app.include_router(build_cloud_drive_router(mgr))
    return TestClient(app), mgr


def test_drive_crud_file_roundtrip_and_share_lifecycle(tmp_path: Path) -> None:
    clock = FakeClock()
    client, _ = _make_client(tmp_path, clock=clock)
    drive_dir = tmp_path / "work-docs"

    create_resp = client.post(
        "/api/v1/cloud-drive/drives",
        json={
            "drive_id": "work-docs",
            "name": "Work Docs",
            "kind": "mesh",
            "local_path": str(drive_dir),
            "peers": ["milkv-duo-s-01", "pixel-9-pro"],
        },
    )
    assert create_resp.status_code == 201
    assert create_resp.json()["kind"] == "mesh"

    payload = b"hello ozma cloud drive"
    put_resp = client.put(
        "/api/v1/cloud-drive/drives/work-docs/files",
        params={"path": "notes/todo.txt"},
        content=payload,
    )
    assert put_resp.status_code == 200
    assert put_resp.json()["sha256"] == hashlib.sha256(payload).hexdigest()

    list_resp = client.get("/api/v1/cloud-drive/drives/work-docs/files", params={"path": "notes"})
    assert list_resp.status_code == 200
    entries = list_resp.json()["entries"]
    assert len(entries) == 1
    assert entries[0]["name"] == "todo.txt"
    assert entries[0]["sha256"] == hashlib.sha256(payload).hexdigest()

    dl_resp = client.get(
        "/api/v1/cloud-drive/drives/work-docs/download",
        params={"path": "notes/todo.txt"},
    )
    assert dl_resp.status_code == 200
    assert dl_resp.content == payload

    sync_resp = client.post("/api/v1/cloud-drive/drives/work-docs/sync")
    assert sync_resp.status_code == 200
    assert sync_resp.json()["files_synced"] == 1
    assert sync_resp.json()["peers"] == ["milkv-duo-s-01", "pixel-9-pro"]

    share_resp = client.post(
        "/api/v1/cloud-drive/drives/work-docs/share",
        json={"path": "notes/todo.txt", "ttl_seconds": 60},
    )
    assert share_resp.status_code == 201
    token = share_resp.json()["token"]

    shared_dl = client.get(f"/api/v1/cloud-drive/shares/{token}")
    assert shared_dl.status_code == 200
    assert shared_dl.content == payload

    clock.advance(61.0)
    expired_dl = client.get(f"/api/v1/cloud-drive/shares/{token}")
    assert expired_dl.status_code == 410

    del_file = client.delete(
        "/api/v1/cloud-drive/drives/work-docs/files",
        params={"path": "notes/todo.txt"},
    )
    assert del_file.status_code == 200

    del_drive = client.delete("/api/v1/cloud-drive/drives/work-docs")
    assert del_drive.status_code == 200
    assert client.get("/api/v1/cloud-drive/drives").json()["drives"] == []


def test_rclone_drive_sync_and_failure_status(tmp_path: Path) -> None:
    calls: list[list[str]] = []
    client, _ = _make_client(tmp_path, rclone_calls=calls)
    onedrive_dir = tmp_path / "onedrive"
    onedrive_dir.mkdir()
    (onedrive_dir / "report.pdf").write_bytes(b"%PDF-1.4")

    resp = client.post(
        "/api/v1/cloud-drive/drives",
        json={
            "drive_id": "onedrive-main",
            "name": "OneDrive",
            "kind": "rclone",
            "local_path": str(onedrive_dir),
            "remote": "onedrive:OzmaSync",
            "sync_mode": "bidirectional",
        },
    )
    assert resp.status_code == 201

    sync_resp = client.post("/api/v1/cloud-drive/drives/onedrive-main/sync")
    assert sync_resp.status_code == 200
    assert sync_resp.json()["files_synced"] == 1
    assert calls[0][:3] == ["bisync", str(onedrive_dir.resolve()), "onedrive:OzmaSync"]

    fail_client, _ = _make_client(tmp_path / "fail", rclone_rc=1)
    fail_dir = tmp_path / "fail" / "dropbox"
    assert (
        fail_client.post(
            "/api/v1/cloud-drive/drives",
            json={
                "drive_id": "dropbox-main",
                "name": "Dropbox",
                "kind": "rclone",
                "local_path": str(fail_dir),
                "remote": "dropbox:Apps",
                "sync_mode": "upload",
            },
        ).status_code
        == 201
    )
    fail_sync = fail_client.post("/api/v1/cloud-drive/drives/dropbox-main/sync")
    assert fail_sync.status_code == 502
    assert fail_client.get("/api/v1/cloud-drive/drives/dropbox-main").json()["last_status"] == "error"


def test_rejects_denied_roots_and_path_traversal(tmp_path: Path) -> None:
    client, _ = _make_client(tmp_path)

    bad_root = client.post(
        "/api/v1/cloud-drive/drives",
        json={
            "drive_id": "etc-bad",
            "name": "Bad",
            "kind": "local",
            "local_path": "/etc",
        },
    )
    assert bad_root.status_code == 400

    assert (
        client.post(
            "/api/v1/cloud-drive/drives",
            json={
                "drive_id": "safe",
                "name": "Safe",
                "kind": "local",
                "local_path": str(tmp_path / "safe"),
            },
        ).status_code
        == 201
    )

    traversal = client.put(
        "/api/v1/cloud-drive/drives/safe/files",
        params={"path": "../../etc/passwd"},
        content=b"nope",
    )
    assert traversal.status_code == 400


class _FakeConnectBackend:
    """In-memory fake Ozma Connect cloud storage backend wired to OzmaConnect._api_request."""

    def __init__(self, *, quota_bytes: int = 10 * 1024 * 1024) -> None:
        self.quota_bytes = quota_bytes
        self.objects: dict[str, dict] = {}

    async def handle_request(
        self,
        method: str,
        path: str,
        body: dict | None = None,
        token: str | None = None,
        retry_401: bool = True,
    ) -> dict | None:
        del token, retry_401
        if method == "GET" and path == "/storage/quota":
            used = sum(int(item["size"]) for item in self.objects.values())
            return {
                "ok": True,
                "tier": "pro",
                "quota_bytes": self.quota_bytes,
                "used_bytes": used,
                "remaining_bytes": max(0, self.quota_bytes - used),
                "object_count": len(self.objects),
            }
        if method == "GET" and path.startswith("/storage/objects?"):
            from urllib.parse import parse_qs, urlparse

            qs = parse_qs(urlparse(path).query)
            prefix = (qs.get("prefix") or [""])[0]
            items = [
                {
                    "key": k,
                    "size": v["size"],
                    "sha256": v["sha256"],
                    "encrypted": v["encrypted"],
                }
                for k, v in sorted(self.objects.items())
                if k.startswith(prefix)
            ]
            return {"ok": True, "objects": items}
        if method == "POST" and path == "/storage/objects":
            assert body is not None
            key = body["key"]
            self.objects[key] = {
                "key": key,
                "size": body["size"],
                "sha256": body["sha256"],
                "encrypted": body["encrypted"],
                "data_b64": body["data_b64"],
            }
            return {"ok": True, "key": key, "sha256": body["sha256"], "size": body["size"]}
        if method == "GET" and path.startswith("/storage/objects/"):
            from urllib.parse import unquote

            key = unquote(path[len("/storage/objects/") :])
            return self.objects.get(key)
        if method == "DELETE" and path.startswith("/storage/objects/"):
            from urllib.parse import unquote

            key = unquote(path[len("/storage/objects/") :])
            existed = key in self.objects
            self.objects.pop(key, None)
            return {"ok": existed}
        if method == "POST" and path == "/storage/presign":
            assert body is not None
            return {
                "ok": True,
                "url": f"https://connect.ozma.dev/dl/{body['key']}?ttl={body['ttl_seconds']}",
                "expires_in": body["ttl_seconds"],
            }
        return None


async def test_ozma_connect_cloud_storage_client_roundtrip() -> None:
    backend = _FakeConnectBackend()
    connect = OzmaConnect(api_base="https://connect.test")
    connect._authenticated = True
    connect._token = "test-jwt"
    connect._api_request = backend.handle_request  # type: ignore[method-assign]

    up = await connect.upload_storage_object(
        "drives/work/readme.txt",
        b"connect storage payload",
        passphrase="correct-horse-battery-staple",
    )
    assert up is not None and up["ok"] is True

    quota = await connect.get_storage_quota()
    assert quota is not None
    assert quota["object_count"] == 1
    assert quota["used_bytes"] == len(b"connect storage payload")

    listed = await connect.list_storage_objects(prefix="drives/work/")
    assert len(listed) == 1
    assert listed[0]["key"] == "drives/work/readme.txt"

    downloaded = await connect.download_storage_object(
        "drives/work/readme.txt",
        passphrase="correct-horse-battery-staple",
    )
    assert downloaded == b"connect storage payload"

    presigned = await connect.create_storage_presigned_url("drives/work/readme.txt", ttl_seconds=600)
    assert presigned is not None and "ttl=600" in presigned["url"]

    assert await connect.delete_storage_object("drives/work/readme.txt") is True
    assert await connect.list_storage_objects(prefix="drives/work/") == []


def test_ozma_connect_cloud_drive_bidirectional_sync_and_quota(tmp_path: Path) -> None:
    import base64

    backend = _FakeConnectBackend()
    remote_bytes = b"from-another-device"
    backend.objects["drives/sync-box/remote.txt"] = {
        "key": "drives/sync-box/remote.txt",
        "size": len(remote_bytes),
        "sha256": hashlib.sha256(remote_bytes).hexdigest(),
        "encrypted": False,
        "data_b64": base64.b64encode(remote_bytes).decode(),
    }

    connect = OzmaConnect(api_base="https://connect.test")
    connect._authenticated = True
    connect._token = "test-jwt"
    connect._api_request = backend.handle_request  # type: ignore[method-assign]

    mgr = CloudDriveManager(
        state_path=tmp_path / "cloud_drive_state.json",
        connect_client=connect,
    )
    app = FastAPI()
    app.include_router(build_cloud_drive_router(mgr))
    client = TestClient(app)

    local_dir = tmp_path / "sync-box"
    local_dir.mkdir()
    (local_dir / "local.txt").write_bytes(b"from-local-node")

    create_resp = client.post(
        "/api/v1/cloud-drive/drives",
        json={
            "drive_id": "sync-box",
            "name": "Connect Sync Box",
            "kind": "ozma_connect",
            "local_path": str(local_dir),
            "remote": "drives/sync-box",
            "sync_mode": "bidirectional",
        },
    )
    assert create_resp.status_code == 201

    sync_resp = client.post("/api/v1/cloud-drive/drives/sync-box/sync")
    assert sync_resp.status_code == 200
    body = sync_resp.json()
    assert body["uploaded"] == 1
    assert body["downloaded"] == 1
    assert body["files_synced"] == 2
    assert (local_dir / "remote.txt").read_bytes() == remote_bytes
    assert "drives/sync-box/local.txt" in backend.objects

    quota_resp = client.get("/api/v1/cloud-drive/connect/quota")
    assert quota_resp.status_code == 200
    assert quota_resp.json()["object_count"] == 2

    objs_resp = client.get("/api/v1/cloud-drive/connect/objects", params={"prefix": "drives/sync-box/"})
    assert objs_resp.status_code == 200
    assert len(objs_resp.json()["objects"]) == 2
