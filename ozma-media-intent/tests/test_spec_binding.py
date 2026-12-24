#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Mutation/rejection tests for the build-time declaration compiler."""
from __future__ import annotations

import importlib.util
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(sys.argv[1]).resolve() if len(sys.argv) > 1 else Path(__file__).resolve().parents[1]
MODULE_PATH = ROOT / "build/spec_binding.py"
SPEC = importlib.util.spec_from_file_location("media_intent_spec_binding", MODULE_PATH)
assert SPEC and SPEC.loader
binding = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(binding)


def app_fixture() -> str:
    return (ROOT / "spec/media-application-ir.json").read_text(encoding="utf-8")


def intent_fixture() -> str:
    return (ROOT / "spec/media-interface-intent.json").read_text(encoding="utf-8")


def replace_once(source: str, old: str, new: str) -> str:
    assert source.count(old) == 1, f"expected one occurrence of {old!r}, found {source.count(old)}"
    return source.replace(old, new, 1)


def replace_all(source: str, old: str, new: str) -> str:
    assert old in source, f"expected an occurrence of {old!r}"
    return source.replace(old, new)


class DeclarationBinding(unittest.TestCase):
    def assert_rejected(self, label: str, application: str, intent: str, fragment: str) -> None:
        with self.assertRaises(binding.BindingError) as caught:
            binding.compile_spec(application, intent)
        self.assertIn(fragment, str(caught.exception), label)

    def test_shared_specs_compile_deterministically_for_declared_transport_tasks(self):
        application = app_fixture()
        intent = intent_fixture()
        compiled = binding.compile_spec(application, intent)
        self.assertEqual(compiled["application_id"], "org.ozma.media")
        self.assertEqual(compiled["application_revision"], "media-app-r1")
        self.assertEqual(compiled["interface_document_id"], "org.ozma.media/interface-intent")
        self.assertEqual(compiled["interface_revision"], "media-intent-r1")
        self.assertEqual(compiled["predicate_vocabulary"], "org.ozma.interface-predicate/1")
        summary = [
            (b["task_id"], b["operation"], b["request_op"], b["confirmation"])
            for b in compiled["bindings"]
        ]
        self.assertEqual(
            summary,
            [
                ("media.play", "play", 3, True),
                ("media.pause", "pause", 4, False),
                ("media.seek", "seek", 5, False),
                ("media.stop", "stop", 6, False),
            ],
        )
        for item in compiled["bindings"]:
            self.assertEqual(item["contract"], "media")
            self.assertEqual(item["revision"], "1")
            self.assertEqual(item["permissions"], ["media.playback.write"])
            self.assertEqual(item["updates"], "playback")
            self.assertEqual(item["phase"], "playback")
            self.assertEqual(item["mode"], "normal")
            self.assertEqual(item["cadence"], "one-shot")
            self.assertEqual(item["feedback_source"], "media-playback-owner")
            self.assertEqual(item["feedback_kind"], "confirmed")
            self.assertEqual(item["feedback_deadline_ms"], 5000)
            self.assertEqual(item["feedback_clock"], "monotonic")
        first = binding.generate_rust(compiled)
        second = binding.generate_rust(binding.compile_spec(application, intent))
        self.assertEqual(first, second)
        self.assertIn('pub const TASK_PLAY: &str = "media.play";', first)
        self.assertIn("pub const REQUEST_OP_STOP: u32 = 6;", first)
        self.assertIn("pub const DECLARED_REQUEST_OPS: &[u32] = &[3, 4, 5, 6];", first)
        self.assertIn('control_id: "control.seek"', first)
        self.assertIn('feedback_source: "media-playback-owner"', first)
        self.assertNotIn("media.resume", first)
        self.assertNotIn("media.library", first)

    def test_consistent_declaration_evolution_uses_spec_values(self):
        application = replace_all(
            app_fixture(),
            '"revision": "media-app-r1"',
            '"revision": "media-app-r2"',
        )
        intent = replace_once(
            intent_fixture(),
            '"application": {\n    "id": "org.ozma.media",\n    "revision": "media-app-r1"\n  }',
            '"application": {\n    "id": "org.ozma.media",\n    "revision": "media-app-r2"\n  }',
        )
        compiled = binding.compile_spec(application, intent)
        self.assertEqual(compiled["application_revision"], "media-app-r2")
        self.assertIn(
            'pub const APPLICATION_REVISION: &str = "media-app-r2";',
            binding.generate_rust(compiled),
        )

    def test_missing_ambiguous_or_mismatched_application_tasks_fail_closed(self):
        app, intent = app_fixture(), intent_fixture()
        cases = [
            (
                "mismatched contract",
                replace_once(
                    app,
                    '"media.pause": {\n      "contract": "media",',
                    '"media.pause": {\n      "contract": "other",',
                ),
                'application task missing for contract "media" revision "1" operation "pause"',
            ),
            (
                "mismatched contract revision",
                replace_once(
                    app,
                    '"media.seek": {\n      "contract": "media",\n      "revision": "1",',
                    '"media.seek": {\n      "contract": "media",\n      "revision": "2",',
                ),
                'operation "seek"',
            ),
            (
                "missing stop operation",
                replace_once(app, '"operation": "stop"', '"operation": "halt"'),
                'application task missing for contract "media" revision "1" operation "stop"',
            ),
            (
                "mismatched permission",
                replace_once(
                    app,
                    '"operation": "stop",\n      "permissions": ["media.playback.write"]',
                    '"operation": "stop",\n      "permissions": ["media.catalog.read"]',
                ),
                "permissions mismatch",
            ),
            (
                "duplicate permission",
                replace_once(
                    app,
                    '"operation": "pause",\n      "permissions": ["media.playback.write"]',
                    '"operation": "pause",\n      "permissions": ["media.playback.write", "media.playback.write"]',
                ),
                "permissions mismatch",
            ),
            (
                "mismatched confirmation",
                replace_once(
                    app,
                    '"operation": "play",\n      "permissions": ["media.playback.write"],\n      "confirmation": true',
                    '"operation": "play",\n      "permissions": ["media.playback.write"],\n      "confirmation": false',
                ),
                "confirmation mismatch",
            ),
            (
                "updates mismatch",
                replace_once(
                    app,
                    '"operation": "seek",\n      "permissions": ["media.playback.write"],\n      "confirmation": false,\n      "updates": "playback"',
                    '"operation": "seek",\n      "permissions": ["media.playback.write"],\n      "confirmation": false,\n      "updates": "library"',
                ),
                "updates mismatch",
            ),
            (
                "renamed stable task id",
                replace_once(app, '"media.pause": {', '"media.paused": {'),
                'must use stable task id "media.pause"',
            ),
            (
                "ambiguous play operation",
                replace_once(app, '"operation": "resume"', '"operation": "play"'),
                'ambiguous application tasks for operation "play"',
            ),
            (
                "playback owner mismatch",
                replace_once(
                    app,
                    '"playback": {\n      "owner": "service",',
                    '"playback": {\n      "owner": "local",',
                ),
                'application state.playback owner mismatch: expected "service", found "local"',
            ),
        ]
        for label, mutated, fragment in cases:
            with self.subTest(label=label):
                self.assert_rejected(label, mutated, intent, fragment)

    def test_missing_ambiguous_or_mismatched_interface_mappings_fail_closed(self):
        app, intent = app_fixture(), intent_fixture()
        cases = [
            (
                "stale application revision",
                replace_once(
                    intent,
                    '"application": {\n    "id": "org.ozma.media",\n    "revision": "media-app-r1"\n  }',
                    '"application": {\n    "id": "org.ozma.media",\n    "revision": "media-app-r0"\n  }',
                ),
                "application revision mismatch",
            ),
            (
                "application id mismatch",
                replace_once(
                    intent,
                    '"application": {\n    "id": "org.ozma.media",',
                    '"application": {\n    "id": "org.example.other",',
                ),
                "application id mismatch",
            ),
            (
                "missing interface task",
                replace_once(intent, '"application_task": "media.pause"', '"application_task": "media.paused"'),
                'interface intent task missing for application task "media.pause"',
            ),
            (
                "ambiguous interface task",
                replace_once(intent, '"application_task": "media.browse"', '"application_task": "media.play"'),
                'ambiguous interface intent tasks for application task "media.play"',
            ),
            (
                "interface task phase mismatch",
                replace_once(
                    intent,
                    '"id": "task.seek",\n      "application_task": "media.seek",\n      "phase": "playback"',
                    '"id": "task.seek",\n      "application_task": "media.seek",\n      "phase": "browsing"',
                ),
                "phase mismatch",
            ),
            (
                "missing interface control",
                replace_once(intent, '"target": "media.seek"', '"target": "media.unknown"'),
                'interface control missing for application task "media.seek"',
            ),
            (
                "ambiguous interface controls",
                replace_once(intent, '"target": "media.pause"', '"target": "media.play"'),
                'ambiguous interface controls for application task "media.play"',
            ),
            (
                "control activation mismatch",
                replace_once(
                    intent,
                    '"id": "control.seek",\n      "target": "media.seek",\n      "activation": "absolute"',
                    '"id": "control.seek",\n      "target": "media.seek",\n      "activation": "discrete"',
                ),
                'control "control.seek" activation mismatch',
            ),
            (
                "control argument mismatch",
                replace_all(
                    intent,
                    '"name": "position_ms", "type": "integer"',
                    '"name": "position_ms", "type": "string"',
                ),
                'control "control.play" arguments mismatch',
            ),
            (
                "feedback kind mismatch",
                replace_all(
                    intent,
                    '"kind": "confirmed", "deadline_ms": 5000',
                    '"kind": "preview", "deadline_ms": 5000',
                ),
                'feedback kind mismatch: expected "confirmed", found "preview"',
            ),
            (
                "feedback source mismatch",
                replace_all(
                    intent,
                    '"source": "media-playback-owner", "kind": "confirmed"',
                    '"source": "media-catalog-owner", "kind": "confirmed"',
                ),
                'feedback source mismatch: expected "media-playback-owner", found "media-catalog-owner"',
            ),
            (
                "feedback deadline mismatch",
                replace_all(intent, '"deadline_ms": 5000', '"deadline_ms": 4999'),
                "feedback deadline_ms mismatch: expected 5000, found 4999",
            ),
            (
                "feedback clock mismatch",
                replace_once(
                    intent,
                    '"id": "control.stop",\n      "target": "media.stop",\n      "activation": "discrete",\n      "cadence": "one-shot",\n      "feedback": {"source": "media-playback-owner", "kind": "confirmed", "deadline_ms": 5000, "clock": "monotonic"}',
                    '"id": "control.stop",\n      "target": "media.stop",\n      "activation": "discrete",\n      "cadence": "one-shot",\n      "feedback": {"source": "media-playback-owner", "kind": "confirmed", "deadline_ms": 5000, "clock": "wall"}',
                ),
                "feedback clock mismatch",
            ),
        ]
        for label, mutated, fragment in cases:
            with self.subTest(label=label):
                self.assert_rejected(label, app, mutated, fragment)

    def test_malformed_duplicate_and_cli_fail_closed(self):
        app, intent = app_fixture(), intent_fixture()
        mutated = replace_once(
            app,
            '"app_id": "org.ozma.media",',
            '"app_id": "org.ozma.media", "app_id": "org.ozma.other",',
        )
        self.assert_rejected("duplicate JSON key", mutated, intent, "duplicate JSON key")
        self.assert_rejected(
            "application schema mismatch",
            replace_once(
                app,
                '"schema": "org.ozma.application/1"',
                '"schema": "org.ozma.application/2"',
            ),
            intent,
            'application schema mismatch: expected "org.ozma.application/1"',
        )
        self.assert_rejected(
            "interface schema mismatch",
            app,
            replace_once(
                intent,
                '"schema": "org.ozma.interface-intent/1"',
                '"schema": "org.ozma.interface-intent/2"',
            ),
            'interface intent schema mismatch: expected "org.ozma.interface-intent/1"',
        )
        with self.assertRaises(binding.BindingError) as caught:
            binding.compile_spec(app, "{not json")
        self.assertIn("invalid interface intent JSON", str(caught.exception))
        self.assertEqual(
            binding._load_json('{"a": [1, true, null, "x\\u0041"]}', "test"),
            {"a": [1, True, None, "xA"]},
        )

        with tempfile.TemporaryDirectory() as temp:
            temp_path = Path(temp)
            output = temp_path / "task_bindings.rs"
            result = subprocess.run(
                [
                    sys.executable,
                    str(MODULE_PATH),
                    str(ROOT / "spec/media-application-ir.json"),
                    str(ROOT / "spec/media-interface-intent.json"),
                    str(output),
                ],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(output.read_text(encoding="utf-8"), binding.generate_rust(binding.compile_spec(app, intent)))

            bad_intent = temp_path / "bad-intent.json"
            bad_intent.write_text(
                replace_all(
                    intent,
                    '"kind": "confirmed", "deadline_ms": 5000',
                    '"kind": "preview", "deadline_ms": 5000',
                ),
                encoding="utf-8",
            )
            bad_output = temp_path / "bad.rs"
            result = subprocess.run(
                [
                    sys.executable,
                    str(MODULE_PATH),
                    str(ROOT / "spec/media-application-ir.json"),
                    str(bad_intent),
                    str(bad_output),
                ],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("feedback kind mismatch", result.stderr)
            self.assertFalse(bad_output.exists())


if __name__ == "__main__":
    suite = unittest.defaultTestLoader.loadTestsFromTestCase(DeclarationBinding)
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    if result.wasSuccessful():
        print("spec binding tests: ok")
        sys.exit(0)
    sys.exit(1)
