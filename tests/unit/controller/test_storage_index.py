# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Unit tests for controller/storage_index.py and /api/v1/storage/index/* endpoints."""

from __future__ import annotations

import asyncio
import sys
from pathlib import Path

import pytest
from fastapi import FastAPI
from fastapi.testclient import TestClient

_CONTROLLER_DIR = str(Path(__file__).resolve().parents[3] / "controller")
if _CONTROLLER_DIR not in sys.path:
    sys.path.insert(0, _CONTROLLER_DIR)

from storage_index import (  # noqa: E402
    StorageIndexError,
    StorageIndexManager,
    SystemIndexDetector,
    build_storage_index_router,
    detect_system_indexes,
)


def _create_sample_tree(root: Path) -> None:
    """Create a deterministic directory tree with duplicates and varied extensions."""
    (root / "media").mkdir(parents=True, exist_ok=True)
    (root / "docs" / "archive").mkdir(parents=True, exist_ok=True)
    (root / "backups").mkdir(parents=True, exist_ok=True)

    # Largest file: 4096 bytes (.bin)
    (root / "media" / "video.bin").write_bytes(b"V" * 4096)
    # Duplicate 1024-byte files (.iso) -> 3 copies => 2048 reclaimable_bytes
    dup_payload = b"DUP_DATA_" * 128  # 1152 bytes
    (root / "docs" / "copy1.iso").write_bytes(dup_payload)
    (root / "docs" / "archive" / "copy2.iso").write_bytes(dup_payload)
    (root / "backups" / "copy3.iso").write_bytes(dup_payload)
    # Smaller text file: 256 bytes (.txt)
    (root / "docs" / "notes.txt").write_bytes(b"N" * 256)
    # File without extension: 128 bytes
    (root / "README").write_bytes(b"R" * 128)


def test_root_crud_persistence_and_protected_rejection(tmp_path: Path) -> None:
    data_dir = tmp_path / "workspace"
    data_dir.mkdir()
    state_path = tmp_path / "index_state.json"

    mgr = StorageIndexManager(state_path=state_path)
    created = mgr.register_root(str(data_dir), label="Workspace", root_id="ws-1")
    assert created["root_id"] == "ws-1"
    assert created["label"] == "Workspace"
    assert len(mgr.list_roots()) == 1

    # Protected OS roots and traversal must be rejected
    for bad_path in ("/", "/etc", "/etc/passwd", "/proc", "/sys", str(data_dir / ".." / "escape")):
        with pytest.raises(StorageIndexError):
            mgr.register_root(bad_path)

    # Reload from persistent JSON state
    reloaded = StorageIndexManager(state_path=state_path)
    roots = reloaded.list_roots()
    assert len(roots) == 1
    assert roots[0]["root_id"] == "ws-1"

    removed = reloaded.remove_root("ws-1")
    assert removed == {"deleted": True, "root_id": "ws-1"}
    assert reloaded.list_roots() == []


def test_wiztree_treemap_top_files_extensions_and_duplicates(tmp_path: Path) -> None:
    root_dir = tmp_path / "disk"
    root_dir.mkdir()
    _create_sample_tree(root_dir)

    mgr = StorageIndexManager(state_path=tmp_path / "state.json")
    mgr.register_root(str(root_dir), label="Disk", root_id="disk1")
    scan = mgr.scan_root("disk1")

    expected_total = 4096 + (3 * 1152) + 256 + 128  # 7936
    assert scan["file_count"] == 6
    assert scan["logical_bytes"] == expected_total
    assert scan["allocated_bytes"] >= 0

    # Treemap sorted descending by logical_bytes
    treemap = mgr.get_treemap("disk1", depth=2)
    assert treemap["name"] == "Disk"
    assert treemap["logical_bytes"] == expected_total
    assert treemap["percent_of_root"] == 100.0
    assert treemap["file_count"] == 6
    assert treemap["dir_count"] == 4  # media, docs, docs/archive, backups

    child_names = [c["name"] for c in treemap["children"]]
    # media = 4096, docs = 1152 + 1152 + 256 = 2560, backups = 1152
    assert child_names == ["media", "docs", "backups"]
    assert treemap["children"][0]["percent_of_root"] == round((4096 / expected_total) * 100.0, 2)
    # Depth-2 nested child under docs -> archive
    docs_node = treemap["children"][1]
    assert [c["name"] for c in docs_node["children"]] == ["archive"]
    assert docs_node["children"][0]["logical_bytes"] == 1152

    # Top-N largest files
    top2 = mgr.get_top_files("disk1", limit=2)
    assert len(top2) == 2
    assert top2[0]["rel_path"] == "media/video.bin"
    assert top2[0]["logical_bytes"] == 4096

    # Extension breakdown
    exts = mgr.get_extensions("disk1")
    ext_map = {e["extension"]: e for e in exts}
    assert ext_map[".bin"]["file_count"] == 1
    assert ext_map[".bin"]["logical_bytes"] == 4096
    assert ext_map[".iso"]["file_count"] == 3
    assert ext_map[".iso"]["logical_bytes"] == 3456
    assert ext_map[".txt"]["file_count"] == 1
    assert ext_map[""]["file_count"] == 1
    assert sum(e["logical_bytes"] for e in exts) == expected_total

    # Duplicate detection & reclaimable_bytes
    dups = mgr.get_duplicates("disk1")
    assert len(dups) == 1
    assert dups[0]["size"] == 1152
    assert dups[0]["count"] == 3
    assert dups[0]["reclaimable_bytes"] == 2304
    assert dups[0]["paths"] == [
        "backups/copy3.iso",
        "docs/archive/copy2.iso",
        "docs/copy1.iso",
    ]


