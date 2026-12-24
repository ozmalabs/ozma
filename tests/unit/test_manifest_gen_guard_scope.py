"""Focused guard-semantics tests for controller migration route analysis."""

from __future__ import annotations

import ast
import json

import pytest

from tools.controller_migration import manifest_gen


class _FakeMiddleware:
    def __init__(self, scope: str) -> None:
        self._scope = scope

    def exempt(self, method: str, path: str) -> str | None:
        return None

    def scope(self, method: str, path: str) -> str:
        return self._scope


class _FakeInputs:
    def __init__(self, path, line: int, middleware_scope: str) -> None:
        self._ast: dict = {}
        self.middleware = _FakeMiddleware(middleware_scope)
        self.ownership = {
            "paths": {
                "/api/v1/test/guarded": {
                    "owner": "media",
                    "spec": "working-tree-only",
                    "operations": [
                        {
                            "method": "GET",
                            "handler": "guarded",
                            "file": str(path),
                            "line": line,
                            "kind": "http",
                            "source": "test",
                        }
                    ],
                }
            },
            "handlers_not_in_openapi": [],
        }

    def parse(self, path):
        if path not in self._ast:
            source = path.read_text(encoding="utf-8")
            self._ast[path] = (source, ast.parse(source, filename=str(path)))
        return self._ast[path]


def _analyze(tmp_path, source: str, *, middleware_scope: str = "read"):
    path = tmp_path / "api.py"
    path.write_text(source, encoding="utf-8")
    tree = ast.parse(source)
    handler = next(
        node
        for node in ast.walk(tree)
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.name == "guarded"
    )
    inputs = _FakeInputs(path, handler.lineno, middleware_scope)
    issues: list[str] = []
    used: set[str] = set()
    routes, details = manifest_gen.analyze_routes(inputs, "media", {}, issues, used)
    return routes, details, issues, used


def test_require_node_use_inside_scope_helper_does_not_suppress_route_scope(tmp_path):
    source = '''
def build_app(app, state):
    def _require_node_use(request, node):
        return None

    def _require_scope(request, scope):
        _require_node_use(request, object())
        return scope

    @app.get("/api/v1/test/guarded")
    async def guarded(request):
        _require_scope(request, SCOPE_READ)
'''
    routes, details, issues, _used = _analyze(tmp_path, source, middleware_scope="write")

    handler = details[0]["h"]
    assert handler.guards == ["_require_node_use"]
    assert handler.scopes == {"read"}
    assert issues == []
    assert details[0]["derived"] == "write"
    assert details[0]["scope"] == "write"
    assert routes[0]["scope"] == "write"
    assert any("custom guard: _require_node_use" in line for line in details[0]["basis"])


def test_direct_require_node_use_guard_still_uses_middleware_scope(tmp_path):
    source = '''
def build_app(app, state):
    def _require_node_use(request, node):
        return None

    @app.get("/api/v1/test/guarded")
    async def guarded(request):
        node = state.nodes.get("node-1")
        _require_node_use(request, node)
'''
    routes, details, issues, _used = _analyze(tmp_path, source, middleware_scope="write")

    assert details[0]["h"].guards == ["_require_node_use"]
    assert details[0]["h"].scopes == set()
    assert issues == []
    assert details[0]["scope"] == "write"
    assert routes[0]["scope"] == "write"


def test_require_node_use_with_another_custom_guard_remains_unresolved(tmp_path):
    source = '''
def build_app(app, state):
    def _require_node_use(request, node):
        return None

    def _require_custom_owner(request):
        return None

    def _require_scope(request, scope):
        _require_node_use(request, object())
        return scope

    @app.get("/api/v1/test/guarded")
    async def guarded(request):
        _require_scope(request, SCOPE_READ)
        _require_custom_owner(request)
'''
    routes, details, issues, _used = _analyze(tmp_path, source, middleware_scope="read")

    assert set(details[0]["h"].guards) == {"_require_node_use", "_require_custom_owner"}
    assert details[0]["scope"] is None
    assert routes[0]["scope"] is None
    assert any("scope unresolved" in issue for issue in issues)
    assert any("custom guard: _require_custom_owner, _require_node_use" in line
               for line in details[0]["basis"])


def test_other_custom_guard_alone_still_suppresses_derived_scope(tmp_path):
    source = '''
def build_app(app, state):
    def _require_custom_owner(request):
        return None

    @app.get("/api/v1/test/guarded")
    async def guarded(request):
        _require_custom_owner(request)
'''
    routes, details, issues, _used = _analyze(tmp_path, source, middleware_scope="write")

    assert details[0]["h"].guards == ["_require_custom_owner"]
    assert details[0]["scope"] is None
    assert routes[0]["scope"] is None
    assert any("scope unresolved" in issue for issue in issues)


