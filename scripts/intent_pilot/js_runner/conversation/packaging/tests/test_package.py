#!/usr/bin/env python3
"""Offline tests for the standalone JS conversation source archive builder."""

from __future__ import annotations

import hashlib
import os
import shutil
import subprocess
import sys
import tarfile
import tempfile
import unittest
from pathlib import Path

PACKAGING_DIR = Path(__file__).resolve().parents[1]
PACKAGE_PY = PACKAGING_DIR / "package.py"
MAX_SOURCE_FILE_BYTES = 1024 * 1024

INCLUDED_FILES = {
    "host/Cargo.toml": "[package]\nname = \"host\"\nversion = \"0.1.0\"\n",
    "host/Cargo.lock": "# mock lock\n",
    "host/build.rs": "fn main() {}\n",
    "host/csrc/bridge.cc": "// bridge\n",
    "host/README.md": "# host\n",
    "host/repro/run.sh": "#!/bin/sh\nexit 0\n",
    "host/src/main.rs": "fn main() {}\n",
    "host/tests/fixtures/argv.mjs": "console.log('argv');\n",
    "host/tests/fixtures/data.json": '{"fixture": true}\n',
    "host/tests/fixtures/esm.mjs": "export default 1;\n",
    "dispatch/Cargo.toml": "[package]\nname = \"dispatch\"\nversion = \"0.1.0\"\n",
    "dispatch/Cargo.lock": "# mock lock\n",
    "dispatch/README.md": "# dispatch\n",
    "dispatch/preload.cjs": "// preload\n",
    "dispatch/src/lib.rs": "pub fn dispatch() {}\n",
    "dispatch/src/bin/selector.rs": "fn main() {}\n",
    "dispatch/tests/test_dispatch.py": "def test_dispatch():\n    pass\n",
    "dispatch/tests/fixtures/worker_entry.mjs": "export const worker = true;\n",
    "preview/package-lock.json": '{"name": "mock-lock", "packages": {}}\n',
    "session/newer/probe.py": "def probe():\n    return {}\n",
    "conversation/engine24/portable.sh": "#!/bin/sh\nexit 0\n",
    "conversation/acceptance.json": '{"accepted": true}\n',
    "conversation/attribution/observer.cjs": "// observer\n",
    "conversation/demo/repro/run.sh": "#!/bin/sh\nexit 0\n",
    "conversation/demo/run.py": "def main():\n    return 0\n",
    "conversation/demo/helper.mjs": "export const helper = 1;\n",
    "conversation/demo/README.md": "# demo\n",
    "conversation/demo/fixtures/graph.json": '{"nodes": [], "edges": []}\n',
    "conversation/profile/profile.py": "def load_profile():\n    return {}\n",
    "conversation/profile/policy.json": '{"mode": "mock"}\n',
    "conversation/profile/README.md": "# profile\n",
    "conversation/profile/subdir/rules.toml": "rule = true\n",
}

FORBIDDEN_TEXT_FILES = {
    "host/results/gate.json": '{"result": "pass"}\n',
    "host/target/release/ozma-js": "built output placeholder\n",
    "host/node_modules/pkg/index.js": "module.exports = {};\n",
    "host/vendor/libfoo.so": "vendor data\n",
    "host/copilot/index.js": "copied copilot placeholder\n",
    "host/@github/copilot/index.js": "copied scope placeholder\n",
    "host/.gitignore": "target\n",
    "host/.hidden/secret.py": "SECRET = True\n",
    "host/build.rs.bak": "backup\n",
    "host/leak.so": "not really a library\n",
    "host/tests/fixtures/blob.bin": "binary placeholder\n",
    "host/tests/fixtures/.secret.py": "SECRET = True\n",
    "host/tests/fixtures/archive.tgz": "archive placeholder\n",
    "dispatch/results/dispatch.json": '{"result": "pass"}\n',
    "dispatch/__pycache__/preload.cpython-312.pyc": "bytecode\n",
    "dispatch/node_modules/x/index.js": "module.exports = {};\n",
    "preview/preview.py": "print('not packaged')\n",
    "preview/build.sh": "#!/bin/sh\necho not-packaged\n",
    "preview/tests/test_preview.py": "def test_preview():\n    pass\n",
    "session/newer/pty_turns.py": "def turns():\n    return []\n",
    "session/newer/README.md": "# newer\n",
    "session/newer/results/session.json": '{"user": "data"}\n',
    "session/probe.py": "def old_probe():\n    return {}\n",
    "session/README.md": "# session\n",
    "conversation/engine24/extra.py": "EXTRA = True\n",
    "conversation/acceptance-extra.json": '{"accepted": "no"}\n',
    "conversation/attribution/other.cjs": "// extra\n",
    "conversation/demo/node_modules/x/index.js": "module.exports = {};\n",
    "conversation/demo/results/run.json": '{"user": "data"}\n',
    "conversation/demo/out/run.json": '{"output": true}\n',
    "conversation/demo/blob.so": "shared object placeholder\n",
    "conversation/demo/__pycache__/run.cpython-312.pyc": "bytecode\n",
    "conversation/demo/.hidden.py": "SECRET = True\n",
    "conversation/profile/out/user.json": '{"user": "data"}\n',
    "conversation/profile/results/user.json": '{"user": "data"}\n',
    "conversation/profile/copilot/index.js": "copied copilot placeholder\n",
    "conversation/profile/.cache/state.json": '{"state": true}\n',
}