def test_non_materialized_virtual_entries(tmp_path: Path) -> None:
    root_dir = tmp_path / "cloud_root"
    root_dir.mkdir()
    (root_dir / "local.txt").write_bytes(b"A" * 100)

    mgr = StorageIndexManager()
    mgr.register_root(str(root_dir), label="CloudRoot", root_id="cloud")
    scan = mgr.scan_root(
        "cloud",
        virtual_entries=[
            {
                "rel_path": "remote/model.gguf",
                "logical_bytes": 10_000_000,
                "materialized": False,
            }
        ],
    )

    assert scan["file_count"] == 2
    assert scan["virtual_count"] == 1
    assert scan["logical_bytes"] == 10_000_100
    # Virtual entry has allocated_bytes == 0, so total allocated equals local file's allocation
    local_blocks = getattr((root_dir / "local.txt").stat(), "st_blocks", None)
    expected_alloc = local_blocks * 512 if local_blocks is not None else 100
    assert scan["allocated_bytes"] == expected_alloc

    top = mgr.get_top_files("cloud", limit=5)
    assert top[0]["rel_path"] == "remote/model.gguf"
    assert top[0]["logical_bytes"] == 10_000_000
    assert top[0]["allocated_bytes"] == 0
    assert top[0]["materialized"] is False


def test_search_ozma_and_linked_system_indexes(tmp_path: Path) -> None:
    root_dir = tmp_path / "search_root"
    root_dir.mkdir()
    (root_dir / "report_2026.pdf").write_bytes(b"%PDF-1.4")

    recorded_calls: list[list[str]] = []

    async def fake_executor(
        argv: list[str],
        timeout: float,
        max_stdout_bytes: int,
    ) -> tuple[int, bytes, bytes]:
        recorded_calls.append(argv)
        local_match = str(root_dir / "report_2026.pdf")
        stdout = f"{local_match}\n/home/user/archive/report_2025.pdf\n".encode("utf-8")
        return 0, stdout, b""

    detector = SystemIndexDetector(
        which_fn=lambda tool: "/usr/bin/plocate" if tool == "plocate" else None,
        executor=fake_executor,
    )
    detected = detect_system_indexes(
        which_fn=lambda tool: "/usr/bin/mdfind" if tool == "mdfind" else None
    )
    assert any(d["name"] == "mdfind" and d["available"] is True for d in detected)
    assert any(d["name"] == "plocate" and d["available"] is False for d in detected)

    mgr = StorageIndexManager(system_detector=detector)
    mgr.register_root(str(root_dir), label="SearchRoot", root_id="sr1")
    mgr.scan_root("sr1")

    # Ozma-only search
    ozma_only = asyncio.run(mgr.search("report", include_system=False))
    assert ozma_only["ozma_count"] == 1
    assert ozma_only["system_count"] == 0
    assert ozma_only["results"][0]["source"] == "ozma"

    # Merged Ozma + linked plocate search (duplicate local path deduplicated)
    merged = asyncio.run(mgr.search("report", include_system=True, limit=10))
    assert merged["ozma_count"] == 1
    assert merged["system_count"] == 1
    assert merged["total"] == 2
    sources = [r["source"] for r in merged["results"]]
    assert sources == ["ozma", "system:plocate"]
    assert recorded_calls and recorded_calls[0][0] == "/usr/bin/plocate"


