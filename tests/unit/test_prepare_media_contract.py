"""Tests for the isolated media-contract candidate preparation script."""

from __future__ import annotations

import hashlib
import json
import os
from pathlib import Path

import pytest

from scripts import prepare_media_contract as candidate


def _sha(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def _write(path: Path, text: str | bytes) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    if isinstance(text, bytes):
        path.write_bytes(text)
    else:
        path.write_text(text, encoding="utf-8")


def _json(obj) -> str:
    return json.dumps(obj, indent=2, sort_keys=True) + "\n"


def _tree_hashes(root: Path) -> dict[str, str]:
    return {
        path.relative_to(root).as_posix(): _sha(path.read_bytes())
        for path in sorted(root.rglob("*"))
        if path.is_file()
    }


def _build_fake_repo(root: Path, *, receiver_modules: bool = True) -> None:
    """Small synthetic checkout with deterministic generator stubs.

    The real scripts accept real A3/manifest_gen output; these stubs exercise
    snapshot isolation, OpenAPI staleness, module-table patching, fixture
    provenance, route scopes, conditional receiver routes, M0 recapture and
    gap extraction without depending on any changing live controller or
    network access.
    """
    _write(root / "controller" / "api.py", '''
@app.get("/api/v1/media/continue-watching")
async def list_media_continue_watching(request):
    _require_scope(request, "read")

@app.get("/api/v1/media/playback")
async def read_media_playback_session(request):
    _require_scope(request, "read")

@app.post("/api/v1/media/playback/open")
async def open_media_playback_session(request):
    _require_scope(request, "write")

@app.post("/api/v1/media/playback/event")
async def record_media_playback_event(request):
    _require_scope(request, "write")

@app.get("/api/v1/media/hls-jobs/{job_id}")
async def get_media_hls_job(request):
    _require_scope(request, "read")
''')
    module_names = [
        "state", "media_playback", "core_node_http", "media_owner_trace",
        "media_playback_sqlite", "media_receiver_owner",
        "media_discovery_config", "media_hls_jobs",
    ]
    if receiver_modules:
        module_names += ["media_playback_config", "media_receiver_api"]
    for name in module_names:
        _write(root / "controller" / f"{name}.py", f'"""synthetic {name} module"""\n')
    if receiver_modules:
        _write(root / "controller" / "media_receiver_api.py", '''"""synthetic receiver router"""
def build_receiver_router(app, *args, **kwargs):
    @app.get("/api/v1/media/receiver")
    async def receiver_status(request):
        return {}

    @app.post("/api/v1/media/receiver/play")
    async def receiver_play(request):
        return {}

    @app.post("/api/v1/media/receiver/control")
    async def receiver_control(request):
        return {}
''')

    _write(root / "tools" / "controller_migration" / "capability_map.py", '''#!/usr/bin/env python3
import ast, hashlib, json, sys
from pathlib import Path
REPO = Path(__file__).resolve().parents[2]
MODULE_TABLE: dict[str, tuple[str, str]] = {
    "api": ("core", "route aggregator"),
    "state": ("core", "state"),
}
def inventory():
    files = []
    for p in sorted((REPO / "controller").rglob("*.py")):
        rel = p.relative_to(REPO / "controller")
        if any(x in {"tests", "__pycache__", "node_modules"} for x in rel.parts):
            continue
        files.append((p.relative_to(REPO).as_posix(), hashlib.sha256(p.read_bytes()).hexdigest()))
    blob = "".join(f"{n}\\t{d}\\n" for n, d in sorted(files)).encode()
    return {"controller_inventory_sha256": hashlib.sha256(blob).hexdigest()}
def main():
    if "--check" in sys.argv:
        print("stale: synthetic")
        return 1
    tree = ast.parse((REPO / "tools/controller_migration/capability_map.py").read_text())
    keys = set()
    for node in tree.body:
        if isinstance(node, ast.AnnAssign) and getattr(node.target, "id", "") == "MODULE_TABLE":
            keys = {k.value for k in node.value.keys if isinstance(k, ast.Constant)}
    out = REPO / "docs/controller-migration/capability-map.json"
    out.write_text(json.dumps({
        "inventory": inventory(),
        "gate": {"pass": False, "core_owned_paths_with_rpc_to_capability": ["/api/v1/nodes"]},
        "module_table_keys": sorted(keys),
    }, indent=2) + "\\n")
    (out.with_suffix(".md")).write_text("candidate capability map\\n")
    return 1
if __name__ == "__main__":
    raise SystemExit(main())
''')
    _write(root / "tools" / "controller_migration" / "ownership_map.py", '''#!/usr/bin/env python3
import hashlib, json, os, re, sys
from pathlib import Path
REPO = Path(__file__).resolve().parents[2]
def inventory_hash():
    files = []
    for p in sorted((REPO / "controller").rglob("*.py")):
        rel = p.relative_to(REPO / "controller")
        if any(x in {"tests", "__pycache__", "node_modules"} for x in rel.parts):
            continue
        files.append((p.relative_to(REPO).as_posix(), hashlib.sha256(p.read_bytes()).hexdigest()))
    return hashlib.sha256("".join(f"{n}\\t{d}\\n" for n, d in sorted(files)).encode()).hexdigest()
def collect(text, source_file):
    found = []
    current = None
    for line in text.splitlines():
        m = re.match(r'@app\\.(get|post)\\("([^"]+)"\\)', line.strip())
        if m:
            current = (m.group(1).upper(), m.group(2))
            continue
        m = re.match(r'async def (\\w+)', line.strip())
        if m and current:
            found.append((current[0], current[1], m.group(1), source_file))
            current = None
    return found
def main():
    if "--check" in sys.argv:
        print("stale")
        return 1
    routes = collect((REPO / "controller/api.py").read_text(), "controller/api.py")
    receiver = REPO / "controller/media_receiver_api.py"
    if os.environ.get("OZMA_MEDIA_KODI_DEVICE_ID", "").strip() and receiver.is_file():
        routes += collect(receiver.read_text(), "controller/media_receiver_api.py")
    paths = {}
    for method, path, handler, source_file in routes:
        paths.setdefault(path, {"owner": "media", "methods": [], "operations": []})
        paths[path]["methods"].append(method.lower())
        module = "media_receiver_api" if source_file.endswith("media_receiver_api.py") else (
            "media_playback" if "playback" in path else []
        )
        paths[path]["operations"].append({
            "method": method, "handler": handler, "location": f"{source_file}:1",
            "modules": [module] if isinstance(module, str) else module,
        })
    out = REPO / "docs/controller-migration/ownership-map.json"
    out.write_text(json.dumps({
        "inventory": {"controller_inventory_sha256": inventory_hash()},
        "paths": paths,
        "openapi": {"union_paths": len(paths)},
        "summary": {"gate_pass": False, "paths_with_one_owner": len(paths),
                    "paths_per_owner": {"media": len(paths)},
                    "core_owned_paths_with_rpc_to_capability": ["/api/v1/nodes"],
                    "handlers_not_in_openapi": 0,
                    "openapi_operations_without_handler": 0},
    }, indent=2) + "\\n")
    out.with_suffix(".md").write_text("candidate ownership map\\n")
    return 1
if __name__ == "__main__":
    raise SystemExit(main())
''')
    _write(root / "tools" / "controller_migration" / "callback_graph.py", '''#!/usr/bin/env python3
import json, sys
from pathlib import Path
REPO = Path(__file__).resolve().parents[2]
def main():
    if "--check" in sys.argv:
        print("stale")
        return 1
    out = REPO / "docs/controller-migration/callback-graph.json"
    out.write_text(json.dumps({
        "gate": {"pass": True},
        "edges": [
            {"consumer": "media", "producer": "video-streams", "kind": "import",
             "symbol": "<module>,ProbeError,run_bounded_output",
             "producer_module": "routing.probe", "source": "controller/media_hls.py:22"},
            {"consumer": "core", "producer": "cameras", "kind": "event",
             "symbol": "event_queue=state.events", "producer_module": "camera_recording",
             "consumer_module": "state", "topic": "*", "source": "controller/main.py:861",
             "detail": "publishes onto the shared AppState.events queue (WS broadcast, gql, controls trigger rules)"},
            {"consumer": "automation", "producer": "power-devices", "kind": "rpc",
             "symbol": "bluetooth.on_scenario_switch", "producer_module": "bluetooth",
             "consumer_module": "scenarios", "source": "controller/main.py:370",
             "pass": "P3-wiring", "detail": "bt injected as bluetooth into scenarios.ScenarioManager.__init__",
             "resolution": "RES-04"},
            {"consumer": "automation", "producer": "power-devices", "kind": "rpc",
             "symbol": "motion.on_scenario_switch", "producer_module": "motion",
             "consumer_module": "scenarios", "source": "controller/main.py:370",
             "pass": "P3-wiring", "detail": "motion injected as motion_manager into scenarios.ScenarioManager.__init__",
             "resolution": "RES-04"},
        ],
    }, indent=2) + "\\n")
    out.with_suffix(".md").write_text("candidate callback graph\\n")
    return 0
if __name__ == "__main__":
    raise SystemExit(main())
''')
    _write(root / "tools" / "controller_migration" / "openapi_working_tree.py", '''#!/usr/bin/env python3
import json, os, re, sys
from pathlib import Path
REPO = Path(__file__).resolve().parents[2]
OUT = REPO / "docs/controller-migration/openapi-working-tree.json"
def render():
    paths = {}
    def collect(text):
        for method, path in re.findall(r'@app\\.(get|post)\\("([^"]+)"\\)', text):
            paths.setdefault(path, {})[method.lower()] = {"operationId": f"{method.lower()}_{len(paths)}"}
    collect((REPO / "controller/api.py").read_text())
    receiver = REPO / "controller/media_receiver_api.py"
    if os.environ.get("OZMA_MEDIA_KODI_DEVICE_ID", "").strip() and receiver.is_file():
        collect(receiver.read_text())
    return json.dumps({"paths": dict(sorted(paths.items()))}, indent=2, sort_keys=True) + "\\n"
def main():
    text = render()
    if "--check" in sys.argv:
        ok = OUT.exists() and OUT.read_text() == text
        print("up to date" if ok else "stale")
        return 0 if ok else 1
    OUT.write_text(text)
    print("wrote synthetic openapi")
    return 0
if __name__ == "__main__":
    raise SystemExit(main())
''')
    _write(root / "tools" / "controller_migration" / "manifest_gen.py", '''#!/usr/bin/env python3
import json, sys
from pathlib import Path
REPO = Path(__file__).resolve().parents[2]
ABI_SERVED = {"major": 1, "minor": 5}
def build_media(out, abi_minor, *, library_dropped=False):
    media = out / "media"
    media.mkdir(parents=True, exist_ok=True)
    ownership = json.loads((REPO / "docs/controller-migration/ownership-map.json").read_text())
    capmap = json.loads((REPO / "docs/controller-migration/capability-map.json").read_text())
    routes = []
    for path, entry in sorted(ownership["paths"].items()):
        methods = [m.upper() for m in entry.get("methods", [])]
        scope = "read" if "GET" in methods else "write"
        if path.endswith("/stream"):
            routes.append({"id": "stream", "path": path, "methods": ["GET"], "auth": "none",
                           "credential": {"kind": "jellyfin_stream", "sources": [
                               {"in": "query", "name": "api_key"},
                               {"in": "header", "name": "x-emby-token"},
                               {"in": "header", "name": "authorization"},
                           ]}})
        else:
            routes.append({"id": f"media.{path.rsplit('/', 1)[-1]}.{scope}",
                           "path": path, "methods": methods, "scope": scope, "kind": "http"})
    for path in ("/Videos/{item_id}/stream", "/emby/Videos/{item_id}/stream"):
        routes.append({"id": "stream-" + path, "path": path, "methods": ["GET"], "auth": "none",
                       "credential": {"kind": "jellyfin_stream", "sources": [
                           {"in": "query", "name": "api_key"},
                           {"in": "header", "name": "x-emby-token"},
                           {"in": "header", "name": "authorization"},
                       ]}})
    requires = [{"contract": "org.ozma.controller.core", "major": 1, "min_minor": 4}]
    if not library_dropped:
        requires.append({"contract": "org.ozma.controller.video-streams", "major": 1, "min_minor": 0})
    manifest = {
        "manifest": {
            "id": "media", "contract": {"major": 1, "minor": abi_minor},
            "requires": requires,
            "routes": routes,
        }
    }
    (media / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\\n")
    still = "" if library_dropped else "- Still required: `org.ozma.controller.video-streams`\\n\\n"
    contract = (f"Generated contract\\n\\nContract ABI 1.{abi_minor}\\n\\n"
                + still +
                "| `gpu_order` | `nvenc_child_environment` |\\n")
    (media / "contract.md").write_text(contract)
    (media / "contract.schema.json").write_text("{}\\n")
    inventory = {"a3_controller_inventory_sha256": capmap["inventory"]["controller_inventory_sha256"]}
    (media / "inventory.json").write_text(json.dumps(inventory, indent=2) + "\\n")
    prov_path = media / "fixtures/PROVENANCE.json"
    if not prov_path.is_file():
        prov_path = REPO / "capabilities/media/fixtures/PROVENANCE.json"
    prov = json.loads(prov_path.read_text())
    return {
        "contract_minor": abi_minor,
        "routes": len(routes), "operations": len(routes), "issues": 2,
        "library_edges": [{"library": "ozma-media-probe", "replaces_requirement": "video-streams",
                           "contract_requirement_dropped": library_dropped}],
        "fixtures": {f["copy"]: f["sha256"] for f in prov["files"]},
        "a3_inventory_sha256": capmap["inventory"]["controller_inventory_sha256"],
    }
def build_core(out, abi_minor):
    core = out / "core"
    core.mkdir(parents=True, exist_ok=True)
    (core / "core.json").write_text(json.dumps({
        "contract": {"major": 1, "minor": abi_minor}, "abi_served": abi_minor,
    }, indent=2) + "\\n")
    (core / "contract.md").write_text(f"Generated core contract\\n\\nContract ABI 1.{abi_minor}\\n")
    (core / "contract.schema.json").write_text("{}\\n")
    return {"contract_minor": abi_minor, "routes": 3, "operations": 4, "issues": 0}
def main():
    if "--check" in sys.argv:
        print("stale: synthetic")
        return 1
    abi16 = "--media-abi16-candidate" in sys.argv
    out = Path(sys.argv[sys.argv.index("--out") + 1])
    if "--all" in sys.argv:
        pd = REPO / "capabilities/power-devices/overrides.json"
        if pd.is_file():
            dropped = json.loads(pd.read_text()).get("dropped_edges", {})
            if any(str(key).endswith("controller/main.py:328") for key in dropped):
                print(
                    "error: power-devices/overrides.json: dropped_edges match no A2 edge from power-devices: "
                    "['rpc bluetooth.on_scenario_switch controller/main.py:328', "
                    "'rpc motion.on_scenario_switch controller/main.py:328']",
                    file=sys.stderr,
                )
                return 2
        cams = REPO / "capabilities/cameras/overrides.json"
        if cams.is_file():
            dropped = json.loads(cams.read_text()).get("dropped_edges", {})
            if "event event_queue=state.events controller/main.py:819" in dropped:
                print(
                    "error: cameras/overrides.json: dropped_edges match no A2 edge from cameras: "
                    "['event event_queue=state.events controller/main.py:819']",
                    file=sys.stderr,
                )
                return 2
        out.mkdir(parents=True, exist_ok=True)
        core_entry = build_core(out, 5)
        media_entry = build_media(out, 2, library_dropped=True)
        (out / "index.json").write_text(json.dumps(
            {"capabilities": {"core": core_entry, "media": media_entry}}, indent=2) + "\\n")
        (out / "local-policy.json").write_text("{}\\n")
        blockers = Path(sys.argv[sys.argv.index("--blockers") + 1])
        blockers.parent.mkdir(parents=True, exist_ok=True)
        blockers.write_text(
            "# Synthetic blockers\\n\\n"
            "| `ozma-media-probe` | media | media, video-streams | - | yes | **yes** |\\n")
        print("core: routes=3 operations=4 issues=0")
        print("media: routes=6 operations=6 issues=2 reviewed=0 route_set_equal=True")
        return 0
    if abi16:
        if "--cap" not in sys.argv or sys.argv[sys.argv.index("--cap") + 1] != "media":
            print("error: candidate flag requires --cap media", file=sys.stderr)
            return 2
        if out.exists() and any(out.iterdir()):
            print("error: candidate --out must be absent or empty", file=sys.stderr)
            return 2
        out.mkdir(parents=True, exist_ok=True)
        media_entry = build_media(out, 6)
        core_entry = build_core(out, 6)
        (out / "index.json").write_text(json.dumps(
            {"capabilities": {"core": core_entry, "media": media_entry}}, indent=2) + "\\n")
        (out / "local-policy.json").write_text("{}\\n")
    else:
        out.mkdir(parents=True, exist_ok=True)
        media_entry = build_media(out, 2)
        (out / "index.json").write_text(json.dumps(
            {"capabilities": {"media": media_entry}}, indent=2) + "\\n")
    print("media: routes=4 operations=4 issues=2 reviewed=0 route_set_equal=True")
    print("  - library `ozma-media-probe` replaces `media` -> `video-streams`, but A2 edge import `routing.probe.<module>,ProbeError,run_bounded_output` is not an import of its API")
    print("  - MEDIA-SIGNOFF: pending")
    print("route scope changes against the previous output: 4")
    return 0
if __name__ == "__main__":
    raise SystemExit(main())
''')
    _write(root / "scripts" / "gen-controller-openapi.py", "# stub\n")
    _write(root / "scripts" / "check_media_cutover.py", '''#!/usr/bin/env python3
import json, re, sys
from pathlib import Path
REPO = Path(__file__).resolve().parents[2]
REQUIRED_ABI_MAJOR = 1
REQUIRED_ABI_MINOR = 6
REQUIRED_SDK_REVISION = 9
def main():
    repo = Path(sys.argv[sys.argv.index("--repo") + 1])
    manifest = json.loads((repo / "capabilities/media/manifest.json").read_text())["manifest"]
    blockers = []
    if manifest["contract"]["minor"] < REQUIRED_ABI_MINOR:
        blockers.append({"gate": "manifest_abi", "status": "fail",
                         "code": "abi.manifest_minor_below_required",
                         "message": "manifest below ABI 1.6"})
    print(json.dumps({
        "schema": "ozma.media-cutover-evidence-check/1",
        "status": "blocked",
        "automated_checks_passed": False,
        "cutover_ready": False,
        "manual_gates_pending": ["formal_b1"],
        "summary": {"gates": 1, "passed": 0, "failed": 1, "manual_required": 0, "blockers": len(blockers)},
        "gates": [{"id": "manifest_abi", "kind": "automated", "status": "fail",
                   "summary": "synthetic ABI gap", "findings": blockers}],
    }))
    return 1
if __name__ == "__main__":
    raise SystemExit(main())
''')

    _write(root / "docs" / "openapi-controller.json", _json({"paths": {}}))
    _write(root / "docs" / "controller-migration" / "openapi-working-tree.json", _json({"paths": {
        "/api/v1/media/existing": {"get": {"operationId": "existing"}},
    }}))
    _write(root / "docs" / "controller-migration" / "ownership-map.json", "{}\n")
    _write(root / "docs" / "controller-migration" / "capability-map.json", "{}\n")
    _write(root / "docs" / "controller-migration" / "callback-graph.json", "{}\n")

    old_inventory = "f" * 64
    fixture_a = {"schema": "fixture", "controller_inventory_sha256": old_inventory, "cases": [1]}
    wire = {
        "schema": "org.ozma.media.rust-wire-parity/1",
        "credential_context": {
            "target": "A4.9 / SDK revision 9 / ABI 1.6",
            "status": "acceptance-vectors-pending-sdk-and-rust-implementation",
            "vectors": [{"id": "v"}],
        },
    }
    _write(root / "docs" / "media-migration" / "m0" / "fixtures" / "fixture.json", _json(fixture_a))
    _write(root / "docs" / "media-migration" / "m0" / "fixtures" / "rust-wire-parity.json", _json(wire))
    _write(root / "docs" / "media-migration" / "m0" / "fixtures" / "provider-rpc.json",
           _json({"schema": "fixture", "controller_inventory_sha256": old_inventory}))
    _write(root / "docs" / "media-migration" / "m0" / "capture.py", '''#!/usr/bin/env python3
import json, sys
from pathlib import Path
REPO = Path(__file__).resolve().parents[3]
OUT = Path(__file__).resolve().parent / "fixtures"
def render():
    ownership = json.loads((REPO / "docs/controller-migration/ownership-map.json").read_text())
    inventory = ownership["inventory"]["controller_inventory_sha256"]
    docs = {
        "fixture.json": {"schema": "fixture", "controller_inventory_sha256": inventory, "cases": [1]},
        "provider-rpc.json": {"schema": "fixture", "controller_inventory_sha256": inventory},
        "rust-wire-parity.json": {"schema": "org.ozma.media.rust-wire-parity/1", "controller_inventory_sha256": inventory,
                                  "credential_context": {"target": "A4.9 / SDK revision 9 / ABI 1.6",
                                                         "status": "acceptance-vectors-pending",
                                                         "vectors": [{"id": "v"}]}},
    }
    return {name: json.dumps(doc, indent=2, sort_keys=True) + "\\n" for name, doc in docs.items()}
def main():
    files = render()
    stale = [name for name, value in files.items()
             if not (OUT / name).exists() or (OUT / name).read_text() != value]
    if "--check" in sys.argv:
        if stale:
            print("stale: " + ", ".join(stale))
            return 1
        print("M0 fixtures up to date")
        return 0
    OUT.mkdir(parents=True, exist_ok=True)
    for name, value in files.items():
        (OUT / name).write_text(value, encoding="utf-8")
    print("captured: " + ", ".join(files))
    return 0
if __name__ == "__main__":
    raise SystemExit(main())
''')
    _write(root / "docs" / "media-migration" / "m0" / "README.md", "# current readme\n")

    _write(root / "capabilities" / "media" / "overrides.json", _json({"libraries": []}))
    _write(root / "capabilities" / "cameras" / "overrides.json", _json({
        "dropped_edges": {
            "event event_queue=state.events controller/main.py:819":
                "synthetic camera event_queue reason preserved (main.py:819)",
        },
    }))
    _write(root / "capabilities" / "power-devices" / "overrides.json", _json({
        "dropped_edges": {
            "rpc motion.on_scenario_switch controller/main.py:328": "synthetic reason motion preserved",
            "rpc bluetooth.on_scenario_switch controller/main.py:328": "synthetic reason bluetooth preserved",
        },
    }))
    _write(root / "capabilities" / "media" / "fixtures" / "m0" / "fixture.json",
           _json({"schema": "fixture", "controller_inventory_sha256": old_inventory, "cases": []}))
    old_prov = {
        "schema": candidate.PROVENANCE_SCHEMA,
        "source": "docs/media-migration/m0/fixtures",
        "capture": {
            "path": "docs/media-migration/m0/capture.py", "sha256": "1" * 64,
            "readme": "docs/media-migration/m0/README.md", "readme_sha256": "2" * 64,
        },
        "controller_inventory_sha256": "3" * 64,
        "copied_utc_date": "2026-12-15",
        "files": [{"copy": "m0/fixture.json",
                   "source": "docs/media-migration/m0/fixtures/fixture.json",
                   "sha256": _sha(_json({"schema": "fixture", "controller_inventory_sha256": old_inventory, "cases": []}).encode()),
                   "bytes": len(_json({"schema": "fixture", "controller_inventory_sha256": old_inventory, "cases": []}))}],
    }
    _write(root / "capabilities" / "media" / "fixtures" / "PROVENANCE.json", _json(old_prov))
    _write(root / "capabilities" / "media" / "SIGNOFF.md", "# synthetic signoff\n")
    _write(root / "capabilities" / "core" / "overrides.json", _json({"local_policy": {}}))
    _write(root / "capabilities" / "core" / "core.json", _json({"contract": {"major": 1, "minor": 5}}))
    _write(root / "capabilities" / "BLOCKERS.md", "# synthetic blockers\n")
    for rel in candidate.OPTIONAL_DOC_FILES:
        _write(root / rel, "# synthetic\n")


def test_snapshot_and_cli_guard_never_write_repo(tmp_path):
    repo = tmp_path / "repo"
    _build_fake_repo(repo)
    before = _tree_hashes(repo)
    inside_out = repo / "candidate-output"
    with pytest.raises(candidate.CandidateError):
        candidate.prepare_candidate(repo, inside_out)
    assert not inside_out.exists()

    existing = tmp_path / "existing"
    existing.mkdir()
    (existing / "keep.txt").write_text("keep\n")
    with pytest.raises(candidate.CandidateError):
        candidate.prepare_candidate(repo, existing)
    assert (existing / "keep.txt").read_text() == "keep\n"

    work = tmp_path / "work"
    work.mkdir()
    snapshot = candidate.snapshot_repo(repo, work)
    independent = []
    for path in sorted((repo / "controller").rglob("*.py")):
        rel = path.relative_to(repo / "controller")
        if any(part in {"tests", "__pycache__", "node_modules"} for part in rel.parts):
            continue
        independent.append((path.relative_to(repo).as_posix(), _sha(path.read_bytes())))
    blob = "".join(f"{name}\t{digest}\n" for name, digest in sorted(independent)).encode()
    assert snapshot["observed_controller_inventory_sha256"] == _sha(blob)
    assert snapshot["observed_controller_file_count"] == len(independent)
    assert _tree_hashes(repo) == before
    assert (work / "controller" / "api.py").read_bytes() == (repo / "controller" / "api.py").read_bytes()


def test_module_rows_explicit_inferred_and_unresolved(tmp_path):
    work = tmp_path / "work"
    _write(work / "controller" / "api.py", "X = 1\n")
    _write(work / "controller" / "media_playback.py", "X = 1\n")
    _write(work / "controller" / "media_new_feature.py", "X = 1\n")
    _write(work / "controller" / "unclassified_tool.py", "X = 1\n")
    table = 'MODULE_TABLE: dict[str, tuple[str, str]] = {\n    "api": ("core", "x"),\n}\n'
    _write(work / "tools" / "controller_migration" / "capability_map.py", table)
    keys = candidate.parse_module_table_keys(table)
    rows, unresolved = candidate.derive_module_rows(work, keys)
    assert rows["media_playback"]["owner"] == "media"
    assert rows["media_playback"]["source"] == "explicit-reviewed-candidate"
    assert rows["media_new_feature"]["source"] == "inferred-prefix"
    assert unresolved == ["unclassified_tool"]

    table_without_unknown = 'MODULE_TABLE: dict[str, tuple[str, str]] = {\n    "api": ("core", "x"),\n}\n'
    (work / "controller" / "unclassified_tool.py").unlink()
    patch = candidate.patch_capability_map(work, rows)
    patched_text = (work / "tools" / "controller_migration" / "capability_map.py").read_text()
    assert '"media_playback": ("media",' in patched_text
    assert patch["added"] is True
    assert patch["diff"].startswith("--- a/tools/controller_migration/capability_map.py")
    assert table_without_unknown != patched_text


def test_fixture_candidate_copies_sources_and_refreshes_provenance(tmp_path):
    work = tmp_path / "work"
    src_dir = work / "docs" / "media-migration" / "m0"
    old_inventory = "a" * 64
    _write(src_dir / "fixtures" / "one.json",
           _json({"schema": "f", "controller_inventory_sha256": old_inventory, "cases": [1, 2]}))
    _write(src_dir / "fixtures" / "two.json",
           _json({"schema": "f", "controller_inventory_sha256": old_inventory, "cases": [3]}))
    _write(src_dir / "capture.py", "capture-current\n")
    _write(src_dir / "README.md", "readme-current\n")
    copy_dir = work / "capabilities" / "media" / "fixtures" / "m0"
    _write(copy_dir / "one.json", _json({"schema": "f", "controller_inventory_sha256": old_inventory, "cases": []}))
    _write(copy_dir / "stale-extra.json", "{}\n")
    old_prov = {
        "schema": candidate.PROVENANCE_SCHEMA,
        "source": "docs/media-migration/m0/fixtures",
        "capture": {"path": "docs/media-migration/m0/capture.py", "sha256": "b" * 64,
                    "readme": "docs/media-migration/m0/README.md", "readme_sha256": "c" * 64},
        "controller_inventory_sha256": "d" * 64,
        "files": [],
    }
    _write(work / "capabilities" / "media" / "fixtures" / "PROVENANCE.json", _json(old_prov))

    report = candidate.prepare_fixture_candidate(work, "2026-12-24")
    assert report["source_fixture_count"] == 2
    assert report["existing_missing_copies"] == ["m0/two.json"]
    assert [d["copy"] for d in report["existing_source_drift"]] == ["m0/one.json"]
    assert report["captured_fixture_inventory_sha256"] == old_inventory
    assert report["source_capture_sha256"] == _sha(b"capture-current\n")
    assert report["source_readme_sha256"] == _sha(b"readme-current\n")
    assert sorted(p.name for p in copy_dir.glob("*.json")) == ["one.json", "two.json"]
    assert (copy_dir / "one.json").read_bytes() == (src_dir / "fixtures" / "one.json").read_bytes()
    assert (copy_dir / "two.json").read_bytes() == (src_dir / "fixtures" / "two.json").read_bytes()
    prov = json.loads((work / "capabilities/media/fixtures/PROVENANCE.json").read_text())
    assert prov["schema"] == candidate.PROVENANCE_SCHEMA
    assert prov["controller_inventory_sha256"] == old_inventory
    assert prov["capture"]["sha256"] == report["source_capture_sha256"]
    assert prov["capture"]["readme_sha256"] == report["source_readme_sha256"]
    assert {entry["copy"] for entry in prov["files"]} == {"m0/one.json", "m0/two.json"}
    assert prov["copied_utc_date"] == "2026-12-24"


def test_analyze_candidate_reports_scopes_provenance_dependency_and_abi_gaps(tmp_path):
    work = tmp_path / "work"
    routes = [
        ("GET", "/api/v1/media/continue-watching", "read", "list_media_continue_watching"),
        ("GET", "/api/v1/media/playback", "read", "read_media_playback_session"),
        ("POST", "/api/v1/media/playback/open", "write", "open_media_playback_session"),
        ("POST", "/api/v1/media/playback/event", "write", "record_media_playback_event"),
        ("GET", "/api/v1/media/hls-jobs/{job_id}", "read", "get_media_hls_job"),
    ]
    ownership = {"paths": {
        path: {
            "owner": "media",
            "operations": [{"method": method, "handler": handler,
                            "location": "controller/api.py:1", "modules": ["media_playback"]}],
        }
        for method, path, _scope, handler in routes
    }}
    _write(work / "docs/controller-migration/ownership-map.json", _json(ownership))
    capmap = {
        "inventory": {"controller_inventory_sha256": "9" * 64},
        "gate": {"pass": False, "core_owned_paths_with_rpc_to_capability": [{"path": "/api/v1/nodes"}]},
    }
    _write(work / "docs/controller-migration/capability-map.json", _json(capmap))
    _write(work / "docs/controller-migration/callback-graph.json", _json({
        "gate": {"pass": True},
        "edges": [{"consumer": "media", "producer": "video-streams", "kind": "import",
                   "symbol": "<module>,ProbeError,run_bounded_output",
                   "producer_module": "routing.probe", "source": "controller/media_hls.py:22"}],
    }))
    _write(work / "docs/controller-migration/openapi-working-tree.json", _json({"paths": {}}))
    manifest_routes = [
        {"id": f"media.route.{idx}", "path": path, "methods": [method], "scope": scope, "kind": "http"}
        for idx, (method, path, scope, _handler) in enumerate(routes)
    ]
    for path in ("/Videos/{item_id}/stream", "/emby/Videos/{item_id}/stream"):
        manifest_routes.append({
            "id": "stream-" + path, "path": path, "methods": ["GET"], "auth": "none",
            "credential": {"kind": "jellyfin_stream", "sources": [
                {"in": "query", "name": "api_key"},
                {"in": "header", "name": "x-emby-token"},
                {"in": "header", "name": "authorization"},
            ]},
        })
    _write(work / "capabilities/media/manifest.json", _json({"manifest": {
        "id": "media", "contract": {"major": 1, "minor": 2},
        "requires": [{"contract": "org.ozma.controller.core", "major": 1, "min_minor": 4},
                     {"contract": "org.ozma.controller.video-streams", "major": 1, "min_minor": 0}],
        "routes": manifest_routes,
    }}))
    _write(work / "capabilities/media/contract.md",
           "Contract ABI 1.2\n\n- Still required: `org.ozma.controller.video-streams`\n\n"
           "| `gpu_order` | `nvenc_child_environment` |\n")
    _write(work / "capabilities/media/inventory.json",
           _json({"a3_controller_inventory_sha256": "9" * 64}))
    _write(work / "capabilities/media/fixtures/PROVENANCE.json",
           _json({"controller_inventory_sha256": "f" * 64}))
    _write(work / "capabilities/index.json", _json({"capabilities": {"media": {
        "contract_minor": 2,
        "library_edges": [{"library": "ozma-media-probe", "replaces_requirement": "video-streams",
                           "contract_requirement_dropped": False}],
    }}}))
    _write(work / "capabilities/core/core.json", _json({"contract": {"major": 1, "minor": 5}}))
    _write(work / "tools/controller_migration/manifest_gen.py",
           'ABI_SERVED = {"major": 1, "minor": 5}\n')
    _write(work / "scripts/check_media_cutover.py",
           "REQUIRED_ABI_MAJOR = 1\nREQUIRED_ABI_MINOR = 6\nREQUIRED_SDK_REVISION = 9\n")
    _write(work / "docs/media-migration/m0/fixtures/rust-wire-parity.json", _json({
        "credential_context": {"target": "A4.9 / SDK revision 9 / ABI 1.6",
                               "status": "acceptance-vectors-pending",
                               "vectors": [{"id": str(i)} for i in range(12)]},
    }))
    _write(work / "capabilities/media/fixtures/m0/rust-wire-parity.json", _json({
        "credential_context": {"target": "A4.9 / SDK revision 9 / ABI 1.6",
                               "status": "acceptance-vectors-pending",
                               "vectors": [{"id": str(i)} for i in range(12)]},
    }))
    _write(work / "logs/manifest_gen.stdout",
           "media: routes=6 operations=6 issues=2 reviewed=0 route_set_equal=True\n"
           "  - library `ozma-media-probe` replaces `media` -> `video-streams`, but A2 edge import "
           "`routing.probe.<module>,ProbeError,run_bounded_output` is not an import of its API\n"
           "  - MEDIA-SIGNOFF: pending\n"
           "route scope changes against the previous output: 4\n")
    _write(work / "candidate-previous-manifest.json", _json({"manifest": {"routes": [
        {"path": "/api/v1/media/existing", "methods": ["GET"], "scope": "read"}
    ]}}))

    snapshot = {"observed_controller_inventory_sha256": "9" * 64}
    analysis = candidate.analyze_candidate(work, snapshot, "2026-12-24")
    assert {key: value["derived_scope"] for key, value in analysis["new_routes"].items()} == {
        "GET /api/v1/media/continue-watching": "read",
        "GET /api/v1/media/playback": "read",
        "POST /api/v1/media/playback/open": "write",
        "POST /api/v1/media/playback/event": "write",
        "GET /api/v1/media/hls-jobs/{job_id}": "read",
    }
    assert all(route["scope_matches"] and route["handler_matches"]
               for route in analysis["new_routes"].values())
    assert analysis["route_scope_changes_from_previous_manifest"] == [
        {"method": "GET", "path": "/Videos/{item_id}/stream", "old": None, "new": "auth none"},
        {"method": "GET", "path": "/api/v1/media/continue-watching", "old": None, "new": "read"},
        {"method": "GET", "path": "/api/v1/media/existing", "old": "read", "new": None},
        {"method": "GET", "path": "/api/v1/media/hls-jobs/{job_id}", "old": None, "new": "read"},
        {"method": "GET", "path": "/api/v1/media/playback", "old": None, "new": "read"},
        {"method": "POST", "path": "/api/v1/media/playback/event", "old": None, "new": "write"},
        {"method": "POST", "path": "/api/v1/media/playback/open", "old": None, "new": "write"},
        {"method": "GET", "path": "/emby/Videos/{item_id}/stream", "old": None, "new": "auth none"},
    ]
    dep = analysis["dependency_gaps"]
    assert dep["video_streams_contract_required"] is True
    assert dep["library_edge_contract_requirement_dropped"] is False
    assert dep["contract_md_still_requires_video_streams"] is True
    assert dep["contract_md_has_gpu_order_library_row"] is True
    assert any("<module>" in issue for issue in dep["candidate_manifest_issues"])
    abi = analysis["abi_gaps"]
    assert abi["required_abi_minor_by_checker"] == 6
    assert abi["candidate_manifest_minor"] == 2
    assert abi["candidate_core_minor"] == 5
    assert abi["manifest_gen_abi_served_minor"] == 5
    assert abi["manifest_gen_has_abi_1_6_or_ordered_credentials"] is False
    assert abi["manifest_minor_below_required"] is True
    assert abi["core_minor_below_required"] is True
    assert abi["candidate_copied_rust_wire_credential_context_present"] is True
    assert abi["source_rust_wire_credential_vector_count"] == 12
    assert all(item["ordered_sources_match"]
               for item in abi["direct_stream_credential_orders"].values())
    assert analysis["candidate_provenance_controller_inventory_sha256"] == "f" * 64
    assert analysis["a3_gates"]["world"]["candidate_provenance_matches_a3"] is False


def test_prepare_candidate_end_to_end_in_fake_worktree(tmp_path):
    repo = tmp_path / "repo"
    _build_fake_repo(repo)
    before = _tree_hashes(repo)
    out = tmp_path / "candidate-out"
    report = candidate.prepare_candidate(repo, out, as_of="2026-12-24")

    assert _tree_hashes(repo) == before
    assert report["schema"] == candidate.REPORT_SCHEMA
    assert report["read_only_checkout"] is True
    assert report["live_calls"] is False
    input_hashes = report["snapshot"]["input_hashes"]
    assert input_hashes["docs/media-migration/m0/capture.py"] == _sha(
        (repo / "docs/media-migration/m0/capture.py").read_bytes()
    )
    assert input_hashes["capabilities/media/overrides.json"] == _sha((repo / "capabilities/media/overrides.json").read_bytes())
    assert input_hashes["capabilities/media/fixtures/PROVENANCE.json"] == _sha(
        (repo / "capabilities/media/fixtures/PROVENANCE.json").read_bytes()
    )
    assert "docs/media-migration/m0/fixtures/provider-rpc.json" in input_hashes
    assert "docs/controller-migration/openapi-working-tree.json" in input_hashes
    assert report["openapi_diagnostics"]["stale_before"] is True
    assert report["openapi_diagnostics"]["diff"]["added_paths"] == [
        "/api/v1/media/continue-watching",
        "/api/v1/media/hls-jobs/{job_id}",
        "/api/v1/media/playback",
        "/api/v1/media/playback/event",
        "/api/v1/media/playback/open",
    ]
    for route in report["analysis"]["new_routes"].values():
        assert route["present_in_candidate_manifest"] is True
        assert route["scope_matches"] is True
    rows = report["module_ownership_candidate"]["patch"]["rows"]
    assert set(rows) >= {
        "media_playback", "core_node_http", "media_owner_trace",
        "media_playback_sqlite", "media_receiver_owner",
        "media_playback_config", "media_receiver_api",
        "media_discovery_config", "media_hls_jobs",
    }
    assert rows["media_playback"]["source"] == "explicit-reviewed-candidate"
    assert rows["media_playback_config"]["source"] == "explicit-reviewed-candidate"
    assert rows["media_receiver_api"]["source"] == "explicit-reviewed-candidate"
    assert rows["media_discovery_config"] == {
        "owner": "media",
        "reason": "candidate reviewed input: media-owned Seerr discovery settings and principal binding",
        "source": "explicit-reviewed-candidate",
    }
    assert rows["media_hls_jobs"] == {
        "owner": "media",
        "reason": "candidate reviewed input: media-owned asynchronous HLS preparation job queue",
        "source": "explicit-reviewed-candidate",
    }
    assert report["module_ownership_candidate"]["unresolved_missing_modules"] == []

    receiver_modules = report["receiver_modules"]
    assert receiver_modules["present"] == {
        "media_playback_config.py": True, "media_receiver_api.py": True,
    }
    assert receiver_modules["all_present"] is True
    assert receiver_modules["final_run_required"] is False
    assert report["receiver_opt_in"]["status"] == "captured"
    assert report["receiver_opt_in"]["env_key"] == "OZMA_MEDIA_KODI_DEVICE_ID"
    assert report["receiver_opt_in"]["env_value"] == candidate.DEFAULT_RECEIVER_DEVICE_ID
    assert report["receiver_opt_in"]["provider_network_calls"] is False
    assert {key: route["derived_scope"] for key, route in report["receiver_opt_in"]["routes"].items()} == {
        "GET /api/v1/media/receiver": "read",
        "POST /api/v1/media/receiver/play": "write",
        "POST /api/v1/media/receiver/control": "write",
    }
    assert all(route["scope_matches"] for route in report["receiver_opt_in"]["routes"].values())
    assert all(not route["present_in_candidate_manifest"]
               for route in report["analysis"]["receiver_routes_default"].values())
    default_manifest = json.loads(
        (out / "candidate/capabilities/media/manifest.json").read_text()
    )["manifest"]
    opt_in_manifest = json.loads(
        (out / "candidate/opt-in/capabilities/media/manifest.json").read_text()
    )["manifest"]
    default_paths = {route["path"] for route in default_manifest["routes"]}
    opt_in_paths = {route["path"] for route in opt_in_manifest["routes"]}
    assert "/api/v1/media/receiver" not in default_paths
    assert {"/api/v1/media/receiver", "/api/v1/media/receiver/play",
            "/api/v1/media/receiver/control"} <= opt_in_paths
    assert len(opt_in_manifest["routes"]) == len(default_manifest["routes"]) + 3
    assert (out / "candidate/opt-in/capabilities/media/manifest.json").is_file()
    assert (out / "logs/opt-in/manifest_generate.txt").is_file()
    assert report["analysis"]["abi_gaps"]["candidate_manifest_minor"] == 2
    assert report["analysis"]["abi_gaps"]["required_abi_minor_by_checker"] == 6
    hls_route = report["analysis"]["new_routes"]["GET /api/v1/media/hls-jobs/{job_id}"]
    assert hls_route["derived_scope"] == "read"
    assert hls_route["scope_matches"] is True
    assert hls_route["handler"] == "get_media_hls_job"
    assert hls_route["handler_matches"] is True
    assert report["analysis"]["dependency_gaps"]["video_streams_contract_required"] is True
    assert report["analysis"]["provenance_gaps"]["existing_missing_copies"] == [
        "m0/provider-rpc.json", "m0/rust-wire-parity.json",
    ]
    assert report["candidate_cutover_check"]["cutover_ready"] is False
    assert report["candidate_cutover_check"]["status"] == "blocked"

    # Isolated candidate outputs exist and include regenerated + provenance files.
    assert (out / "report.json").is_file()
    assert (out / "report.md").is_file()
    assert (out / "logs" / "openapi_check_before.txt").is_file()
    assert (out / "candidate" / "patches" / "capability_map.module_rows.patch").is_file()
    assert (out / "candidate" / "capabilities/media/manifest.json").is_file()
    assert (out / "candidate" / "capabilities/media/fixtures/m0/provider-rpc.json").is_file()
    assert (out / "candidate" / "docs/controller-migration/openapi-working-tree.json").is_file()
    prov = json.loads((out / "candidate/capabilities/media/fixtures/PROVENANCE.json").read_text())
    assert {entry["copy"] for entry in prov["files"]} == {
        "m0/fixture.json", "m0/provider-rpc.json", "m0/rust-wire-parity.json",
    }
    capmap = json.loads((out / "candidate/docs/controller-migration/capability-map.json").read_text())
    assert "media_playback" in capmap["module_table_keys"]
    manifest = json.loads((out / "candidate/capabilities/media/manifest.json").read_text())["manifest"]
    assert manifest["contract"] == {"major": 1, "minor": 2}
    assert any(r.get("path") == "/api/v1/media/continue-watching" for r in manifest["routes"])

    # Running into an existing output directory is refused and leaves it intact.
    marker = out / "marker.txt"
    marker.write_text("keep\n")
    with pytest.raises(candidate.CandidateError):
        candidate.prepare_candidate(repo, out, as_of="2026-12-24")
    assert marker.read_text() == "keep\n"


def test_conditional_receiver_scan_patch_only_applies_when_needed(tmp_path):
    work = tmp_path / "work"
    _write(work / "controller/media_receiver_api.py", "x = 1\n")
    original = (
        "#!/usr/bin/env python3\n"
        "import json\n"
        "def main():\n"
        "    for f in files:\n"
        "        if \"__pycache__\" in f.parts:\n"
        "            continue\n"
        "        pass\n"
    )
    path = work / "tools/controller_migration/ownership_map.py"
    _write(path, original)
    result = candidate.patch_conditional_receiver_scanning(work)
    assert result["applied"] is True
    patched = path.read_text()
    assert "import os" in patched
    assert f'os.environ.get("OZMA_MEDIA_KODI_DEVICE_ID", "").strip()' in patched
    assert 'if f.name == "media_receiver_api.py" and not receiver_enabled:' in patched
    assert result["diff"].startswith("--- a/tools/controller_migration/ownership_map.py")
    second = candidate.patch_conditional_receiver_scanning(work)
    assert second["applied"] is False
    assert "already handles" in second["reason"]
    assert path.read_text() == patched


def test_missing_receiver_modules_report_final_run_required(tmp_path):
    repo = tmp_path / "repo"
    _build_fake_repo(repo, receiver_modules=False)
    before = _tree_hashes(repo)
    out = tmp_path / "candidate-out"
    report = candidate.prepare_candidate(repo, out, as_of="2026-12-24")

    assert _tree_hashes(repo) == before
    modules = report["receiver_modules"]
    assert modules["present"] == {
        "media_playback_config.py": False, "media_receiver_api.py": False,
    }
    assert modules["all_present"] is False
    assert modules["final_run_required"] is True
    assert "media_playback_config.py" in modules["note"]
    assert "media_receiver_api.py" in modules["note"]
    opt_in = report["receiver_opt_in"]
    assert opt_in["status"] == "not_run_missing_modules"
    assert opt_in["final_run_required"] is True
    assert set(opt_in["routes"]) == {
        "GET /api/v1/media/receiver",
        "POST /api/v1/media/receiver/play",
        "POST /api/v1/media/receiver/control",
    }
    assert all(route["present_in_candidate_manifest"] is False
               for route in opt_in["routes"].values())
    assert opt_in["expected_routes"] == {
        "GET /api/v1/media/receiver": {"scope": "read"},
        "POST /api/v1/media/receiver/play": {"scope": "write"},
        "POST /api/v1/media/receiver/control": {"scope": "write"},
    }
    assert not (out / "candidate/opt-in").exists()
    assert "receiver_api" not in report["module_ownership_candidate"]["patch"]["rows"]
    assert all(route["present_in_candidate_manifest"] is False
               for route in report["analysis"]["receiver_routes_default"].values())


def test_repair_dropped_edge_line_drift_requires_unique_exact_match(tmp_path):
    work = tmp_path / "work"
    edges = [
        {"consumer": "automation", "producer": "power-devices", "kind": "rpc",
         "symbol": "bluetooth.on_scenario_switch", "producer_module": "bluetooth",
         "source": "controller/main.py:370", "pass": "P3-wiring"},
        {"consumer": "automation", "producer": "power-devices", "kind": "rpc",
         "symbol": "motion.on_scenario_switch", "producer_module": "motion",
         "source": "controller/main.py:371"},
        {"consumer": "control-surfaces", "producer": "power-devices", "kind": "rpc",
         "symbol": "motion.on_scenario_switch", "producer_module": "motion",
         "source": "controller/main.py:372"},
    ]
    _write(work / "docs/controller-migration/callback-graph.json", _json({"edges": edges}))
    overrides_path = work / "capabilities/power-devices/overrides.json"
    _write(overrides_path, _json({"dropped_edges": {
        "rpc bluetooth.on_scenario_switch controller/main.py:328": "keep bluetooth reason",
        "rpc motion.on_scenario_switch controller/main.py:328": "keep ambiguous reason",
        "rpc gone.on_scenario_switch controller/main.py:328": "keep gone reason",
    }}))
    result = candidate.repair_dropped_edge_line_drift(work)
    assert result["applied"] is True
    assert len(result["patches"]) == 1
    assert [entry["old_key"] for entry in result["repairs"]] == [
        "rpc bluetooth.on_scenario_switch controller/main.py:328",
    ]
    assert result["repairs"][0]["new_key"] == (
        "rpc bluetooth.on_scenario_switch controller/main.py:370"
    )
    assert result["repairs"][0]["match"]["producer"] == "power-devices"
    assert result["repairs"][0]["match"]["producer_module"] == "bluetooth"
    assert {entry["old_key"] for entry in result["rejected"]} == {
        "rpc motion.on_scenario_switch controller/main.py:328",
        "rpc gone.on_scenario_switch controller/main.py:328",
    }
    assert all(entry["match_count"] == 2 for entry in result["rejected"]
               if "motion.on_scenario_switch" in entry["old_key"])
    assert all(entry["match_count"] == 0 for entry in result["rejected"]
               if "gone.on_scenario_switch" in entry["old_key"])
    updated = json.loads(overrides_path.read_text())["dropped_edges"]
    assert updated == {
        "rpc bluetooth.on_scenario_switch controller/main.py:370": "keep bluetooth reason",
        "rpc motion.on_scenario_switch controller/main.py:328": "keep ambiguous reason",
        "rpc gone.on_scenario_switch controller/main.py:328": "keep gone reason",
    }
    assert "controller/main.py:370" in result["patches"][0]["diff"]


def test_repair_event_arguments_module_and_ambiguity_fail_closed(tmp_path):
    work = tmp_path / "event-work"
    edges = [
        {"consumer": "core", "producer": "cameras", "kind": "event",
         "symbol": "event_queue=state.events", "producer_module": "camera_recording",
         "consumer_module": "state", "topic": "*",
         "source": "controller/main.py:861",
         "detail": "publishes onto the shared AppState.events queue"},
        {"consumer": "core", "producer": "cameras", "kind": "event",
         "symbol": "event_queue=state.other", "producer_module": "camera_recording",
         "consumer_module": "state", "topic": "*",
         "source": "controller/main.py:862"},
        {"consumer": "automation", "producer": "power-devices", "kind": "rpc",
         "symbol": "bluetooth.on_scenario_switch", "producer_module": "motion",
         "consumer_module": "scenarios", "source": "controller/main.py:370"},
    ]
    _write(work / "docs/controller-migration/callback-graph.json", _json({"edges": edges}))
    cameras_path = work / "capabilities/cameras/overrides.json"
    camera_reason = "original camera reason: `main.py:819` event_queue=state.events"
    _write(cameras_path, _json({"dropped_edges": {
        "event event_queue=state.events controller/main.py:819": camera_reason,
    }}))
    power_path = work / "capabilities/power-devices/overrides.json"
    _write(power_path, _json({"dropped_edges": {
        "rpc bluetooth.on_scenario_switch controller/main.py:328": "keep module mismatch",
    }}))
    result = candidate.repair_dropped_edge_line_drift(work)
    assert result["applied"] is True
    assert [entry["old_key"] for entry in result["repairs"]] == [
        "event event_queue=state.events controller/main.py:819",
    ]
    repaired = result["repairs"][0]
    assert repaired["new_key"] == (
        "event event_queue=state.events controller/main.py:861"
    )
    assert repaired["module"] == "camera_recording"
    assert repaired["caller"] == "camera_recording"
    assert repaired["callee"] is None
    assert repaired["event_arguments"] == {"event_queue": "state.events"}
    assert repaired["original_reason_sha256"] == _sha(
        json.dumps(camera_reason, sort_keys=True, ensure_ascii=False).encode("utf-8")
    )
    assert json.loads(cameras_path.read_text())["dropped_edges"] == {
        "event event_queue=state.events controller/main.py:861": camera_reason,
    }
    assert [entry["old_key"] for entry in result["rejected"]] == [
        "rpc bluetooth.on_scenario_switch controller/main.py:328",
    ]
    assert result["rejected"][0]["match_count"] == 0
    assert json.loads(power_path.read_text())["dropped_edges"] == {
        "rpc bluetooth.on_scenario_switch controller/main.py:328": "keep module mismatch",
    }

    # Two semantically identical camera event records in the same file are
    # ambiguous and must remain untouched (fail closed).
    ambiguous = tmp_path / "ambiguous-event-work"
    ambiguous_edges = [
        dict(edges[0], source="controller/main.py:861"),
        dict(edges[0], source="controller/main.py:900"),
    ]
    _write(ambiguous / "docs/controller-migration/callback-graph.json",
           _json({"edges": ambiguous_edges}))
    ambiguous_path = ambiguous / "capabilities/cameras/overrides.json"
    _write(ambiguous_path, _json({"dropped_edges": {
        "event event_queue=state.events controller/main.py:819": camera_reason,
    }}))
    ambiguous_result = candidate.repair_dropped_edge_line_drift(ambiguous)
    assert ambiguous_result["applied"] is False
    assert ambiguous_result["patches"] == []
    assert ambiguous_result["repairs"] == []
    assert ambiguous_result["rejected"][0]["match_count"] == 2
    assert ambiguous_result["rejected"][0]["matching_sources"] == [
        "controller/main.py:861", "controller/main.py:900",
    ]
    assert json.loads(ambiguous_path.read_text())["dropped_edges"] == {
        "event event_queue=state.events controller/main.py:819": camera_reason,
    }


def test_extract_generic_evidence_reads_plain_or_bold_blocker_dropped_cell(tmp_path):
    generic_out = tmp_path / "generic-out"
    _write(generic_out / "index.json", _json({"capabilities": {
        "media": {
            "library_edges": [{
                "library": "ozma-media-probe",
                "replaces_requirement": "video-streams",
                "contract_requirement_dropped": True,
            }],
        },
        "core": {},
    }}))
    _write(generic_out / "media" / "manifest.json", _json({"manifest": {
        "contract": {"major": 1, "minor": 2},
        "requires": [{"contract": "org.ozma.controller.core"}],
    }}))
    _write(generic_out / "core" / "core.json", _json({"contract": {"major": 1, "minor": 5}}))
    for cell, yes in (("yes", True), ("**yes**", True), ("no", False), ("**no**", False)):
        blockers = (
            "# Synthetic blockers\n\n"
            f"| `ozma-media-probe` | `media` | `media`, `video-streams` | - | "
            f"`media` -> `video-streams` | {cell} |\n"
        )
        evidence = candidate._extract_generic_evidence(generic_out, blockers, "0" * 64)
        assert evidence["blockers_library_edge_yes"] is yes
        assert f"| {cell} |" in evidence["blockers_library_edge_line"]
        assert evidence["establishes_library_edge"] is yes


def test_reviewed_node_lookup_digest_is_candidate_only(tmp_path, monkeypatch):
    from scripts import review_media_inventory as review

    assert review.reviewed_override_digest("core") == "0f9d9317c938c651d5687071a515e8c42225feae6d238455a2c0f8d7f07bba84"
    assert review.reviewed_override_digest("media") == review.digest(review.ROOT / review.MEDIA / "overrides.json")
    rel = "capabilities/core/overrides.json"
    _write(tmp_path / rel, (review.ROOT / rel).read_bytes() + b" ")
    monkeypatch.setattr(review, "ROOT", tmp_path)
    with pytest.raises(ValueError, match="core node lookup source changed"):
        review.reviewed_override_digest("core")


def _node_lookup_fixture(repo, monkeypatch):
    rel = "capabilities/core/overrides.json"
    _write(repo / rel, _json({"operations": {"nodes.get": {"legacy": ["state.get_node"]}}}))
    monkeypatch.setattr(candidate, "_NODE_LOOKUP_INPUTS", {rel: _sha((repo / rel).read_bytes())})
    return [
        dict(producer="core", consumer=owner, kind="rpc", source="controller/api.py:1324",
             proposed="org.ozma.controller.core/1#state.nodes.get", symbol="state.nodes.get",
             topic="", producer_module="state", consumer_module=module, aggregator=False,
             occurrences=count, detail=f"resolver callback {name} registered as {arg} on {router}",
             **{"pass": "P3-wiring"})
        for owner, module, name, arg, router, count in (
            ("home-iot", "esphome_bridge_api", "_require_esphome_scope", "require_scope", "build_router", 1),
            ("media", "media_receiver_api", "_media_playback_context", "build_receiver_router", "build_receiver_router", 2),
            ("msp-it", "node_component_distribution", "_require_node_component_admin", "build_router", "build_router", 1),
        )
    ]


def _add_node_callbacks(repo, monkeypatch):
    edges = _node_lookup_fixture(repo, monkeypatch)
    graph = repo / "tools/controller_migration/callback_graph.py"
    graph.write_text(graph.read_text().replace('"edges": [', f'"edges": {edges!r} + ['))


@pytest.mark.parametrize("change", ["extra", "duplicate", "missing", "detail", "occurrences", "wire"])
def test_node_lookup_rejects_drift_before_writing(tmp_path, monkeypatch, change):
    edges = _node_lookup_fixture(tmp_path, monkeypatch)
    if change == "extra":
        edges.append(dict(edges[0], consumer="other", symbol=""))
    elif change == "duplicate":
        edges[1] = edges[0]
    elif change == "missing":
        edges.pop()
    elif change == "wire":
        _write(tmp_path / "capabilities/core/overrides.json", "{}")
    else:
        edges[1][change] = "credential lookup" if change == "detail" else 3
    _write(tmp_path / "docs/controller-migration/callback-graph.json", _json({"edges": edges}))
    before = _tree_hashes(tmp_path)
    with pytest.raises(candidate.CandidateError, match="state.nodes.get review required"):
        candidate._map_candidate_node_lookup(tmp_path)
    assert _tree_hashes(tmp_path) == before


def test_media_abi16_candidate_generates_core_and_media_together(tmp_path, monkeypatch):
    # The Make target can find Python via a relative venv PATH entry.
    monkeypatch.setattr(candidate.sys, "executable", os.path.relpath(candidate.sys.executable))
    repo = tmp_path / "repo"
    _build_fake_repo(repo)
    _add_node_callbacks(repo, monkeypatch)
    before = _tree_hashes(repo)
    out = tmp_path / "candidate-out"
    report = candidate.prepare_candidate(
        repo, out, as_of="2026-12-24",
        recapture_m0=True, media_abi16_candidate=True,
    )

    assert _tree_hashes(repo) == before
    assert report["media_abi16_candidate"] is True
    for root in (out / "candidate", out / "candidate/opt-in"):
        patch = (root / "patches/core.nodes.get.patch").read_text()
        assert '+        "state.nodes.get"' in patch
        assert "api_token" not in patch
    abi = report["analysis"]["abi_gaps"]
    assert abi["candidate_manifest_minor"] == 6
    assert abi["candidate_core_minor"] == 6
    assert abi["candidate_contract_md_abi_minor"] == 6
    assert abi["manifest_minor_below_required"] is False
    assert abi["core_minor_below_required"] is False
    assert report["receiver_opt_in"]["media_abi16_candidate"] is True
    assert report["receiver_opt_in"]["abi_gaps"]["candidate_manifest_minor"] == 6
    assert report["receiver_opt_in"]["abi_gaps"]["candidate_core_minor"] == 6
    codes = [
        finding["code"]
        for gate in (report["candidate_cutover_check"] or {}).get("gates", [])
        for finding in gate.get("findings", [])
    ]
    assert not any(code.startswith("abi.") for code in codes)

    for subdir, hashes in (
        ("candidate", report["analysis"]["candidate_output_hashes"]),
        ("candidate/opt-in", report["receiver_opt_in"]["candidate_output_hashes"]),
    ):
        core_doc = json.loads((out / subdir / "capabilities/core/core.json").read_text())
        assert core_doc["contract"]["minor"] == 6
        assert (out / subdir / "capabilities/core/contract.md").is_file()
        assert (out / subdir / "capabilities/core/contract.schema.json").is_file()
        media = json.loads((out / subdir / "capabilities/media/manifest.json").read_text())["manifest"]
        assert media["contract"]["minor"] == 6
        index = json.loads((out / subdir / "capabilities/index.json").read_text())
        assert set(index["capabilities"]) == {"core", "media"}
        for rel in (
            "capabilities/core/core.json",
            "capabilities/core/contract.md",
            "capabilities/core/contract.schema.json",
            "capabilities/media/manifest.json",
        ):
            assert rel in hashes
            assert hashes[rel] == _sha((out / subdir / rel).read_bytes())

    log = (out / "logs/manifest_generate.txt").read_text()
    assert "--media-abi16-candidate" in log
    assert report["analysis"]["provenance_gaps"]["candidate_fixture_origin"] == (
        "recaptured-isolated-candidate"
    )
    assert report["receiver_opt_in"]["provenance_gaps"]["matches_candidate_a3"] is True
    counts = report["candidate_combined_counts"]
    assert counts["default"]["capabilities"] == ["core", "media"]
    assert counts["default"]["core"] == {
        "present": True, "routes": 3, "operations": 4, "issues": 0, "contract_minor": 6,
    }
    assert counts["default"]["media"]["routes"] == 7
    assert counts["default"]["combined"] == {"routes": 10, "operations": 11, "issues": 2}
    assert counts["opt-in"]["media"]["routes"] == 10
    assert counts["opt-in"]["combined"] == {"routes": 13, "operations": 14, "issues": 2}

    generic = report["generic_all_evidence"]
    for label, subdir in (("default", "candidate"), ("opt-in", "candidate/opt-in")):
        item = generic[label]
        assert item["establishes_library_edge"] is True
        assert item["generic_media_manifest_minor"] == 2
        assert item["candidate_media_manifest_minor"] == 6
        assert item["generic_core_contract_minor"] == 5
        assert item["candidate_core_contract_minor"] == 6
        assert item["blockers_library_edge_yes"] is True
        assert "`ozma-media-probe`" in item["blockers_library_edge_line"]
        assert (out / subdir / "generic-all/BLOCKERS.md").is_file()
        assert (out / subdir / "generic-all/summary.json").is_file()
        assert item["blockers_sha256"] == _sha(
            (out / subdir / "generic-all/BLOCKERS.md").read_bytes()
        )
        assert [attempt["returncode"] for attempt in item["attempts"]] == [2, 0]
        assert item["first_failure"]["returncode"] == 2
        assert "power-devices/overrides.json" in item["first_failure"]["error_line"]
        repair = item["repair"]
        assert repair["applied"] is True
        assert len(repair["repairs"]) == 3
        assert repair["rejected"] == []
        assert len(repair["steps"]) == 1
        assert item["bounded_repair_steps"] == 1
        assert item["max_attempts"] == 1 + candidate.MAX_GENERIC_ALL_REPAIR_RETRIES
        assert {entry["old_key"] for entry in repair["repairs"]} == {
            "rpc bluetooth.on_scenario_switch controller/main.py:328",
            "rpc motion.on_scenario_switch controller/main.py:328",
            "event event_queue=state.events controller/main.py:819",
        }
        by_old = {entry["old_key"]: entry for entry in repair["repairs"]}
        power = [
            entry for entry in repair["repairs"]
            if entry["capability"] == "power-devices"
        ]
        assert len(power) == 2
        assert all(entry["new_key"].endswith("controller/main.py:370") for entry in power)
        camera = by_old["event event_queue=state.events controller/main.py:819"]
        assert camera["new_key"] == (
            "event event_queue=state.events controller/main.py:861"
        )
        assert camera["owner"] == "cameras"
        assert camera["kind"] == "event"
        assert camera["caller"] == "camera_recording"
        assert camera["module"] == "camera_recording"
        assert camera["callee"] is None
        assert camera["event_arguments"] == {"event_queue": "state.events"}
        assert camera["match"]["topic"] == "*"
        assert camera["match"]["consumer_module"] == "state"
        assert camera["match"]["producer_module"] == "camera_recording"
        assert all(entry["reason_preserved"] is True for entry in repair["repairs"])
        patches_by_cap = {patch["capability"]: patch for patch in repair["patches"]}
        assert set(patches_by_cap) == {"cameras", "power-devices"}
        patch_file = out / subdir / "patches/power-devices.overrides.dropped_edges.patch"
        assert patch_file.is_file()
        patch_text = patch_file.read_text()
        assert "controller/main.py:328" in patch_text
        assert "controller/main.py:370" in patch_text
        assert "synthetic reason motion preserved" in patch_text
        assert patches_by_cap["power-devices"]["evidence_patch_sha256"] == _sha(
            patch_file.read_bytes()
        )
        camera_patch = out / subdir / "patches/cameras.overrides.dropped_edges.patch"
        assert camera_patch.is_file()
        camera_patch_text = camera_patch.read_text()
        assert "controller/main.py:819" in camera_patch_text
        assert "controller/main.py:861" in camera_patch_text
        assert "synthetic camera event_queue reason preserved (main.py:819)" in camera_patch_text
        assert patches_by_cap["cameras"]["evidence_patch_sha256"] == _sha(
            camera_patch.read_bytes()
        )
    assert "--all" in (out / "logs/generic_all_generate.txt").read_text()
    assert "--blockers" in (out / "logs/generic_all_generate.txt").read_text()
    assert (out / "logs/generic_all_generate_first.txt").is_file()
    # Tracked repo blockers file is untouched; fresh blockers came from temp.
    assert (repo / "capabilities/BLOCKERS.md").read_text() == "# synthetic blockers\n"
    # Tracked repo overrides are untouched (patches only in candidate).
    repo_pd = json.loads((repo / "capabilities/power-devices/overrides.json").read_text())
    assert set(repo_pd["dropped_edges"]) == {
        "rpc motion.on_scenario_switch controller/main.py:328",
        "rpc bluetooth.on_scenario_switch controller/main.py:328",
    }
    repo_cam = json.loads((repo / "capabilities/cameras/overrides.json").read_text())
    assert repo_cam["dropped_edges"] == {
        "event event_queue=state.events controller/main.py:819":
            "synthetic camera event_queue reason preserved (main.py:819)",
    }


def test_generic_all_failure_keeps_honest_failure_without_fresh_blockers(tmp_path, monkeypatch):
    repo = tmp_path / "repo"
    _build_fake_repo(repo)
    _add_node_callbacks(repo, monkeypatch)
    gen = repo / "tools/controller_migration/manifest_gen.py"
    text = gen.read_text()
    marker = '    if "--all" in sys.argv:\n'
    assert marker in text
    gen.write_text(text.replace(
        marker,
        marker + '        print("error: generic all unsupported", file=sys.stderr)\n        return 2\n',
        1,
    ))
    before = _tree_hashes(repo)
    out = tmp_path / "candidate-out"
    report = candidate.prepare_candidate(
        repo, out, as_of="2026-12-24", media_abi16_candidate=True,
    )
    assert _tree_hashes(repo) == before
    evidence = report["generic_all_evidence"]["default"]
    assert evidence["establishes_library_edge"] is False
    assert "error" in evidence
    assert evidence["blockers_report_generated"] is False
    assert "generic all unsupported" in evidence["error_line"]
    assert report["commands"]["generic_all_generate"]["returncode"] == 2
    assert not (out / "candidate/generic-all/BLOCKERS.md").exists()
    assert report["candidate_cutover_check"]["status"] == "blocked"


def test_recapture_m0_option_runs_capture_and_check_only_in_isolated_copies(tmp_path):
    repo = tmp_path / "repo"
    _build_fake_repo(repo)
    original_fixtures = _tree_hashes(repo / "docs/media-migration/m0/fixtures")
    original_provenance = _tree_hashes(repo / "capabilities/media/fixtures")
    before = _tree_hashes(repo)
    out = tmp_path / "candidate-out"
    report = candidate.prepare_candidate(
        repo, out, as_of="2026-12-24", recapture_m0=True,
    )

    assert _tree_hashes(repo) == before
    assert _tree_hashes(repo / "docs/media-migration/m0/fixtures") == original_fixtures
    assert _tree_hashes(repo / "capabilities/media/fixtures") == original_provenance

    recapture = report["candidate_m0_recapture"]
    assert set(recapture) == {"default", "opt-in"}
    default_a3 = report["analysis"]["candidate_a3_inventory_sha256"]
    opt_in_a3 = report["receiver_opt_in"]["candidate_a3_inventory_sha256"]
    for variant in ("default", "opt-in"):
        item = recapture[variant]
        assert item["status"] == "recaptured"
        assert item["capture_returncode"] == 0
        assert item["check_returncode"] == 0
        assert item["verified"] is True
        assert item["candidate_inventory_matches_isolated_a3"] is True
        assert item["candidate_provenance_controller_inventory_sha256"] in {default_a3, opt_in_a3}
        dest = out / "candidate" / "recaptured-m0" / variant
        assert (dest / "PROVENANCE.json").is_file()
        assert (dest / "ownership-map.json").is_file()
        assert sorted(p.name for p in (dest / "fixtures").glob("*.json")) == [
            "fixture.json", "provider-rpc.json", "rust-wire-parity.json",
        ]
        provenance = json.loads((dest / "PROVENANCE.json").read_text())
        assert provenance["controller_inventory_sha256"] == item["isolated_a3_inventory_sha256"]
        assert {entry["copy"] for entry in provenance["files"]} == {
            "m0/fixture.json", "m0/provider-rpc.json", "m0/rust-wire-parity.json",
        }
        # Default and opt-in recaptures stay under distinct directories.
        assert item["copied_to"] == str(dest)
    assert (out / "logs/recapture-default/capture_check.txt").is_file()
    assert (out / "logs/recapture-opt-in/capture_check.txt").is_file()
    # With recapture requested, the isolated candidate fixtures/provenance
    # generated before manifest_gen are the recaptured candidate copies.
    for subdir, a3 in (("candidate", default_a3), ("candidate/opt-in", opt_in_a3)):
        top_provenance = json.loads(
            (out / subdir / "capabilities/media/fixtures/PROVENANCE.json").read_text()
        )
        assert top_provenance["controller_inventory_sha256"] == a3
        assert all(entry["copy"].startswith("m0/") for entry in top_provenance["files"])
    assert report["analysis"]["provenance_gaps"]["candidate_fixture_origin"] == (
        "recaptured-isolated-candidate"
    )
    assert report["analysis"]["provenance_gaps"]["matches_candidate_a3"] is True
    assert report["receiver_opt_in"]["provenance_gaps"]["candidate_fixture_origin"] == (
        "recaptured-isolated-candidate"
    )