def write_file(root: Path, relative: str, content: object) -> Path:
    path = root / relative
    path.parent.mkdir(parents=True, exist_ok=True)
    if isinstance(content, bytes):
        path.write_bytes(content)
    else:
        path.write_text(str(content), encoding="utf-8")
    return path


def max_size_json() -> bytes:
    return b"[" + (b" " * (MAX_SOURCE_FILE_BYTES - 2)) + b"]"


class ConversationArchiveTests(unittest.TestCase):
    def make_project(
        self,
        root: Path,
        *,
        include_readme: bool = True,
        include_limit: bool = True,
    ) -> tuple[Path, Path, Path]:
        project = root / "project" / "ozma"
        js_runner = project / "scripts" / "intent_pilot" / "js_runner"
        packaging = js_runner / "conversation" / "packaging"
        packaging.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(PACKAGE_PY, packaging / "package.py")

        write_file(project, "COPYING", "project copying notice\n")
        write_file(project, "LICENSE.txt", "project full license text\n")

        for relative, content in INCLUDED_FILES.items():
            write_file(js_runner, relative, content)
        for relative, content in FORBIDDEN_TEXT_FILES.items():
            write_file(js_runner, relative, content)

        if include_readme:
            write_file(
                js_runner,
                "conversation/README.md",
                "# Conversation pilot\n\nMock README.\n",
            )

        if include_limit:
            write_file(
                js_runner,
                "conversation/demo/fixtures/limit.json",
                max_size_json(),
            )

        # Binary content disguised with allowed source extensions.
        write_file(
            js_runner,
            "host/tests/fixtures/elf.rs",
            b"\x7fELF\x02\x01\x01\x00binary\n",
        )
        write_file(
            js_runner,
            "host/tests/fixtures/nul.json",
            b'{"x": "has\x00nul"}\n',
        )
        write_file(
            js_runner,
            "host/tests/fixtures/badutf8.py",
            b"\xff\xfe\xfa invalid utf-8\n",
        )
        write_file(
            js_runner,
            "host/tests/fixtures/large.rs",
            b"x" * (MAX_SOURCE_FILE_BYTES + 1),
        )
        write_file(
            js_runner,
            "conversation/demo/large.py",
            b"y" * (MAX_SOURCE_FILE_BYTES + 1),
        )

        # Symlinks, including a directory symlink, must never be followed.
        os.symlink(
            "../../../src/main.rs",
            js_runner / "host/tests/fixtures/link.py",
        )
        os.symlink("tests", js_runner / "host/linked_dir")
        os.symlink("run.py", js_runner / "conversation/demo/link.py")
        os.symlink("policy.json", js_runner / "conversation/profile/link.json")
        return project, js_runner, packaging / "package.py"

    def expected_archive_names(self, *, include_readme: bool, include_limit: bool) -> set[str]:
        prefix = "ozma-js-conversation/"
        names = {prefix + relative for relative in INCLUDED_FILES}
        names.add(prefix + "COPYING")
        names.add(prefix + "LICENSE.txt")
        if include_limit:
            names.add(prefix + "conversation/demo/fixtures/limit.json")
        if include_readme:
            names.add(prefix + "conversation/README.md")
            names.add(prefix + "README.md")
        return names

    def run_package(self, package_py: Path, out: Path, cwd: Path) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [sys.executable, str(package_py), "--out", str(out)],
            cwd=str(cwd),
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            timeout=60,
        )

    def test_deterministic_source_only_archive_and_overwrite_refusal(self) -> None:
        with tempfile.TemporaryDirectory(prefix="ozma-conversation-package-") as td:
            root = Path(td)
            project, js_runner, package_py = self.make_project(root)
            out1 = root / "nested" / "out" / "one.tar.gz"
            out2 = root / "two.tar.gz"

            first = self.run_package(package_py, out1, cwd=root)
            self.assertEqual(first.returncode, 0, first.stderr)
            self.assertIn("wrote", first.stdout)
            self.assertTrue(out1.is_file())
            self.assertEqual(out1.read_bytes()[4:8], b"\x00\x00\x00\x00")

            # Source timestamps and permissions must not affect archive bytes.
            for path in js_runner.rglob("*"):
                if path.is_file() and not path.is_symlink():
                    os.utime(path, (1_000_000_000, 1_000_000_000))
                    os.chmod(path, 0o600)
            os.chmod(js_runner / "host/repro/run.sh", 0o700)

            second = self.run_package(package_py, out2, cwd=root)
            self.assertEqual(second.returncode, 0, second.stderr)
            self.assertEqual(
                hashlib.sha256(out1.read_bytes()).hexdigest(),
                hashlib.sha256(out2.read_bytes()).hexdigest(),
            )
            self.assertEqual(out1.read_bytes(), out2.read_bytes())

            expected = self.expected_archive_names(
                include_readme=True, include_limit=True
            )
            with tarfile.open(out1, "r:gz") as archive:
                members = archive.getmembers()
                names = [member.name for member in members]
                self.assertEqual(names, sorted(names))
                self.assertEqual(len(names), len(set(names)))
                self.assertEqual(set(names), expected)
                contents = {
                    member.name: archive.extractfile(member).read()
                    for member in members
                }
                for member in members:
                    self.assertTrue(member.isfile(), member.name)
                    self.assertEqual(member.mtime, 0, member.name)
                    self.assertEqual(member.uid, 0, member.name)
                    self.assertEqual(member.gid, 0, member.name)
                    self.assertEqual(member.uname, "", member.name)
                    self.assertEqual(member.gname, "", member.name)
                    expected_mode = 0o755 if member.name.endswith(".sh") else 0o644
                    self.assertEqual(member.mode, expected_mode, member.name)
                    self.assertTrue(
                        member.name.startswith("ozma-js-conversation/"),
                        member.name,
                    )

            prefix = "ozma-js-conversation/"
            for name in names:
                self.assertNotIn("conversation/packaging/", name)
                self.assertNotIn("..", name.split("/"))
                self.assertNotIn("\\", name)
                for forbidden in (
                    "node_modules",
                    "results",
                    "/target/",
                    "/vendor/",
                    "/copilot/",
                    "@github",
                    "/out/",
                    "__pycache__",
                    "/.hidden",
                    "/.cache",
                    ".so",
                    ".bin",
                    ".bak",
                    ".pyc",
                    ".tgz",
                    "elf.rs",
                    "large.rs",
                    "large.py",
                    "nul.json",
                    "badutf8.py",
                    "link.py",
                    "linked_dir",
                    "link.json",
                ):
                    self.assertNotIn(forbidden, name, name)

            self.assertEqual(
                contents[prefix + "COPYING"],
                b"project copying notice\n",
            )
            self.assertEqual(
                contents[prefix + "LICENSE.txt"],
                b"project full license text\n",
            )
            self.assertEqual(
                contents[prefix + "conversation/engine24/portable.sh"],
                b"#!/bin/sh\nexit 0\n",
            )
            self.assertEqual(
                contents[prefix + "conversation/acceptance.json"],
                b'{"accepted": true}\n',
            )
            self.assertEqual(
                contents[prefix + "conversation/attribution/observer.cjs"],
                b"// observer\n",
            )
            self.assertEqual(
                contents[prefix + "README.md"],
                contents[prefix + "conversation/README.md"],
            )
            self.assertEqual(
                contents[prefix + "conversation/README.md"],
                b"# Conversation pilot\n\nMock README.\n",
            )
            self.assertEqual(
                {name for name in names if name.startswith(prefix + "preview/")},
                {prefix + "preview/package-lock.json"},
            )
            self.assertEqual(
                {name for name in names if name.startswith(prefix + "session/")},
                {prefix + "session/newer/probe.py"},
            )
            self.assertEqual(
                len(contents[prefix + "conversation/demo/fixtures/limit.json"]),
                MAX_SOURCE_FILE_BYTES,
            )
            self.assertIn(prefix + "conversation/demo/fixtures/graph.json", contents)
            self.assertIn(prefix + "conversation/profile/policy.json", contents)
            self.assertIn(prefix + "host/tests/fixtures/data.json", contents)

            # Existing regular files, symlinks and directories are never overwritten.
            sentinel = root / "existing.tar.gz"
            sentinel.write_bytes(b"sentinel output\n")
            refused = self.run_package(package_py, sentinel, cwd=root)
            self.assertNotEqual(refused.returncode, 0)
            self.assertIn("refusing to overwrite", refused.stderr)
            self.assertEqual(sentinel.read_bytes(), b"sentinel output\n")

            target = root / "symlink-target.bin"
            target.write_bytes(b"do not touch\n")
            link_out = root / "symlink-output.tar.gz"
            os.symlink(target, link_out)
            refused_link = self.run_package(package_py, link_out, cwd=root)
            self.assertNotEqual(refused_link.returncode, 0)
            self.assertIn("refusing to overwrite", refused_link.stderr)
            self.assertTrue(link_out.is_symlink())
            self.assertEqual(target.read_bytes(), b"do not touch\n")

            dir_out = root / "directory-output.tar.gz"
            dir_out.mkdir()
            refused_dir = self.run_package(package_py, dir_out, cwd=root)
            self.assertNotEqual(refused_dir.returncode, 0)
            self.assertIn("refusing to overwrite", refused_dir.stderr)
            self.assertTrue(dir_out.is_dir())
            self.assertEqual(list(dir_out.iterdir()), [])

            # No temporary archive files were left behind.
            leftovers = [
                path.name
                for path in root.rglob(".ozma-conversation-archive-*")
            ]
            self.assertEqual(leftovers, [])

            # The unpacked root files resolve as expected.
            extracted = root / "extracted"
            extracted.mkdir()
            with tarfile.open(out1, "r:gz") as archive:
                archive.extractall(extracted, filter="data")
            unpacked = extracted / "ozma-js-conversation"
            self.assertEqual(
                (unpacked / "COPYING").read_text(encoding="utf-8"),
                "project copying notice\n",
            )
            self.assertEqual(
                (unpacked / "LICENSE.txt").read_text(encoding="utf-8"),
                "project full license text\n",
            )
            self.assertEqual(
                (unpacked / "README.md").read_bytes(),
                (unpacked / "conversation/README.md").read_bytes(),
            )
            self.assertFalse((unpacked / "conversation/packaging").exists())

    def test_optional_readme_absent_or_symlinked_is_not_required(self) -> None:
        with tempfile.TemporaryDirectory(prefix="ozma-conversation-readme-") as td:
            root = Path(td)
            project, js_runner, package_py = self.make_project(
                root, include_readme=False, include_limit=False
            )
            out = root / "without-readme.tar.gz"
            run = self.run_package(package_py, out, cwd=root)
            self.assertEqual(run.returncode, 0, run.stderr)
            with tarfile.open(out, "r:gz") as archive:
                names = {member.name for member in archive.getmembers()}
            self.assertNotIn("ozma-js-conversation/README.md", names)
            self.assertNotIn("ozma-js-conversation/conversation/README.md", names)
            self.assertIn("ozma-js-conversation/conversation/demo/README.md", names)
            self.assertIn("ozma-js-conversation/conversation/profile/README.md", names)

            # A symlink README is unavailable, not followed and not packaged.
            external = root / "external-readme.md"
            external.write_text("# external\n", encoding="utf-8")
            os.symlink(external, js_runner / "conversation" / "README.md")
            out_link = root / "symlink-readme.tar.gz"
            run_link = self.run_package(package_py, out_link, cwd=root)
            self.assertEqual(run_link.returncode, 0, run_link.stderr)
            with tarfile.open(out_link, "r:gz") as archive:
                link_names = {member.name for member in archive.getmembers()}
            self.assertNotIn("ozma-js-conversation/README.md", link_names)
            self.assertNotIn(
                "ozma-js-conversation/conversation/README.md", link_names
            )

            # An oversized README is excluded as well.
            os.unlink(js_runner / "conversation" / "README.md")
            (js_runner / "conversation" / "README.md").write_bytes(
                b"# big\n" + b"x" * MAX_SOURCE_FILE_BYTES
            )
            out_big = root / "big-readme.tar.gz"
            run_big = self.run_package(package_py, out_big, cwd=root)
            self.assertEqual(run_big.returncode, 0, run_big.stderr)
            with tarfile.open(out_big, "r:gz") as archive:
                big_names = {member.name for member in archive.getmembers()}
            self.assertNotIn("ozma-js-conversation/README.md", big_names)
            self.assertNotIn(
                "ozma-js-conversation/conversation/README.md", big_names
            )

    def test_missing_required_sources_and_required_symlinks_fail_without_output(self) -> None:
        missing_cases = (
            ("ozma/COPYING", "file"),
            ("ozma/LICENSE.txt", "file"),
            ("host/Cargo.toml", "file"),
            ("host/build.rs", "file"),
            ("host/src/main.rs", "file"),
            ("dispatch/Cargo.toml", "file"),
            ("dispatch/preload.cjs", "file"),
            ("dispatch/src/lib.rs", "file"),
            ("preview/package-lock.json", "file"),
            ("session/newer/probe.py", "file"),
            ("conversation/engine24/portable.sh", "file"),
            ("conversation/acceptance.json", "file"),
            ("conversation/attribution/observer.cjs", "file"),
            ("conversation/demo", "dir"),
            ("conversation/profile", "dir"),
        )
        for relative, kind in missing_cases:
            with self.subTest(relative=relative):
                with tempfile.TemporaryDirectory(
                    prefix="ozma-conversation-missing-"
                ) as td:
                    root = Path(td)
                    project, js_runner, package_py = self.make_project(
                        root, include_limit=False
                    )
                    if relative.startswith("ozma/"):
                        target = project / relative.split("/", 1)[1]
                    else:
                        target = js_runner / relative
                    if kind == "dir":
                        shutil.rmtree(target)
                    else:
                        target.unlink()
                    out = root / "missing.tar.gz"
                    result = self.run_package(package_py, out, cwd=root)
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn("package.py:", result.stderr)
                    self.assertFalse(out.exists())
                    self.assertEqual(
                        list(root.glob(".ozma-conversation-archive-*")), []
                    )

        for relative, target_getter in (
            ("ozma/COPYING", lambda project, js_runner: project / "COPYING"),
            (
                "ozma/LICENSE.txt",
                lambda project, js_runner: project / "LICENSE.txt",
            ),
            (
                "preview/package-lock.json",
                lambda project, js_runner: js_runner / "preview/package-lock.json",
            ),
            (
                "session/newer/probe.py",
                lambda project, js_runner: js_runner / "session/newer/probe.py",
            ),
            (
                "dispatch/preload.cjs",
                lambda project, js_runner: js_runner / "dispatch/preload.cjs",
            ),
            (
                "conversation/engine24/portable.sh",
                lambda project, js_runner: (
                    js_runner / "conversation/engine24/portable.sh"
                ),
            ),
            (
                "conversation/acceptance.json",
                lambda project, js_runner: js_runner / "conversation/acceptance.json",
            ),
            (
                "conversation/attribution/observer.cjs",
                lambda project, js_runner: (
                    js_runner / "conversation/attribution/observer.cjs"
                ),
            ),
        ):
            with self.subTest(symlink=relative):
                with tempfile.TemporaryDirectory(
                    prefix="ozma-conversation-symlink-required-"
                ) as td:
                    root = Path(td)
                    project, js_runner, package_py = self.make_project(
                        root, include_limit=False
                    )
                    target = target_getter(project, js_runner)
                    replacement = root / "replacement-source"
                    replacement.write_text("replacement source\n", encoding="utf-8")
                    target.unlink()
                    os.symlink(replacement, target)
                    out = root / "required-symlink.tar.gz"
                    result = self.run_package(package_py, out, cwd=root)
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn("package.py:", result.stderr)
                    self.assertTrue(
                        "symlink" in result.stderr or "missing" in result.stderr,
                        result.stderr,
                    )
                    self.assertFalse(out.exists())


if __name__ == "__main__":
    unittest.main()