def test_fastapi_endpoints_and_build_app_wiring(tmp_path: Path) -> None:
    root_dir = tmp_path / "api_root"
    root_dir.mkdir()
    _create_sample_tree(root_dir)

    async def fake_mdfind_executor(
        argv: list[str],
        timeout: float,
        max_stdout_bytes: int,
    ) -> tuple[int, bytes, bytes]:
        return 0, b"/Users/matt/notes_external.txt\n", b""

    detector = SystemIndexDetector(
        which_fn=lambda tool: "/usr/bin/mdfind" if tool == "mdfind" else None,
        executor=fake_mdfind_executor,
    )
    mgr = StorageIndexManager(state_path=tmp_path / "api_state.json", system_detector=detector)

    app = FastAPI()
    app.include_router(build_storage_index_router(mgr))
    client = TestClient(app)

    # System indexes endpoint
    sys_resp = client.get("/api/v1/storage/index/system-indexes")
    assert sys_resp.status_code == 200
    assert any(i["name"] == "mdfind" and i["available"] for i in sys_resp.json()["indexes"])

    # Protected root rejected with 400
    bad_resp = client.post("/api/v1/storage/index/roots", json={"local_path": "/etc"})
    assert bad_resp.status_code == 400

    # Register root
    reg_resp = client.post(
        "/api/v1/storage/index/roots",
        json={"local_path": str(root_dir), "label": "ApiRoot", "root_id": "api1"},
    )
    assert reg_resp.status_code == 201
    assert reg_resp.json()["root_id"] == "api1"

    # List roots
    list_resp = client.get("/api/v1/storage/index/roots")
    assert list_resp.status_code == 200
    assert len(list_resp.json()["roots"]) == 1

    # Scan with virtual entry
    scan_resp = client.post(
        "/api/v1/storage/index/roots/api1/scan",
        json={
            "virtual_entries": [
                {"rel_path": "cloud/huge.gguf", "logical_bytes": 5000, "materialized": False}
            ]
        },
    )
    assert scan_resp.status_code == 200
    assert scan_resp.json()["virtual_count"] == 1

    # Treemap, top-files, extensions, duplicates
    assert client.get("/api/v1/storage/index/roots/api1/treemap?depth=2").status_code == 200
    top_resp = client.get("/api/v1/storage/index/roots/api1/top-files?limit=3")
    assert top_resp.status_code == 200
    assert top_resp.json()["files"][0]["rel_path"] == "cloud/huge.gguf"
    assert top_resp.json()["files"][0]["allocated_bytes"] == 0

    ext_resp = client.get("/api/v1/storage/index/roots/api1/extensions")
    assert ext_resp.status_code == 200
    assert any(e["extension"] == ".gguf" for e in ext_resp.json()["extensions"])

    dup_resp = client.get("/api/v1/storage/index/roots/api1/duplicates")
    assert dup_resp.status_code == 200
    assert dup_resp.json()["duplicates"][0]["reclaimable_bytes"] == 2304

    # Search with system index
    search_resp = client.get("/api/v1/storage/index/search?q=notes&include_system=true")
    assert search_resp.status_code == 200
    body = search_resp.json()
    assert body["ozma_count"] == 1
    assert body["system_count"] == 1

    # Delete root
    del_resp = client.delete("/api/v1/storage/index/roots/api1")
    assert del_resp.status_code == 200
    assert del_resp.json()["deleted"] is True

    # Verify build_app mounts /api/v1/storage/index/*
    import api as controller_api  # noqa: E402
    from auth import AuthConfig  # noqa: E402
    from scenarios import ScenarioManager  # noqa: E402
    from state import AppState  # noqa: E402
    from stream import StreamManager  # noqa: E402

    app_state = AppState()
    full_app = controller_api.build_app(
        app_state,
        ScenarioManager(tmp_path / "scenarios.json", app_state),
        streams=StreamManager(app_state, static_dir=tmp_path / "streams"),
        auth_config=AuthConfig(enabled=False),
        storage_index_manager=mgr,
    )
    full_client = TestClient(full_app)
    assert full_client.get("/api/v1/storage/index/system-indexes").status_code == 200


