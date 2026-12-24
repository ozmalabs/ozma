import hashlib
import json
from pathlib import Path

import pytest

from scripts import check_media_cutover as checker


REPO_ROOT = Path(__file__).resolve().parents[2]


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


def _credential_context():
    vectors = []
    for vector_id in checker.REQUIRED_CREDENTIAL_VECTOR_IDS:
        vectors.append(
            {
                "id": vector_id,
                "alias": "emby" if ".emby" in vector_id else "canonical",
                "expected_status": 206 if "fallback" in vector_id or "priority" in vector_id else 401,
                "expected_forwarded_request": {
                    "headers": {"Range": "bytes=5-15"},
                    "query": {"PlaySessionId": "{play_session_id}"},
                },
                "expected_log_behavior": "credential-values-omitted",
                "ordered_context_credentials": [
                    {
                        "kind": "jellyfin_stream",
                        "in": "query",
                        "name": "api_key",
                        "value": "<invalid-ticket>",
                    },
                    {
                        "kind": "jellyfin_stream",
                        "in": "header",
                        "name": "x-emby-token",
                        "value": "<media-browser-token>",
                    },
                    {
                        "kind": "jellyfin_stream",
                        "in": "header",
                        "name": "authorization",
                        "value": "MediaBrowser Token=\"<media-browser-token>\"",
                    },
                ],
            }
        )
    return {
        "context_field": "http.context.credentials",
        "source_order": [
            {"in": "query", "name": "api_key"},
            {"in": "header", "name": "x-emby-token"},
            {"in": "header", "name": "authorization"},
        ],
        "status": "acceptance-vectors-pending-sdk-and-rust-implementation",
        "target": "A4.9 / SDK revision 9 / ABI 1.6",
        "wire_requirements": [
            "Include every present declared source in the declared order as {kind, in, name, value}.",
            "Expose context.credentials only on ABI 1.6 or later; older workers do not receive the additive field.",
        ],
        "vectors": vectors,
    }


def _controller_inventory(root: Path) -> str:
    controller = root / "controller"
    files = []
    for path in sorted(controller.rglob("*.py")):
        rel = path.relative_to(controller)
        if any(part in {"tests", "__pycache__", "node_modules"} for part in rel.parts):
            continue
        files.append((path.relative_to(root).as_posix(), _sha(path.read_bytes())))
    blob = "".join(f"{name}\t{digest}\n" for name, digest in sorted(files)).encode()
    return _sha(blob)