def test_require_legacy_receiver_mode_is_additive_409_and_preserves_scope(tmp_path):
    source = '''
def build_app(app, state):
    def _require_legacy_receiver_mode():
        raise RuntimeError("managed receiver")

    @app.post("/api/v1/test/guarded")
    async def guarded(request):
        _require_scope(request, SCOPE_WRITE)
        _require_legacy_receiver_mode()
'''
    routes, details, issues, _used = _analyze(tmp_path, source, middleware_scope="read")

    assert details[0]["h"].guards == ["_require_legacy_receiver_mode"]
    assert details[0]["h"].scopes == {"write"}
    assert details[0]["scope"] == "write"
    assert routes[0]["scope"] == "write"
    assert issues == []
    basis = " ".join(details[0]["basis"])
    assert "custom guard: _require_legacy_receiver_mode" in basis
    assert "additive 409 receiver-mode constraint" in basis


def test_legacy_receiver_mode_and_node_use_are_both_additive(tmp_path):
    source = '''
def build_app(app, state):
    def _require_node_use(request, node):
        return None

    def _require_legacy_receiver_mode():
        return None

    @app.post("/api/v1/test/guarded")
    async def guarded(request):
        _require_scope(request, SCOPE_WRITE)
        _require_node_use(request, object())
        _require_legacy_receiver_mode()
'''
    routes, details, issues, _used = _analyze(tmp_path, source, middleware_scope="read")

    assert set(details[0]["h"].guards) == {
        "_require_legacy_receiver_mode", "_require_node_use",
    }
    assert details[0]["scope"] == "write"
    assert routes[0]["scope"] == "write"
    assert issues == []
    basis = " ".join(details[0]["basis"])
    assert "custom guard: _require_legacy_receiver_mode, _require_node_use" in basis
    assert ("additive guard: _require_node_use conditional node-owner check; "
            "_require_legacy_receiver_mode additive 409 receiver-mode constraint") in basis


def test_legacy_receiver_mode_with_another_custom_guard_remains_unresolved(tmp_path):
    source = '''
def build_app(app, state):
    def _require_custom_owner(request):
        return None

    def _require_legacy_receiver_mode():
        return None

    @app.post("/api/v1/test/guarded")
    async def guarded(request):
        _require_scope(request, SCOPE_WRITE)
        _require_custom_owner(request)
        _require_legacy_receiver_mode()
'''
    routes, details, issues, _used = _analyze(tmp_path, source, middleware_scope="read")

    assert set(details[0]["h"].guards) == {
        "_require_custom_owner", "_require_legacy_receiver_mode",
    }
    assert details[0]["scope"] is None
    assert routes[0]["scope"] is None
    assert any("scope unresolved" in issue for issue in issues)
    assert any("custom guard: _require_custom_owner, _require_legacy_receiver_mode" in line
               for line in details[0]["basis"])


def test_media_hls_probe_import_uses_exact_symbols_and_lazy_package_probe():
    source = (manifest_gen.REPO / "controller" / "media_hls.py").read_text(encoding="utf-8")
    tree = ast.parse(source)
    assert "probe_adapter" not in source
    for node in tree.body:
        if isinstance(node, ast.ImportFrom) and node.module == "routing":
            assert all(alias.name != "probe" for alias in node.names)
    package = next(
        node for node in tree.body
        if isinstance(node, ast.FunctionDef) and node.name == "package_hls_vod"
    )
    lazy_probe = [
        alias.name
        for node in ast.walk(package)
        if isinstance(node, ast.ImportFrom)
        and node.module in {"routing.probe", ".routing.probe"}
        for alias in node.names
    ]
    assert "probe_local_file" in lazy_probe


def test_library_edge_evidence_requires_exact_probe_symbols(tmp_path):
    path = tmp_path / "api.py"
    path.write_text("def guarded(request):\n    pass\n", encoding="utf-8")
    inputs = _FakeInputs(path, 1, "read")
    inputs.capmap = {"modules_by_capability": {}}
    lib = {
        "name": "ozma-media-probe",
        "api": {"routing.probe": ["ProbeError", "run_bounded_output", "probe_local_file"]},
    }

    def edge(symbol):
        return [{
            "producer": "video-streams", "consumer": "media", "kind": "import",
            "producer_module": "routing.probe", "symbol": symbol,
            "source": "controller/media_hls.py:24",
        }]

    rows, issues = manifest_gen.library_edge_evidence(
        inputs, "media", "video-streams", lib,
        edge("ProbeError,probe_local_file,run_bounded_output"),
    )
    assert issues == []
    assert all(row[3] for row in rows)

    rows, issues = manifest_gen.library_edge_evidence(
        inputs, "media", "video-streams", lib,
        edge("<module>,ProbeError,run_bounded_output"),
    )
    assert any("not an import of its API" in issue for issue in issues)
    assert not all(row[3] for row in rows)