def _assert_unified_hit_schema(hit: dict[str, object]) -> None:
    required_keys = {
        "source",
        "platform",
        "path",
        "name",
        "extension",
        "logical_bytes",
        "allocated_bytes",
        "is_dir",
        "materialized",
    }
    assert required_keys.issubset(hit.keys())
    assert hit["platform"] in {"linux", "windows", "macos"}
    assert isinstance(hit["logical_bytes"], int)
    assert isinstance(hit["allocated_bytes"], int)
    assert isinstance(hit["is_dir"], bool)
    assert isinstance(hit["materialized"], bool)


def test_cross_platform_system_index_detection_and_unified_hits(tmp_path: Path) -> None:
    tool_map = {
        "plocate": "/usr/bin/plocate",
        "baloosearch": "/usr/bin/baloosearch",
        "localsearch": "/usr/bin/localsearch",
        "es": "C:\\Program Files\\Everything\\es.exe",
        "powershell.exe": "C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe",
        "mdfind": "/usr/bin/mdfind",
    }
    detected = detect_system_indexes(which_fn=tool_map.get)
    by_name = {item["name"]: item for item in detected}

    assert by_name["plocate"]["platform"] == "linux"
    assert by_name["plocate"]["available"] is True
    assert by_name["plocate"]["binary_path"] == "/usr/bin/plocate"
    assert by_name["baloosearch"]["platform"] == "linux"
    assert by_name["baloosearch"]["available"] is True
    assert by_name["localsearch"]["platform"] == "linux"
    assert by_name["localsearch"]["available"] is True
    assert by_name["es"]["platform"] == "windows"
    assert by_name["es"]["available"] is True
    assert by_name["windows_search"]["platform"] == "windows"
    assert by_name["windows_search"]["available"] is True
    assert by_name["windows_search"]["binary_path"] == tool_map["powershell.exe"]
    assert by_name["mdfind"]["platform"] == "macos"
    assert by_name["mdfind"]["available"] is True
    assert by_name["mdfind"]["binary_path"] == "/usr/bin/mdfind"

    recorded_argvs: list[list[str]] = []

    async def fake_executor(
        argv: list[str],
        timeout: float,
        max_stdout_bytes: int,
    ) -> tuple[int, bytes, bytes]:
        recorded_argvs.append(argv)
        exe = argv[0]
        if "baloosearch" in exe:
            return 0, b"file:///home/matt/Documents/budget_2026.xlsx\n", b""
        if "localsearch" in exe:
            return 0, b"file:///home/matt/Downloads/design_spec.pdf\n", b""
        if "es.exe" in exe:
            return 0, b"C:\\Users\\matt\\Videos\\demo.mp4\n", b""
        if "powershell.exe" in exe:
            return 0, b"C:\\Users\\matt\\Docs\\quarter_report.docx\n", b""
        if "mdfind" in exe:
            return 0, b"/Users/matt/Desktop/roadmap.key\n", b""
        return 0, b"/home/matt/notes.txt\n", b""

    detector = SystemIndexDetector(which_fn=tool_map.get, executor=fake_executor)

    # Linux: plocate, baloosearch, localsearch
    for tool, expected_name, expected_ext in (
        ("plocate", "notes.txt", ".txt"),
        ("baloosearch", "budget_2026.xlsx", ".xlsx"),
        ("localsearch", "design_spec.pdf", ".pdf"),
    ):
        hits = asyncio.run(detector.query("report", tool=tool, limit=5))
        assert len(hits) == 1
        _assert_unified_hit_schema(hits[0])
        assert hits[0]["source"] == f"system:{tool}"
        assert hits[0]["platform"] == "linux"
        assert hits[0]["name"] == expected_name
        assert hits[0]["extension"] == expected_ext

    # Windows: es and windows_search
    es_hits = asyncio.run(detector.query("demo", tool="es", limit=5))
    assert len(es_hits) == 1
    _assert_unified_hit_schema(es_hits[0])
    assert es_hits[0]["source"] == "system:es"
    assert es_hits[0]["platform"] == "windows"
    assert es_hits[0]["name"] == "demo.mp4"
    assert es_hits[0]["extension"] == ".mp4"

    ws_hits = asyncio.run(detector.query("quarter_report", tool="windows_search", limit=5))
    assert len(ws_hits) == 1
    _assert_unified_hit_schema(ws_hits[0])
    assert ws_hits[0]["source"] == "system:windows_search"
    assert ws_hits[0]["platform"] == "windows"
    assert ws_hits[0]["name"] == "quarter_report.docx"
    assert ws_hits[0]["extension"] == ".docx"
    ws_argv = recorded_argvs[-1]
    assert ws_argv[0].endswith("powershell.exe")
    assert ws_argv[1:4] == ["-NoProfile", "-NonInteractive", "-Command"]
    assert "SystemIndex" in ws_argv[4]

    # macOS: mdfind
    mac_hits = asyncio.run(detector.query("roadmap", tool="mdfind", limit=5))
    assert len(mac_hits) == 1
    _assert_unified_hit_schema(mac_hits[0])
    assert mac_hits[0]["source"] == "system:mdfind"
    assert mac_hits[0]["platform"] == "macos"
    assert mac_hits[0]["name"] == "roadmap.key"
    assert mac_hits[0]["extension"] == ".key"

    # Unsafe characters in Windows Search query must be rejected before subprocess invocation
    calls_before = len(recorded_argvs)
    for unsafe_q in (
        "foo'; Remove-Item C:\\",
        "foo$(calc.exe)",
        "foo|bar",
        "foo`nbar",
        'foo"bar',
    ):
        with pytest.raises(StorageIndexError) as exc_info:
            asyncio.run(detector.query(unsafe_q, tool="windows_search"))
        assert exc_info.value.code == "storage_index.unsafe_query"
    assert len(recorded_argvs) == calls_before