def make_repo(root: Path) -> Path:
    """Build a complete, consistent synthetic checkout.

    Automated checks pass; completed sign-off and the formal gates remain
    manual gates by design.
    """
    _write(root / "controller" / "dummy.py", "VALUE = 1\n")
    inv_hash = _controller_inventory(root)

    # M0 source fixtures.
    provider_fixture = {"schema": "fixture", "cases": [{"id": "one"}]}
    fixture_bytes = _json(provider_fixture).encode()
    inventory_doc = {
        "schema": "org.ozma.controller-migration.media-m0-inventory/1",
        "controller_inventory_sha256": inv_hash,
    }
    inventory_bytes = _json(inventory_doc).encode()
    wire_doc = {
        "schema": "org.ozma.media.rust-wire-parity/1",
        "status": "acceptance-vectors-pending-rust-implementation",
        "implementation_notes": ["acceptance vectors, not pass evidence"],
        "vectors": [{"id": "json-object-key-order"}],
        "credential_context": _credential_context(),
    }
    wire_bytes = _json(wire_doc).encode()
    capture_bytes = b"#!/usr/bin/env python3\n# fixture capture (never executed by checker)\n"
    readme_bytes = b"# M0 fixture capture\n"

    source_files = {
        "docs/media-migration/m0/fixtures/fixture.json": fixture_bytes,
        "docs/media-migration/m0/fixtures/inventory.json": inventory_bytes,
        "docs/media-migration/m0/fixtures/rust-wire-parity.json": wire_bytes,
        "docs/media-migration/m0/capture.py": capture_bytes,
        "docs/media-migration/m0/README.md": readme_bytes,
    }
    for rel, data in source_files.items():
        _write(root / rel, data)

    copy_files = {
        "m0/fixture.json": fixture_bytes,
        "m0/inventory.json": inventory_bytes,
        "m0/rust-wire-parity.json": wire_bytes,
    }
    for rel, data in copy_files.items():
        _write(root / "capabilities" / "media" / "fixtures" / rel, data)

    provenance = {
        "schema": checker.PROVENANCE_SCHEMA,
        "source": "docs/media-migration/m0/fixtures",
        "capture": {
            "path": "docs/media-migration/m0/capture.py",
            "sha256": _sha(capture_bytes),
            "readme": "docs/media-migration/m0/README.md",
            "readme_sha256": _sha(readme_bytes),
        },
        "controller_inventory_sha256": inv_hash,
        "copied_utc_date": "2026-12-15",
        "files": [
            {
                "copy": rel,
                "source": f"docs/media-migration/m0/fixtures/{Path(rel).name}",
                "sha256": _sha(data),
                "bytes": len(data),
            }
            for rel, data in copy_files.items()
        ],
    }
    _write(root / "capabilities" / "media" / "fixtures" / "PROVENANCE.json", _json(provenance))

    # Generated media manifest + contract.
    stream_routes = []
    for path in checker.STREAM_PATHS:
        stream_routes.append(
            {
                "id": path.strip("/").replace("/", ".").replace("{", "").replace("}", ""),
                "path": path,
                "methods": ["GET"],
                "auth": "none",
                "kind": "http",
                "credential": {
                    "kind": "jellyfin_stream",
                    "sources": [
                        {"in": entry["in"], "name": entry["name"]}
                        for entry in checker.ORDERED_STREAM_CREDENTIALS
                    ],
                },
            }
        )
    manifest = {
        "schema": "org.ozma.controller-capability/1",
        "manifest": {
            "id": "media",
            "version": "0.1.0",
            "contract": {"major": 1, "minor": 6},
            "implementation": "python-process",
            "requires": [
                {
                    "contract": "org.ozma.controller.core",
                    "major": 1,
                    "min_minor": 6,
                    "methods": ["users.get"],
                }
            ],
            "routes": stream_routes,
            "events": {"publish": [], "subscribe": []},
            "resources": [],
        },
    }
    _write(root / "capabilities" / "media" / "manifest.json", _json(manifest))
    _write(root / "capabilities" / "media" / "contract.schema.json", _json({"$defs": {}}))
    _write(
        root / "capabilities" / "media" / "contract.md",
        "# Capability contract: media\n\n"
        "- Contract ABI 1.6 (A4.9, SDK revision 9).\n"
        "\n## Libraries\n\n"
        "| Module | Symbol | Signature | Fields and methods | Defined at |\n"
        "|---|---|---|---|---|\n"
        "| `gpu_order` | `nvenc_child_environment` | `fn nvenc_child_environment()` | - | `gpu_order.rs` |\n",
    )
    _write(
        root / "capabilities" / "media" / "inventory.json",
        _json(
            {
                "schema": "org.ozma.controller-migration.media-inventory/1",
                "a3_controller_inventory_sha256": inv_hash,
                "snapshot_sha256": _sha(b"snapshot"),
            }
        ),
    )
    overrides = {
        "libraries": [
            {
                "name": "ozma-media-probe",
                "kind": "Rust crate (standalone shared library)",
                "consumers": ["media", "video-streams"],
                "api": {
                    module: list(symbols)
                    for module, symbols in checker.REQUIRED_LIBRARY_API.items()
                },
                "replaces": [
                    {
                        "consumer": "media",
                        "provider": "video-streams",
                        "reason": "media uses only library code",
                    }
                ],
                "must_not_depend_on": ["ozma-media", "ozma-encode"],
            }
        ]
    }
    _write(root / "capabilities" / "media" / "overrides.json", _json(overrides))

    _write(root / "capabilities" / "core" / "core.json", _json({"contract": {"major": 1, "minor": 6}}))
    _write(root / "capabilities" / "core" / "contract.md", "# Core\n\nCore serves ABI 1.6.\n")

    # Generated index with hashes of the generated artifacts.
    generated_files = {
        "contract.md": (root / "capabilities" / "media" / "contract.md").read_bytes(),
        "contract.schema.json": (root / "capabilities" / "media" / "contract.schema.json").read_bytes(),
        "inventory.json": (root / "capabilities" / "media" / "inventory.json").read_bytes(),
        "manifest.json": (root / "capabilities" / "media" / "manifest.json").read_bytes(),
    }
    index = {
        "schema": "ozma.controller-migration.capability-index/1",
        "capabilities": {
            "media": {
                "overrides_sha256": _sha((root / "capabilities" / "media" / "overrides.json").read_bytes()),
                "contract_minor": 6,
                "routes": 2,
                "operations": 2,
                "route_set_equal": True,
                "issues": 0,
                "reviewed": 0,
                "a3_inventory_sha256": inv_hash,
                "libraries": {
                    "ozma-media-probe": {
                        "owner": "media",
                        "consumers": ["media", "video-streams"],
                        "api_sha256": "a" * 64,
                    }
                },
                "library_edges": [
                    {
                        "library": "ozma-media-probe",
                        "replaces_requirement": "video-streams",
                        "contract_requirement_dropped": True,
                    }
                ],
                "outputs_sha256": {name: _sha(data) for name, data in generated_files.items()},
                "fixtures": {rel: _sha(data) for rel, data in copy_files.items()},
            }
        },
    }
    _write(root / "capabilities" / "index.json", _json(index))
    _write(
        root / "capabilities" / "BLOCKERS.md",
        "| `ozma-media-probe` | `media` | `media`, `video-streams` | `routing.probe` | `media` -> `video-streams` | **yes** |\n",
    )
    _write(
        root / "capabilities" / "media" / "SIGNOFF.md",
        "# K-media sign-off\n\n"
        f"A3 controller inventory SHA-256 `{inv_hash}`.\n"
        "Contract revision: A4.9, ABI 1.6.\n\n"
        "- [x] Route inventory accepted.\n"
        "- [x] ABI 1.6 ordered credentials accepted.\n\n"
        "Sign-off: media Codex, date: 2026-12-18\n",
    )
    _write(
        root / "docs" / "controller-migration" / "capability-map.json",
        _json({"inventory": {"controller_inventory_sha256": inv_hash}}),
    )
    _write(
        root / "docs" / "controller-migration" / "core-replay" / "baseline" / "provenance.json",
        _json({"a3_inventory_sha256": inv_hash}),
    )
    _write(
        root / "docs" / "controller-capability-migration-plan.md",
        "| B1 handoff | Kiro -> media Codex | handoff condition | B1, K-media |\n"
        "| G-core | Core state cutover. | Not passed: production state cutover is not complete. |\n"
        "| R-media.cut | media cutover | gates | a rehearsed single-owner rollback |\n",
    )
    _write(
        root / "docs" / "media-fulfilment-plan.md",
        "Formal B1 handoff and G-core remain open; no cutover is claimed.\n",
    )
    _write(
        root / "docs" / "media-migration-operations.md",
        "## Rolling clients back to Jellyfin\n\n"
        "This manual rollback path has not been rehearsed against a live Jellyfin server.\n",
    )
    _write(
        root / "docs" / "media-migration" / "i5-readiness-vectors.json",
        _json(
            {
                "format": "org.ozma.media-owner-i5-readiness",
                "version": 1,
                "status": "reference-only",
                "rust_acceptance": ["required Rust native/WASM implementation"],
            }
        ),
    )
    _write(
        root / "ozma-media-probe" / "Cargo.toml",
        '[package]\nname = "ozma-media-probe"\nversion = "0.1.0"\nedition = "2021"\n\n'
        '[dependencies]\nserde = "1"\n',
    )
    _write(
        root / "ozma-media-probe" / "src" / "lib.rs",
        "pub mod gpu_order;\npub use gpu_order::nvenc_child_environment;\n",
    )
    _write(
        root / "ozma-media-probe" / "src" / "gpu_order.rs",
        "pub fn nvenc_child_environment() {}\n",
    )
    return root