def test_abi16_manifest_features_gates_on_actual_multi_source_declarations():
    assert manifest_gen.abi16_manifest_features({"routes": []}) == []
    assert manifest_gen.abi16_manifest_features({"routes": [{
        "id": "single", "credential": {"kind": "jellyfin_token",
                                       "sources": [{"in": "header", "name": "x-emby-token"}]},
    }]}) == []
    assert manifest_gen.abi16_manifest_features({"routes": [{
        "id": "malformed", "credential": {"kind": "jellyfin_token",
                                          "sources": [{"in": "header", "name": "x-emby-token"}, {"name": "x"}]},
    }]}) == []
    reasons = manifest_gen.abi16_manifest_features({"routes": [{
        "id": "multi", "credential": {"kind": "jellyfin_stream", "sources": [
            {"in": "query", "name": "api_key"},
            {"in": "header", "name": "x-emby-token"},
            {"in": "header", "name": "authorization"},
        ]},
    }]})
    assert len(reasons) == 1
    assert "multi" in reasons[0]
    assert "query `api_key`, header `x-emby-token`, header `authorization`" in reasons[0]


def test_media_abi16_candidate_requires_isolated_out_outside_repo_and_media_cap(tmp_path):
    assert manifest_gen.main([
        "--media-abi16-candidate", "--cap", "media", "--out", str(manifest_gen.CAPS_DIR),
    ]) == 2
    assert manifest_gen.main([
        "--media-abi16-candidate", "--cap", "core", "--out", str(tmp_path / "core-out"),
    ]) == 2
    assert not (tmp_path / "core-out").exists()
    assert manifest_gen.main([
        "--media-abi16-candidate", "--out", str(tmp_path / "no-cap"),
    ]) == 2
    assert manifest_gen.main([
        "--media-abi16-candidate", "--all", "--out", str(tmp_path / "all-out"),
    ]) == 2
    nonempty = tmp_path / "nonempty"
    nonempty.mkdir()
    (nonempty / "keep.txt").write_text("keep\n", encoding="utf-8")
    assert manifest_gen.main([
        "--media-abi16-candidate", "--cap", "media", "--out", str(nonempty),
    ]) == 2
    assert (nonempty / "keep.txt").read_text(encoding="utf-8") == "keep\n"


def test_media_abi16_candidate_fails_closed_without_multi_source_declarations(tmp_path, monkeypatch):
    inputs = manifest_gen.Inputs()
    monkeypatch.setattr(manifest_gen, "abi16_manifest_features", lambda _manifest: [])
    with pytest.raises(manifest_gen.GenError, match="no multi-source credential route"):
        manifest_gen.build_capability(inputs, "media", tmp_path, media_abi16_candidate=True)
    with pytest.raises(manifest_gen.GenError, match="only --cap media"):
        manifest_gen.build_capability(inputs, "grid", tmp_path, media_abi16_candidate=True)


# This integration test generates both contracts from the full controller tree.
# Hosted runners have exceeded the 30-second unit-test budget during generation.
@pytest.mark.slow
@pytest.mark.timeout(120)
def test_media_abi16_candidate_generates_isolated_media_and_core_abi16(tmp_path):
    out = tmp_path / "media-abi16-candidate"
    media_manifest_before = (manifest_gen.CAPS_DIR / "media" / "manifest.json").read_bytes()
    core_json_before = (manifest_gen.CAPS_DIR / "core" / "core.json").read_bytes()

    rc = manifest_gen.main([
        "--media-abi16-candidate", "--cap", "media", "--out", str(out),
    ])

    assert rc == 0
    assert (manifest_gen.CAPS_DIR / "media" / "manifest.json").read_bytes() == media_manifest_before
    assert (manifest_gen.CAPS_DIR / "core" / "core.json").read_bytes() == core_json_before
    media = json.loads((out / "media" / "manifest.json").read_text(encoding="utf-8"))["manifest"]
    core = json.loads((out / "core" / "core.json").read_text(encoding="utf-8"))
    index = json.loads((out / "index.json").read_text(encoding="utf-8"))
    assert media["contract"] == {"major": 1, "minor": 6}
    assert core["contract"] == {"major": 1, "minor": 6}
    assert index["capabilities"]["media"]["contract_minor"] == 6
    assert set(index["capabilities"]) == {"core", "media"}

    contract_md = (out / "media" / "contract.md").read_text(encoding="utf-8")
    core_md = (out / "core" / "contract.md").read_text(encoding="utf-8")
    assert "Contract ABI 1.6 (A4.9, SDK `1a6d8b1`, revision 9)" in contract_md
    assert "context.credentials" in contract_md
    assert "singular compatibility alias" in contract_md
    assert "declaration order" in contract_md
    assert "A4.9, SDK `1a6d8b1`, revision 9" in core_md
    assert "The core serves ABI 1.6" in core_md

    overrides = json.loads(
        (manifest_gen.CAPS_DIR / "media" / "overrides.json").read_text(encoding="utf-8")
    )
    for issue in overrides.get("open_issues", []):
        assert issue["id"] in contract_md

    stream = next(
        route for route in media["routes"]
        if route["path"] == "/Videos/{item_id}/stream" and "GET" in route["methods"]
    )
    assert [source["name"] for source in stream["credential"]["sources"]] == [
        "api_key", "x-emby-token", "authorization",
    ]