def _collect_node_ids(nodes: list[dict[str, object]]) -> list[str]:
    ids: list[str] = []
    for node in nodes:
        ids.append(str(node["id"]))
        children = node.get("children")
        if isinstance(children, list):
            ids.extend(_collect_node_ids(children))
    return ids


def test_display_ir_widgets_platform_neutral_parity(tmp_path: Path) -> None:
    root_dir = tmp_path / "ir_root"
    root_dir.mkdir()
    _create_sample_tree(root_dir)

    backends = {
        "linux": SystemIndexDetector(
            which_fn=lambda tool: "/usr/bin/plocate" if tool == "plocate" else None
        ),
        "windows": SystemIndexDetector(
            which_fn=lambda tool: "C:\\Tools\\es.exe" if tool == "es" else None
        ),
        "macos": SystemIndexDetector(
            which_fn=lambda tool: "/usr/bin/mdfind" if tool == "mdfind" else None
        ),
    }
    expected_badges = {"linux": "plocate", "windows": "es", "macos": "mdfind"}
    scenes_global: dict[str, dict[str, object]] = {}
    scenes_root: dict[str, dict[str, object]] = {}

    for plat, detector in backends.items():
        mgr = StorageIndexManager(system_detector=detector)
        mgr.register_root(str(root_dir), label="SharedDisk", root_id="disk-ir")
        mgr.scan_root(
            "disk-ir",
            virtual_entries=[
                {"rel_path": "cold/archive.tar", "logical_bytes": 2048, "materialized": False}
            ],
        )

        app = FastAPI()
        app.include_router(build_storage_index_router(mgr))
        client = TestClient(app)

        resp_global = client.get("/api/v1/storage/index/display-ir")
        assert resp_global.status_code == 200
        scenes_global[plat] = resp_global.json()

        resp_root = client.get("/api/v1/storage/index/roots/disk-ir/display-ir")
        assert resp_root.status_code == 200
        scenes_root[plat] = resp_root.json()

        assert client.get("/api/v1/storage/index/roots/missing-root/display-ir").status_code == 404

    # Verify required viewport, cards, metrics, and action IDs
    for plat, scene in scenes_root.items():
        assert scene["viewport"] == {"x": 0, "y": 0, "width": 1080, "height": 1920}
        assert scene["active_index"] == expected_badges[plat]
        all_ids = _collect_node_ids(scene["nodes"])
        for required_id in (
            "storage-wiztree-card",
            "storage-active-index-badge",
            "storage-savings-metric",
            "storage-treemap-card",
            "storage-top-files-card",
            "storage-extensions-card",
            "storage-duplicates-card",
            "storage-scan",
            "storage-dedupe",
            "storage-dehydrate-cold",
        ):
            assert required_id in all_ids

    # Widget structure (node IDs, roles, bounds, metrics) must be identical across Linux, Windows, macOS
    linux_ids = _collect_node_ids(scenes_global["linux"]["nodes"])
    windows_ids = _collect_node_ids(scenes_global["windows"]["nodes"])
    macos_ids = _collect_node_ids(scenes_global["macos"]["nodes"])
    assert linux_ids == windows_ids == macos_ids
    assert scenes_global["linux"]["metrics"] == scenes_global["windows"]["metrics"]
    assert scenes_global["linux"]["metrics"] == scenes_global["macos"]["metrics"]