def _gate(report: dict, gate_id: str) -> dict:
    for gate in report["gates"]:
        if gate["id"] == gate_id:
            return gate
    raise AssertionError(f"missing gate {gate_id}")


def _codes(gate) -> set[str]:
    findings = gate.findings if isinstance(gate, checker.GateResult) else gate["findings"]
    return {
        finding.code if isinstance(finding, checker.Finding) else finding["code"]
        for finding in findings
    }


def test_clean_fixture_passes_automated_checks_but_manual_gates_block(tmp_path):
    root = make_repo(tmp_path)

    report = checker.check_repo(root)

    assert report["read_only"] is True
    assert report["live_calls"] is False
    for gate_id in ("provenance", "manifest_abi", "dependency_edge"):
        assert _gate(report, gate_id)["status"] == checker.PASS, _gate(report, gate_id)
    signoff = _gate(report, "signoff")
    assert signoff["status"] == checker.MANUAL
    assert signoff["kind"] == "manual"
    assert _codes(signoff) == {"manual.signoff_required"}
    assert {b["gate"] for b in report["blockers"]} == set(report["manual_gates_pending"])
    assert signoff["evidence"]["manual_acceptance_required"] is True
    for gate_id in ("formal_b1", "g_core", "rust_parity", "single_owner_rollback"):
        gate = _gate(report, gate_id)
        assert gate["status"] == checker.MANUAL
        assert gate["kind"] == "manual"
        assert gate["findings"]
    assert report["automated_checks_passed"] is True
    assert report["cutover_ready"] is False
    assert report["status"] == "blocked_manual_gates"
    assert set(report["manual_gates_pending"]) == {
        "signoff",
        "formal_b1",
        "g_core",
        "rust_parity",
        "single_owner_rollback",
    }


