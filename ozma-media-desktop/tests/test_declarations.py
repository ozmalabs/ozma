# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
from __future__ import annotations

import copy
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest

from tests.support import DESKTOP_ROOT, REPO_ROOT

sys.path.insert(0, str(DESKTOP_ROOT))

from ozma_media_desktop.declarations import (  # noqa: E402
    DeclarationError,
    default_spec_dir,
    load_declarations,
)
from ozma_media_desktop.widget_ir import (  # noqa: E402
    PROJECTION_LIMITS,
    WidgetIrError,
    default_schema_path,
    export_document,
    project_all,
    validate_widgets,
)

SPEC_DIR = default_spec_dir()
SCHEMA_PATH = default_schema_path()


def _copy_spec(directory: Path) -> Path:
    spec = directory / "spec"
    spec.mkdir(parents=True)
    shutil.copy2(SPEC_DIR / "media-application-ir.json", spec / "media-application-ir.json")
    shutil.copy2(SPEC_DIR / "media-interface-intent.json", spec / "media-interface-intent.json")
    return spec


def _edit_json(path: Path, mutate) -> None:
    data = json.loads(path.read_text(encoding="utf-8"))
    mutate(data)
    path.write_text(json.dumps(data, indent=2), encoding="utf-8")


class DeclarationsTest(unittest.TestCase):
    def test_real_declarations_compile_and_match_sources(self):
        app = json.loads((SPEC_DIR / "media-application-ir.json").read_text(encoding="utf-8"))
        intent = json.loads((SPEC_DIR / "media-interface-intent.json").read_text(encoding="utf-8"))
        declarations = load_declarations()
        self.assertEqual(declarations.application_id, app["app_id"])
        self.assertEqual(declarations.application_revision, app["revision"])
        self.assertEqual(declarations.interface_document_id, intent["document_id"])
        self.assertEqual(declarations.interface_revision, intent["revision"])
        expected_hash = hashlib.sha256(
            (
                (SPEC_DIR / "media-application-ir.json").read_text(encoding="utf-8")
                + "\n"
                + (SPEC_DIR / "media-interface-intent.json").read_text(encoding="utf-8")
            ).encode()
        ).hexdigest()
        self.assertEqual(declarations.source_hash, expected_hash)

        transport = declarations.transport_controls()
        self.assertEqual(
            [c.task_id for c in transport],
            ["media.play", "media.pause", "media.resume", "media.seek", "media.stop"],
        )
        intent_controls = {c["id"]: c for c in intent["controls"]}
        intent_tasks = {t["application_task"]: t for t in intent["tasks"]}
        for control in transport:
            task = app["tasks"][control.task_id]
            raw_control = intent_controls[control.control_id]
            raw_task = intent_tasks[control.task_id]
            self.assertEqual(control.operation, task["operation"])
            self.assertEqual(control.contract, task["contract"])
            self.assertEqual(control.contract_revision, task["revision"])
            self.assertEqual(list(control.permissions), task["permissions"])
            self.assertEqual(control.confirmation, task["confirmation"])
            self.assertEqual(control.updates, task["updates"])
            self.assertEqual(control.interface_task_id, raw_task["id"])
            self.assertEqual(control.phase, raw_task["phase"])
            self.assertEqual(control.role, raw_task["role"])
            self.assertEqual(control.activation, raw_control["activation"])
            self.assertEqual(control.cadence, raw_control["cadence"])
            self.assertEqual(control.feedback.source, raw_control["feedback"]["source"])
            self.assertEqual(control.feedback.deadline_ms, raw_control["feedback"]["deadline_ms"])
            self.assertEqual(control.feedback.kind, raw_control["feedback"]["kind"])
            self.assertEqual(control.feedback.clock, raw_control["feedback"]["clock"])
            self.assertEqual(
                [a.to_dict() for a in control.arguments],
                raw_control.get("arguments", []),
            )
            self.assertEqual(control.feedback.source, "media-playback-owner")
            self.assertEqual(control.feedback.deadline_ms, 5000)
        bound = {c.task_id: c.reducer_bound for c in transport}
        self.assertEqual(
            bound,
            {
                "media.play": True,
                "media.pause": True,
                "media.seek": True,
                "media.stop": True,
                "media.resume": False,
            },
        )
        # All ten declared tasks join to a control, including host catalog tasks.
        self.assertEqual(len(declarations.controls), 10)
        self.assertEqual(
            set(declarations.by_task()),
            set(app["tasks"]),
        )

    def test_widget_ir_projection_is_validated_against_real_schema(self):
        self.assertTrue(SCHEMA_PATH.is_file(), f"missing widget schema {SCHEMA_PATH}")
        from jsonschema import Draft202012Validator

        schema = json.loads(SCHEMA_PATH.read_text(encoding="utf-8"))
        self.assertEqual(schema["title"], "Ozma Widget IR v1")
        declarations = load_declarations()
        document = export_document(declarations)
        self.assertEqual(document["source_hash"], declarations.source_hash)
        self.assertEqual(document["widget_schema"]["$id"], schema["$id"])
        self.assertEqual(len(document["widgets"]), 11)
        validator = Draft202012Validator(schema)
        for widget in document["widgets"]:
            errors = sorted(validator.iter_errors(widget), key=lambda e: list(e.absolute_path))
            self.assertEqual(errors, [], f"schema errors in {widget.get('id')}: {errors}")
        # The library's helper independently accepts the same documents.
        validate_widgets(document["widgets"], SCHEMA_PATH)

        controls = {w["extensions"]["org.ozma.media.desktop/1"]["task_id"]: w for w in document["widgets"] if w["kind"] == "custom"}
        self.assertEqual(set(controls), set(declarations.by_task()))
        for task_id, widget in controls.items():
            control = declarations.control(task_id)
            self.assertEqual(widget["actions"][0]["key"], task_id)
            self.assertEqual(widget["actions"][0]["permissions"], list(control.permissions))
            self.assertEqual(widget["source"]["source_hash"], declarations.source_hash)
            params = widget["actions"][0]["params"]
            self.assertEqual(params["arguments"], [a.to_dict() for a in control.arguments])
            self.assertEqual(params["confirmation"], control.confirmation)
            extension = widget["extensions"]["org.ozma.media.desktop/1"]
            self.assertEqual(extension["control_id"], control.control_id)
            self.assertEqual(extension["feedback"], control.feedback.to_dict())
            self.assertEqual(extension["interface_task_id"], control.interface_task_id)
            self.assertEqual(extension["activation"], control.activation)
        status = next(w for w in document["widgets"] if w["kind"] == "status")
        self.assertEqual(status["role"], "transport-status")
        self.assertEqual(status["binding"]["source"], "media-playback-owner")
        self.assertEqual(
            status["extensions"]["org.ozma.media.desktop/1"]["value_knowledge"], "unknown"
        )
        # Documented projection limits name the schema gaps rather than hiding them.
        limits = "\n".join(document["projection_limits"])
        self.assertIn("no interactive button", limits)
        self.assertIn("DataBinding requires a metric", limits)
        self.assertIn("media.resume", limits)
        self.assertIn("HLS/audio/subtitle", limits)
        self.assertEqual(list(PROJECTION_LIMITS), document["projection_limits"])

    def test_widget_ir_rejects_invalid_documents(self):
        declarations = load_declarations()
        widgets = project_all(declarations)
        broken = copy.deepcopy(widgets)
        del broken[0]["binding"]["metric"]
        with self.assertRaises(WidgetIrError) as ctx:
            validate_widgets(broken, SCHEMA_PATH)
        self.assertIn("metric", str(ctx.exception))
        broken = copy.deepcopy(widgets)
        broken[0]["source"]["source_hash"] = "not-a-sha256"
        with self.assertRaises(WidgetIrError):
            validate_widgets(broken, SCHEMA_PATH)
        broken = copy.deepcopy(widgets)
        broken[1]["id"] = broken[0]["id"]
        with self.assertRaises(WidgetIrError) as ctx:
            validate_widgets(broken, SCHEMA_PATH)
        self.assertIn("duplicate widget id", str(ctx.exception))
        with self.assertRaises(WidgetIrError):
            validate_widgets(widgets, SCHEMA_PATH.parent / "does-not-exist.json")

    def test_cli_check_and_dump_widget_ir(self):
        env = {"PYTHONPATH": str(DESKTOP_ROOT), "PATH": "/usr/bin:/bin"}
        proc = subprocess.run(
            [sys.executable, "-m", "ozma_media_desktop", "--check"],
            cwd=DESKTOP_ROOT,
            env=env,
            capture_output=True,
            text=True,
            timeout=30,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        summary = json.loads(proc.stdout)
        self.assertTrue(summary["ok"])
        self.assertTrue(summary["widget_ir_valid"])
        self.assertEqual(summary["widgets"], 11)
        self.assertEqual(
            [c["task_id"] for c in summary["transport_controls"]],
            ["media.play", "media.pause", "media.resume", "media.seek", "media.stop"],
        )
        with tempfile.TemporaryDirectory(prefix="ozma-desktop-dump-") as tmp:
            out = Path(tmp) / "widget-ir.json"
            proc = subprocess.run(
                [sys.executable, "-m", "ozma_media_desktop", "--dump-widget-ir", str(out)],
                cwd=DESKTOP_ROOT,
                env=env,
                capture_output=True,
                text=True,
                timeout=30,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
            document = json.loads(out.read_text(encoding="utf-8"))
            validate_widgets(document["widgets"], SCHEMA_PATH)
            self.assertEqual(len(document["widgets"]), 11)
            self.assertNotIn("controller-secret", out.read_text(encoding="utf-8"))

    def test_valid_declaration_change_propagates_to_projection(self):
        with tempfile.TemporaryDirectory(prefix="ozma-desktop-spec-") as tmp:
            spec = _copy_spec(Path(tmp))
            _edit_json(spec / "media-application-ir.json", lambda d: d.__setitem__("revision", "media-app-r2"))
            _edit_json(
                spec / "media-interface-intent.json",
                lambda d: d["application"].__setitem__("revision", "media-app-r2"),
            )
            baseline = load_declarations()
            changed = load_declarations(spec)
            self.assertEqual(changed.application_revision, "media-app-r2")
            self.assertNotEqual(changed.source_hash, baseline.source_hash)
            document = export_document(changed, SCHEMA_PATH)
            self.assertEqual(
                document["widgets"][0]["source"]["parsed"]["application_revision"],
                "media-app-r2",
            )
            self.assertEqual(document["source_hash"], changed.source_hash)
            self.assertEqual(document["application"]["revision"], "media-app-r2")

    def test_renamed_stable_task_id_fails_closed(self):
        with tempfile.TemporaryDirectory(prefix="ozma-desktop-spec-") as tmp:
            spec = _copy_spec(Path(tmp))
            _edit_json(
                spec / "media-application-ir.json",
                lambda d: d["tasks"].__setitem__("media.pause.renamed", d["tasks"].pop("media.pause")),
            )
            with self.assertRaises(DeclarationError) as ctx:
                load_declarations(spec)
            message = str(ctx.exception)
            self.assertIn("media.pause", message)
            self.assertIn("stable task id", message)

    def test_missing_task_and_mismatched_feedback_fail_closed(self):
        with tempfile.TemporaryDirectory(prefix="ozma-desktop-spec-") as tmp:
            spec = _copy_spec(Path(tmp))
            _edit_json(spec / "media-application-ir.json", lambda d: d["tasks"].pop("media.seek"))
            with self.assertRaises(DeclarationError) as ctx:
                load_declarations(spec)
            self.assertIn("media.seek", str(ctx.exception))
        with tempfile.TemporaryDirectory(prefix="ozma-desktop-spec-") as tmp:
            spec = _copy_spec(Path(tmp))
            _edit_json(
                spec / "media-interface-intent.json",
                lambda d: [
                    c["feedback"].__setitem__("deadline_ms", 6000)
                    for c in d["controls"]
                    if c["id"] == "control.stop"
                ],
            )
            with self.assertRaises(DeclarationError) as ctx:
                load_declarations(spec)
            self.assertIn("control.stop", str(ctx.exception))

    def test_ambiguous_control_duplicate_key_and_schema_mismatch_fail_closed(self):
        with tempfile.TemporaryDirectory(prefix="ozma-desktop-spec-") as tmp:
            spec = _copy_spec(Path(tmp))
            def duplicate_control(d):
                extra = copy.deepcopy(next(c for c in d["controls"] if c["id"] == "control.play"))
                extra["id"] = "control.play.duplicate"
                d["controls"].append(extra)
            _edit_json(spec / "media-interface-intent.json", duplicate_control)
            with self.assertRaises(DeclarationError) as ctx:
                load_declarations(spec)
            self.assertIn("ambiguous interface controls", str(ctx.exception))
        with tempfile.TemporaryDirectory(prefix="ozma-desktop-spec-") as tmp:
            spec = _copy_spec(Path(tmp))
            path = spec / "media-application-ir.json"
            text = path.read_text(encoding="utf-8").replace(
                '"app_id": "org.ozma.media",', '"app_id": "org.ozma.media", "app_id": "org.ozma.media",'
            )
            path.write_text(text, encoding="utf-8")
            with self.assertRaises(DeclarationError) as ctx:
                load_declarations(spec)
            self.assertIn("duplicate JSON key", str(ctx.exception))
        with tempfile.TemporaryDirectory(prefix="ozma-desktop-spec-") as tmp:
            spec = _copy_spec(Path(tmp))
            _edit_json(spec / "media-interface-intent.json", lambda d: d.__setitem__("schema", "wrong/1"))
            with self.assertRaises(DeclarationError):
                load_declarations(spec)
        with tempfile.TemporaryDirectory(prefix="ozma-desktop-spec-") as tmp:
            spec = _copy_spec(Path(tmp))
            _edit_json(
                spec / "media-interface-intent.json",
                lambda d: d.__setitem__("application", {"id": "org.ozma.media", "revision": "stale"}),
            )
            with self.assertRaises(DeclarationError) as ctx:
                load_declarations(spec)
            self.assertIn("application.revision mismatch", str(ctx.exception))


if __name__ == "__main__":
    unittest.main()
