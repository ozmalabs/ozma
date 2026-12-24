#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""Focused tests for the INT-1 replay state export (C6 core-owned users)."""
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
EXPORT = HERE / "export_state.py"


class ExportStateTests(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory(prefix="ozma-int1-export-test-")
        self.root = Path(self._tmp.name)
        self.ctl = self.root / "ctl"
        self.ctl.mkdir()
        (self.ctl / "users.json").write_text(json.dumps({"users": [
            {"id": "legacy", "username": "legacy", "display_name": "Legacy", "role": "owner"},
        ]}, indent=2))
        os.chmod(self.ctl / "users.json", 0o600)

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def run_export(self, *args: str, umask: int | None = None) -> subprocess.CompletedProcess:
        env = {k: v for k, v in os.environ.items() if not k.startswith("OZMA_")}
        env["OZMA_GATE_C0_REPO"] = str(REPO)
        kwargs = {}
        if umask is not None:
            def set_umask() -> None:
                os.umask(umask)
            kwargs["preexec_fn"] = set_umask
        return subprocess.run(
            [sys.executable, str(EXPORT), *args],
            capture_output=True, text=True, env=env, timeout=30, **kwargs,
        )

    def core_users(self, data: dict, lock: bool = True) -> Path:
        core = self.root / "core" / "core"
        core.mkdir(parents=True, exist_ok=True)
        path = core / "users.json"
        path.write_text(json.dumps(data, indent=2))
        os.chmod(path, 0o600)
        if lock:
            lock_path = core / "users.json.lock"
            lock_path.write_text("")
            os.chmod(lock_path, 0o600)
        return path

    def test_legacy_observation_without_core_flag(self) -> None:
        p = self.run_export(str(self.ctl))
        self.assertEqual(p.returncode, 0, p.stderr)
        out = json.loads(p.stdout)
        self.assertEqual(out["users.json"]["json"]["users"][0]["id"], "legacy")
        self.assertEqual(out["users.json"]["mode"], "0600")

    def test_open_edge_observes_users_only_after_creation(self) -> None:
        run = self.root / 'run-edge-open'
        (run / 'ctl').mkdir(parents=True)
        env = dict(PATH=os.environ['PATH'], GATE_DIR=str(self.root), GATE_MODE='edge',
                   GATE_PORT='18490', GATE_PY=sys.executable, GATE_SDK='unused',
                   GATE_EDGE='unused', GATE_CONTROLLER='unused', GATE_C1='unused',
                   OZMA_REPLAY_PROFILE='open', OZMA_GATE_C0_REPO=str(REPO),
                   TMPDIR=str(self.root), PYTHONDONTWRITEBYTECODE='1')

        def export():
            return json.loads(subprocess.check_output([HERE / 'target.sh', 'export'], env=env, timeout=30))

        self.assertNotIn('users.json', export())
        path = run / 'core/core/users.json'
        path.parent.mkdir(parents=True)
        path.write_text('{"users":[{"id":"named","username":"named"}]}')
        self.assertEqual(export()['users.json']['json']['users'][0]['id'], 'named')
        path.write_text('{"users":[]}')
        self.assertEqual(export()['users.json']['json']['users'], [])

    def test_core_mode_uses_authoritative_users_over_legacy_copy(self) -> None:
        core_path = self.core_users({"users": [
            {"id": "core-admin", "username": "admin", "display_name": "Admin", "role": "owner"},
        ]})
        p = self.run_export("--core-users", str(core_path), str(self.ctl))
        self.assertEqual(p.returncode, 0, p.stderr)
        out = json.loads(p.stdout)
        self.assertEqual(out["users.json"]["json"]["users"][0]["id"], "core-admin")
        self.assertEqual(out["users.json"]["mode"], "0600")
        self.assertEqual(out["users.json.lock"], {"lock": True, "mode": "0600"})

    def test_core_mode_without_legacy_users_keeps_private_mode(self) -> None:
        # Edge controller directories have no legacy users.json; creating the
        # destination from validated bytes must still match the prior export's
        # 0600 mode (and must not follow the caller's umask).
        (self.ctl / "users.json").unlink()
        core_path = self.core_users({"users": [
            {"id": "core-admin", "username": "admin", "display_name": "Admin", "role": "owner"},
        ]})
        p = self.run_export("--core-users", str(core_path), str(self.ctl), umask=0o022)
        self.assertEqual(p.returncode, 0, p.stderr)
        out = json.loads(p.stdout)
        self.assertEqual(out["users.json"]["mode"], "0600")
        self.assertEqual(out["users.json"]["json"]["users"][0]["id"], "core-admin")
        self.assertEqual(out["users.json.lock"], {"lock": True, "mode": "0600"})

    def test_core_mode_private_mode_overrides_legacy_copy_mode(self) -> None:
        os.chmod(self.ctl / "users.json", 0o644)
        core_path = self.core_users({"users": [
            {"id": "core-admin", "username": "admin", "display_name": "Admin", "role": "owner"},
        ]})
        p = self.run_export("--core-users", str(core_path), str(self.ctl), umask=0o002)
        self.assertEqual(p.returncode, 0, p.stderr)
        out = json.loads(p.stdout)
        self.assertEqual(out["users.json"]["mode"], "0600")

    def test_core_mode_missing_users_fails_closed(self) -> None:
        missing = self.root / "core" / "core" / "users.json"
        p = self.run_export("--core-users", str(missing), str(self.ctl))
        self.assertNotEqual(p.returncode, 0)
        self.assertEqual(p.stdout, "")
        self.assertIn("missing", p.stderr)

    def test_core_mode_malformed_json_fails_closed(self) -> None:
        path = self.core_users({"users": []})
        path.write_text("{not valid json")
        p = self.run_export("--core-users", str(path), str(self.ctl))
        self.assertNotEqual(p.returncode, 0)
        self.assertEqual(p.stdout, "")
        self.assertIn("malformed JSON", p.stderr)

    def test_core_mode_malformed_shapes_fail_closed(self) -> None:
        cases = {
            "top-level-list": [],
            "missing-users": {},
            "users-not-list": {"users": {}},
            "entry-not-object": {"users": ["bad"]},
            "entry-missing-id": {"users": [{"username": "admin"}]},
            "empty-username": {"users": [{"id": "u", "username": ""}]},
            "zone-not-object": {"users": [], "zone": "bad"},
        }
        for name, data in cases.items():
            with self.subTest(name=name):
                path = self.core_users(data)
                p = self.run_export("--core-users", str(path), str(self.ctl))
                self.assertNotEqual(p.returncode, 0)
                self.assertEqual(p.stdout, "")
                self.assertTrue(p.stderr.strip())


if __name__ == "__main__":
    unittest.main()