@pytest.mark.parametrize("rel", [
    "capabilities/index.json", "capabilities/media/inventory.json",
    "docs/controller-migration/capability-map.json", "controller",
])
def test_missing_inventory_evidence_blocks(tmp_path, rel):
    root = make_repo(tmp_path)
    (root / rel).rename(root / "removed")
    report = checker.check_repo(root)
    assert _gate(report, "provenance")["status"] == checker.FAIL
    if rel == "capabilities/index.json":
        for name in ("manifest_abi", "dependency_edge"):
            assert _gate(report, name)["status"] == checker.FAIL


@pytest.mark.parametrize("change", ["duplicate", "self_source", "missing_copy", "index_subset",
                                    "null_map", "bad_hash_type", "wrong_capture"])
def test_inconsistent_provenance_blocks(tmp_path, change):
    root = make_repo(tmp_path)
    fixtures = root / "capabilities/media/fixtures"
    prov = json.loads((fixtures / "PROVENANCE.json").read_text())
    index = json.loads((root / "capabilities/index.json").read_text())
    media = index["capabilities"]["media"]
    if change == "duplicate":
        prov["files"].append(prov["files"][0])
    elif change == "self_source":
        prov["files"][0]["source"] = "capabilities/media/fixtures/m0/fixture.json"
    elif change == "missing_copy":
        name = prov["files"].pop(0)["copy"]
        (fixtures / name).unlink()
        del media["fixtures"][name]
    elif change == "index_subset":
        media["fixtures"] = {}
    elif change == "null_map":
        _write(root / "docs/controller-migration/capability-map.json", "null")
    elif change == "bad_hash_type":
        _write(root / "capabilities/media/inventory.json", _json({"a3_controller_inventory_sha256": 1}))
    elif change == "wrong_capture":
        prov["capture"]["path"] = prov["capture"]["readme"]
        prov["capture"]["sha256"] = prov["capture"]["readme_sha256"]
    _write(fixtures / "PROVENANCE.json", _json(prov))
    _write(root / "capabilities/index.json", _json(index))
    assert checker.check_provenance(root).status == checker.FAIL


def test_missing_output_digest_blocks(tmp_path):
    root = make_repo(tmp_path)
    path = root / "capabilities/index.json"
    index = json.loads(path.read_text())
    del index["capabilities"]["media"]["outputs_sha256"]["manifest.json"]
    _write(path, _json(index))
    assert checker.check_manifest_abi(root).status == checker.FAIL


def test_provenance_detects_source_copy_capture_and_inventory_drift(tmp_path):
    root = make_repo(tmp_path)
    fixture_source = root / "docs" / "media-migration" / "m0" / "fixtures" / "fixture.json"
    fixture_source.write_bytes(fixture_source.read_bytes() + b" ")
    copy_path = root / "capabilities" / "media" / "fixtures" / "m0" / "fixture.json"
    copy_path.write_bytes(copy_path.read_bytes() + b"x")
    capture = root / "docs" / "media-migration" / "m0" / "capture.py"
    capture.write_bytes(capture.read_bytes() + b"# changed\n")
    provenance_path = root / "capabilities" / "media" / "fixtures" / "PROVENANCE.json"
    provenance = json.loads(provenance_path.read_text())
    provenance["controller_inventory_sha256"] = "0" * 64
    provenance_path.write_text(_json(provenance))

    gate = checker.check_provenance(root)

    assert gate.status == checker.FAIL
    codes = _codes(gate)
    assert "provenance.source_drift" in codes
    assert "provenance.copy_digest_mismatch" in codes
    assert "provenance.capture_drift" in codes
    assert "provenance.inventory_hash_drift" in codes
    assert "provenance.fixture_inventory_hash_drift" in codes
    assert "provenance.index_provenance_hash_drift" in codes


def test_provenance_detects_live_controller_tree_drift(tmp_path):
    root = make_repo(tmp_path)
    _write(root / "controller" / "dummy.py", "VALUE = 2\n")

    gate = checker.check_provenance(root)

    assert gate.status == checker.FAIL
    assert "provenance.live_controller_drift" in _codes(gate)


def test_provenance_missing_or_malformed_is_fail_closed(tmp_path):
    root = make_repo(tmp_path)
    (root / "capabilities" / "media" / "fixtures" / "PROVENANCE.json").write_text("{not json")
    gate = checker.check_provenance(root)
    assert gate.status == checker.FAIL
    assert "artifact.invalid_json" in _codes(gate)

    (root / "capabilities" / "media" / "fixtures" / "PROVENANCE.json").unlink()
    gate = checker.check_provenance(root)
    assert gate.status == checker.FAIL
    assert "artifact.missing" in _codes(gate)


def test_manifest_abi_detects_low_minor_order_missing_vectors_and_core(tmp_path):
    root = make_repo(tmp_path)
    manifest_path = root / "capabilities" / "media" / "manifest.json"
    manifest = json.loads(manifest_path.read_text())
    manifest["manifest"]["contract"]["minor"] = 2
    route = next(r for r in manifest["manifest"]["routes"] if r["path"] == "/Videos/{item_id}/stream")
    route["credential"]["sources"] = list(reversed(route["credential"]["sources"]))
    manifest_path.write_text(_json(manifest))

    copied_wire = root / "capabilities" / "media" / "fixtures" / "m0" / "rust-wire-parity.json"
    wire = json.loads(copied_wire.read_text())
    del wire["credential_context"]
    copied_wire.write_text(_json(wire))

    core = root / "capabilities" / "core" / "core.json"
    core.write_text(_json({"contract": {"major": 1, "minor": 5}}))

    gate = checker.check_manifest_abi(root)

    assert gate.status == checker.FAIL
    codes = _codes(gate)
    assert "abi.manifest_minor_below_required" in codes
    assert "abi.stream_credential_order" in codes
    assert "abi.copied_vectors_missing" in codes
    assert "abi.core_contract_below_required" in codes


def test_manifest_abi_rejects_wrong_source_order_and_leaked_vector_headers(tmp_path):
    root = make_repo(tmp_path)
    source_wire = root / "docs" / "media-migration" / "m0" / "fixtures" / "rust-wire-parity.json"
    wire = json.loads(source_wire.read_text())
    wire["credential_context"]["source_order"][0]["name"] = "ticket"
    wire["credential_context"]["vectors"][0]["ordered_context_credentials"][0]["name"] = "ticket"
    wire["credential_context"]["vectors"][0]["expected_forwarded_request"]["headers"]["X-Emby-Token"] = "secret"
    source_wire.write_text(_json(wire))
    copy_wire = root / "capabilities" / "media" / "fixtures" / "m0" / "rust-wire-parity.json"
    copy_wire.write_text(_json(wire))

    gate = checker.check_manifest_abi(root)

    assert gate.status == checker.FAIL
    codes = _codes(gate)
    assert "abi.requirement.source_order" in codes
    assert "abi.requirement.vector_order" in codes
    assert "abi.requirement.vector_strip" in codes


@pytest.mark.parametrize("change", ["no", "missing", "wrong_owner", "duplicate"])
def test_generated_library_owner_row_required(tmp_path, change):
    root = make_repo(tmp_path)
    path = root / "capabilities/BLOCKERS.md"
    row = path.read_text().replace("**yes**", "yes")
    _write(path, row)
    assert checker.check_dependency_edge(root).status == checker.PASS
    if change == "missing":
        path.unlink()
    elif change == "duplicate":
        _write(path, row + row.replace("yes", "no"))
    elif change == "wrong_owner":
        _write(path, row.replace("`media`", "`other`", 1))
    else:
        _write(path, row.replace("yes", "no"))
    assert checker.check_dependency_edge(root).status == checker.FAIL


def test_dependency_edge_detects_each_regression(tmp_path):
    root = make_repo(tmp_path)
    manifest_path = root / "capabilities" / "media" / "manifest.json"
    manifest = json.loads(manifest_path.read_text())
    manifest["manifest"]["requires"].append(
        {"contract": "org.ozma.controller.video-streams", "major": 1, "min_minor": 0}
    )
    manifest_path.write_text(_json(manifest))
    overrides_path = root / "capabilities" / "media" / "overrides.json"
    overrides = json.loads(overrides_path.read_text())
    overrides["libraries"][0]["api"].pop("gpu_order")
    overrides_path.write_text(_json(overrides))
    index_path = root / "capabilities" / "index.json"
    index = json.loads(index_path.read_text())
    index["capabilities"]["media"]["library_edges"][0]["contract_requirement_dropped"] = False
    index_path.write_text(_json(index))
    blockers = root / "capabilities" / "BLOCKERS.md"
    blockers.write_text(blockers.read_text().replace("**yes**", "**no**"))
    cargo = root / "ozma-media-probe" / "Cargo.toml"
    cargo.write_text(cargo.read_text() + '\n[dependencies.ozma-media]\npath = "../ozma-media"\n')

    gate = checker.check_dependency_edge(root)

    assert gate.status == checker.FAIL
    codes = _codes(gate)
    assert "dependency.served_video_streams_required" in codes
    assert "dependency.library_api_module_missing" in codes
    assert "dependency.library_edge_not_dropped" in codes
    assert "dependency.blockers_library_edge_not_dropped" in codes
    assert "dependency.forbidden_crate_dependency" in codes


def test_signoff_incomplete_fails_closed_and_complete_stays_manual(tmp_path):
    root = make_repo(tmp_path)
    gate = checker.check_signoff(root)
    assert gate.status == checker.MANUAL
    assert _codes(gate) == {"manual.signoff_required"}

    signoff = root / "capabilities" / "media" / "SIGNOFF.md"
    signoff.write_text(
        "# sign-off\n\nContract revision: A4.7, ABI 1.4.\n"
        "- [ ] Item one\n"
        "- [x] Item two\n"
        "Sign-off: media Codex, date: ____________\n"
        "The generated contract still uses singular `context.credential`; it remains blocked.\n"
    )
    gate = checker.check_signoff(root)
    assert gate.status == checker.FAIL
    codes = _codes(gate)
    assert "signoff.unchecked_items" in codes
    assert "signoff.unsigned" in codes
    assert "signoff.stale_abi" in codes
    assert "signoff.stale_revision" in codes
    assert "signoff.credential_blocker_still_open" in codes


def test_nine_blockers_survive_unrelated_mentions_and_plan_claims(tmp_path):
    root = make_repo(tmp_path)
    _write(root / "capabilities/media/SIGNOFF.md",
           "- Contract revision: A4.7, SDK `abc`\n  (revision 7), ABI 1.4.\n"
           "- [ ] Direct stream remains\n  blocked. Target ABI 1.6, A4.9.\n"
           "Sign-off: media Codex, date: ____________\n")
    _write(root / "docs/controller-capability-migration-plan.md",
           "| B1 handoff | Complete |\n| G-core | **Passed** |\n")
    _write(root / "docs/media-fulfilment-plan.md", "Formal B1, Rust parity and rollback passed.\n")
    _write(root / "docs/media-migration-operations.md", "Rolling clients back: rehearsal passed.\n")
    report = checker.check_repo(root)
    assert {b["code"] for b in report["blockers"]} == {
        "signoff.unchecked_items", "signoff.unsigned", "signoff.stale_abi", "signoff.stale_revision",
        "signoff.credential_blocker_still_open", "manual.formal_b1_required", "manual.g_core_unverified",
        "manual.rust_parity_required", "manual.single_owner_rollback_required",
    }
    assert _gate(report, "single_owner_rollback")["evidence"]["not_rehearsed"] is False
    assert not report["cutover_ready"]


@pytest.mark.parametrize(("before", "after", "code"), [
    ("media Codex", "unknown", "signoff.unsigned"),
    ("2026-12-18", "2026-02-30", "signoff.unsigned"),
    ("A4.9, ", "", "signoff.revision_not_declared"),
    ("A3 controller inventory SHA-256", "Other hash", "signoff.inventory_mismatch"),
])
def test_checked_boxes_cannot_replace_owner_evidence(tmp_path, before, after, code):
    root = make_repo(tmp_path)
    path = root / "capabilities/media/SIGNOFF.md"
    _write(path, path.read_text().replace(before, after))
    gate = checker.check_signoff(root)
    assert gate.status == checker.FAIL
    assert code in _codes(gate)


def test_formal_gates_read_actual_docs_and_never_auto_pass(tmp_path):
    root = make_repo(tmp_path)
    gate = checker.check_g_core(root)
    assert gate.status == checker.MANUAL
    assert gate.evidence["plan_status"] == "not_passed"
    assert "Not passed" in gate.summary

    parity = checker.check_rust_parity(root)
    assert parity.status == checker.MANUAL
    assert any("acceptance-vectors-pending" in detail for detail in parity.evidence["details"])
    assert any("reference-only" in detail for detail in parity.evidence["details"])

    rollback = checker.check_single_owner_rollback(root)
    assert rollback.status == checker.MANUAL
    assert rollback.evidence["not_rehearsed"] is True

    b1 = checker.check_formal_b1(root)
    assert b1.status == checker.MANUAL
    assert b1.evidence["plan_row_present"] is True
    assert b1.evidence["core_abi_minor"] == 6


def test_cli_json_exit_code_and_read_only(tmp_path, capsys):
    root = make_repo(tmp_path)
    before = {
        p.relative_to(root).as_posix(): _sha(p.read_bytes())
        for p in root.rglob("*")
        if p.is_file()
    }

    rc = checker.main(["--repo", str(root), "--json"])
    captured = capsys.readouterr()
    report = json.loads(captured.out)

    assert rc == 1
    assert report["schema"] == checker.REPORT_SCHEMA
    assert report["cutover_ready"] is False
    assert report["blockers"]
    after = {
        p.relative_to(root).as_posix(): _sha(p.read_bytes())
        for p in root.rglob("*")
        if p.is_file()
    }
    assert after == before


def test_cli_malformed_artifacts_fail_closed(tmp_path, capsys):
    root = make_repo(tmp_path)
    (root / "capabilities" / "media" / "manifest.json").write_text("{broken")
    report = checker.check_repo(root)
    assert _gate(report, "manifest_abi")["status"] == checker.FAIL
    assert "artifact.invalid_json" in _codes(_gate(report, "manifest_abi"))

    rc = checker.main(["--repo", str(root), "--json"])
    output = json.loads(capsys.readouterr().out)
    assert rc == 1
    assert output["cutover_ready"] is False
    assert output["status"] == "blocked"


def test_actual_checkout_checker_reads_artifacts_without_side_effects(capsys):
    report = checker.check_repo(REPO_ROOT)

    assert report["schema"] == checker.REPORT_SCHEMA
    assert report["read_only"] is True
    assert report["live_calls"] is False
    assert [g["id"] for g in report["gates"]] == [
        "provenance",
        "manifest_abi",
        "dependency_edge",
        "signoff",
        "formal_b1",
        "g_core",
        "rust_parity",
        "single_owner_rollback",
    ]
    # The checkout's M0 provenance is read from the actual fixture tree.
    provenance = _gate(report, "provenance")
    assert provenance["evidence"]["files_recorded"] == 13
    # Manual gates are reported as such regardless of prose status.
    for gate_id in ("formal_b1", "g_core", "rust_parity", "single_owner_rollback"):
        assert _gate(report, gate_id)["status"] == checker.MANUAL
    assert report["cutover_ready"] is False

    rc = checker.main(["--repo", str(REPO_ROOT), "--json"])
    output = json.loads(capsys.readouterr().out)
    assert rc == 1
    assert output["cutover_ready"] is False
