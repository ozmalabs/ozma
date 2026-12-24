#!/usr/bin/env python3
"""Offline mock-based tests and live sandbox proof for the preview scripts."""

from __future__ import annotations

import base64
import errno
import hashlib
import io
import json
import os
import shutil
import signal
import socket
import stat
import subprocess
import sys
import tarfile
import tempfile
import time
import unittest
from pathlib import Path
from unittest import mock

sys.dont_write_bytecode = True

TESTS_DIR = Path(__file__).resolve().parent
PREVIEW_DIR = TESTS_DIR.parent
sys.path.insert(0, str(PREVIEW_DIR))

import preview  # noqa: E402
import preview_sandbox  # noqa: E402

def temp_root(prefix: str) -> tempfile.TemporaryDirectory:
    return tempfile.TemporaryDirectory(prefix=prefix)


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sri512(data: bytes) -> str:
    return "sha512-" + base64.b64encode(hashlib.sha512(data).digest()).decode("ascii")


def make_tgz(path: Path, files: dict[str, bytes]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    with tarfile.open(path, "w:gz") as archive:
        for relative, data in sorted(files.items()):
            info = tarfile.TarInfo(name=f"package/{relative}")
            info.size = len(data)
            info.mode = 0o644
            info.mtime = 0
            archive.addfile(info, io.BytesIO(data))


def write_executable(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")
    path.chmod(0o755)


def write_preview_test_python(path: Path) -> None:
    """Test-only Python wrapper that runs the real preview.py with mock pins.

    fetch-modules is mocked to create small synthetic modules after validating
    the shipped relative lockfile with the real validator. run/verify-build
    execute the real preview.py code after pinning expected hashes to the
    synthetic mock module files in --out.
    """
    script = """#!/usr/bin/python3
import hashlib, importlib.util, json, sys
from pathlib import Path
sys.dont_write_bytecode = True
args = sys.argv[1:]
script = Path(args[0]).resolve()
subargs = args[1:]
if not script.is_file():
    print("missing preview.py: " + str(script), file=sys.stderr)
    raise SystemExit(2)
sys.path.insert(0, str(script.parent))
spec = importlib.util.spec_from_file_location("preview_under_test", script)
mod = importlib.util.module_from_spec(spec)
spec.loader.exec_module(mod)

def sha(path):
    digest = hashlib.sha256()
    with Path(path).open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()

if subargs and subargs[0] == "fetch-modules":
    lockfile = Path(subargs[subargs.index("--lockfile") + 1]).resolve()
    if lockfile.parent != script.parent.resolve():
        print("lockfile is not the shipped relative preview/package-lock.json: " + str(lockfile), file=sys.stderr)
        raise SystemExit(3)
    entries = mod.validate_lockfile(lockfile)
    if len(entries) != 2:
        print("expected exactly two pinned npm artifacts", file=sys.stderr)
        raise SystemExit(3)
    dest = Path(subargs[subargs.index("--dest") + 1])
    copilot = dest / "node_modules/@github/copilot"
    copilot.mkdir(parents=True, exist_ok=True)
    (copilot / "index.js").write_text("mock verified copilot entry\\n", encoding="utf-8")
    (copilot / "package.json").write_text(json.dumps({"name": "@github/copilot", "version": mod.COPILOT_VERSION}), encoding="utf-8")
    libroot = dest / "node_modules/@kungfu-tech/libnode-linux-x64"
    node = libroot / "dist/node"
    (node / "include").mkdir(parents=True, exist_ok=True)
    (node / "libnode.so.127").write_text("mock verified libnode\\n", encoding="utf-8")
    (node / "include/node.h").write_text("// mock node header\\n", encoding="utf-8")
    (libroot / "package.json").write_text(json.dumps({"name": "@kungfu-tech/libnode-linux-x64", "version": mod.LIBNODE_VERSION}), encoding="utf-8")
    print(json.dumps({"mock_fetch": True, "entries": len(entries), "lockfile": lockfile.name}))
    raise SystemExit(0)

if "--out" in subargs:
    out = Path(subargs[subargs.index("--out") + 1])
    try:
        mod.COPILOT_ENTRY_SHA256 = sha(out / mod.COPILOT_ENTRY_REL)
        mod.LIBNODE_SHA256 = sha(out / mod.LIBNODE_REL)
    except OSError:
        pass
raise SystemExit(mod.main(subargs))
"""
    write_executable(path, script)


def mock_runner_source(receipt: Path) -> str:
    return f"""#!/usr/bin/python3
import json, os, signal, socket, stat, sys, time
receipt = {str(receipt)!r}
argv = sys.argv
record = {{
    "argv": argv,
    "cwd": os.getcwd(),
    "stat_home_mode": oct(stat.S_IMODE(os.stat(os.environ["HOME"]).st_mode)),
    "stat_work_mode": oct(stat.S_IMODE(os.stat(os.getcwd()).st_mode)),
    "env": {{k: os.environ.get(k) for k in (
        "HOME", "TMPDIR", "PATH", "TERM", "LANG", "COPILOT_AUTO_UPDATE",
        "COPILOT_OFFLINE", "HTTP_PROXY", "HTTPS_PROXY", "NO_PROXY",
        "XDG_CONFIG_HOME", "XDG_CACHE_HOME", "XDG_DATA_HOME", "XDG_STATE_HOME",
        "GITHUB_TOKEN", "GH_TOKEN", "CARGO_REGISTRY_TOKEN", "OZMA_LIBNODE"
    )}},
    "env_keys": sorted(os.environ),
}}
net = {{}}
for name, fam in (("inet", socket.AF_INET), ("inet6", socket.AF_INET6)):
    try:
        s = socket.socket(fam, socket.SOCK_STREAM)
        net[name] = "allowed"
        s.close()
    except OSError as exc:
        net[name] = exc.errno
a, b = socket.socketpair(socket.AF_UNIX, socket.SOCK_STREAM)
a.sendall(b"unixpair")
net["unixpair"] = b.recv(8) == b"unixpair"
a.close(); b.close()
record["net"] = net
with open(receipt, "w", encoding="utf-8") as stream:
    json.dump(record, stream)
stats = "--stats" in argv
if "--version" in argv:
    print("MOCK-VERSION")
    print(json.dumps({{"mock_stats": stats}}), file=sys.stderr)
    raise SystemExit(0)
if "--help" in argv:
    print("MOCK-HELP")
    print(json.dumps({{"mock_stats": stats}}), file=sys.stderr)
    raise SystemExit(0)
count = [0]
def on_winch(signum, frame):
    os.write(1, b"\\nConfirm with number keys\\n")
def on_int(signum, frame):
    count[0] += 1
    if count[0] >= 2:
        raise SystemExit(0)
signal.signal(signal.SIGWINCH, on_winch)
signal.signal(signal.SIGINT, on_int)
os.write(1, b"Confirm with number keys\\n")
while True:
    time.sleep(0.05)
"""


def write_mock_out(out: Path, receipt: Path) -> Path:
    out.mkdir(parents=True, exist_ok=True)
    write_executable(out / "ozma-run", mock_runner_source(receipt))
    write_executable(out / "ozma-js", "#!/bin/sh\nexit 0\n")
    (out / "libozma_dispatch.so").write_text("mock dispatch library\n", encoding="utf-8")
    (out / "dispatch").mkdir(parents=True, exist_ok=True)
    (out / "dispatch/preload.cjs").write_text("// mock preload\n", encoding="utf-8")
    copilot = out / "node_modules/@github/copilot"
    copilot.mkdir(parents=True, exist_ok=True)
    (copilot / "index.js").write_text("mock verified copilot entry\n", encoding="utf-8")
    (copilot / "package.json").write_text(
        json.dumps({"name": "@github/copilot", "version": preview.COPILOT_VERSION}),
        encoding="utf-8",
    )
    libroot = out / "node_modules/@kungfu-tech/libnode-linux-x64"
    node = libroot / "dist/node"
    (node / "include").mkdir(parents=True, exist_ok=True)
    (node / "libnode.so.127").write_text("mock verified libnode\n", encoding="utf-8")
    (node / "include/node.h").write_text("// mock node header\n", encoding="utf-8")
    (libroot / "package.json").write_text(
        json.dumps(
            {
                "name": "@kungfu-tech/libnode-linux-x64",
                "version": preview.LIBNODE_VERSION,
            }
        ),
        encoding="utf-8",
    )
    return out


def write_fake_cargo_with_artifacts(
    path: Path,
    receipt: Path,
    artifacts: Path,
) -> None:
    script = f"""#!/usr/bin/python3
import json, os, shutil, sys
from pathlib import Path
args = sys.argv[1:]
receipt = Path({str(receipt)!r})
record = {{
    "args": args,
    "env": {{
        "OZMA_LIBNODE": os.environ.get("OZMA_LIBNODE"),
        "OZMA_NODE_INCLUDE": os.environ.get("OZMA_NODE_INCLUDE"),
        "CARGO_NET_OFFLINE": os.environ.get("CARGO_NET_OFFLINE"),
        "HOME": os.environ.get("HOME"),
        "TMPDIR": os.environ.get("TMPDIR"),
        "CARGO_REGISTRY_TOKEN": os.environ.get("CARGO_REGISTRY_TOKEN"),
    }},
}}
with receipt.open("a", encoding="utf-8") as stream:
    stream.write(json.dumps(record) + "\\n")
manifest = args[args.index("--manifest-path") + 1]
target = Path(args[args.index("--target-dir") + 1])
label = Path(manifest).parent.name
release = target / "release"
release.mkdir(parents=True, exist_ok=True)
names = {{"host": "ozma-js", "selection": "ozma-run", "dispatch": "libozma_dispatch.so"}}
output = release / names[label]
shutil.copyfile(Path({str(artifacts)!r}) / names[label], output)
output.chmod(0o755)
"""
    write_executable(path, script)


class PinTests(unittest.TestCase):
    def test_pins_match_parent_demo_sh(self):
        demo = PREVIEW_DIR.parent / "demo.sh"
        if not demo.is_file():
            self.skipTest("parent demo.sh is not included in a source release")
        text = demo.read_text(encoding="utf-8")
        self.assertIn(f"@github/copilot@{preview.COPILOT_VERSION}", text)
        self.assertIn(
            f"@kungfu-tech/libnode-linux-x64@{preview.LIBNODE_VERSION}", text
        )
        self.assertIn(preview.COPILOT_ENTRY_SHA256, text)
        self.assertIn(preview.LIBNODE_SHA256, text)


class FetchVerificationTests(unittest.TestCase):
    def test_default_lockfile_is_shipped_relative_and_minimal(self):
        self.assertEqual(preview.DEFAULT_LOCKFILE, PREVIEW_DIR / "package-lock.json")
        self.assertTrue(preview.DEFAULT_LOCKFILE.is_file())
        data = json.loads(preview.DEFAULT_LOCKFILE.read_text(encoding="utf-8"))
        self.assertEqual(
            set(data["packages"]),
            {
                "node_modules/@github/copilot",
                "node_modules/@kungfu-tech/libnode-linux-x64",
            },
        )
        entries = preview.validate_lockfile(preview.DEFAULT_LOCKFILE)
        self.assertEqual(
            [(entry["name"], entry["version"]) for entry in entries],
            [
                ("@github/copilot", "0.0.369"),
                ("@kungfu-tech/libnode-linux-x64", "22.22.3-kf.4"),
            ],
        )
        self.assertEqual(
            [entry["integrity"] for entry in entries],
            [
                "sha512-uIjzFTYyRSoql/8LqZCUICOV24utytlRnYuu4LsEzRISox9FA7MGfuMmcVZrfuvZg4C7gT/o8Ilm7rNICXf7DA==",
                "sha512-Lu/1NcuS9ZuTiFI1hH2ET5dAJQNV6X2OEbYShHgJObMcoFD67JHX7fE7HdWSQ60vGhLuRKXyXoFS49XSo1S0ig==",
            ],
        )
        for entry in entries:
            self.assertTrue(entry["resolved"].startswith("https://registry.npmjs.org/"))
            self.assertTrue(entry["integrity"].startswith("sha512-"))

    def test_sri_verification_accepts_and_rejects(self):
        with temp_root("ozma-preview-sri-") as td:
            tarball = Path(td) / "pkg.tgz"
            tarball.write_bytes(b"pinned bytes")
            integrity = sri512(b"pinned bytes")
            preview.verify_tarball_sri(tarball, integrity)
            with self.assertRaises(preview.PreviewError):
                preview.verify_tarball_sri(tarball, sri512(b"other bytes"))

    def test_lockfile_validation_rejects_bad_entries(self):
        with temp_root("ozma-preview-lock-") as td:
            valid = {
                "packages": {
                    "node_modules/@github/copilot": {
                        "version": preview.COPILOT_VERSION,
                        "resolved": "https://registry.npmjs.org/@github/copilot/-/copilot-0.0.369.tgz",
                        "integrity": sri512(b"a"),
                    },
                    "node_modules/@kungfu-tech/libnode-linux-x64": {
                        "version": preview.LIBNODE_VERSION,
                        "resolved": "https://registry.npmjs.org/@kungfu-tech/libnode-linux-x64/-/libnode-linux-x64-22.22.3-kf.4.tgz",
                        "integrity": sri512(b"b"),
                    },
                }
            }
            good = Path(td) / "good.json"
            good.write_text(json.dumps(valid), encoding="utf-8")
            self.assertEqual(len(preview.validate_lockfile(good)), 2)
            cases = []
            for mutate in (
                lambda d: d["packages"]["node_modules/@github/copilot"].update(version="9.9.9"),
                lambda d: d["packages"]["node_modules/@github/copilot"].update(integrity="sha1-deadbeef"),
                lambda d: d["packages"]["node_modules/@github/copilot"].update(
                    resolved="https://user:pass@registry.npmjs.org/a.tgz"
                ),
                lambda d: d["packages"]["node_modules/@github/copilot"].update(
                    resolved="http://registry.npmjs.org/a.tgz"
                ),
                lambda d: d["packages"].pop("node_modules/@kungfu-tech/libnode-linux-x64"),
            ):
                broken = json.loads(json.dumps(valid))
                mutate(broken)
                path = Path(td) / f"bad{len(cases)}.json"
                path.write_text(json.dumps(broken), encoding="utf-8")
                cases.append(path)
            for path in cases:
                with self.assertRaises(preview.PreviewError, msg=path.name):
                    preview.validate_lockfile(path)

    def test_fetch_modules_offline_with_fake_packages(self):
        """Exercise SRI-before-use, npm --ignore-scripts --offline, verification and swap."""
        with temp_root("ozma-preview-fetch-") as td:
            root = Path(td)
            entry_bytes = b"mock copilot index.js\n"
            libnode_bytes = b"mock libnode bytes\n"
            copilot_files = {
                "package.json": json.dumps(
                    {"name": "@github/copilot", "version": preview.COPILOT_VERSION}
                ).encode(),
                "index.js": entry_bytes,
            }
            libnode_files = {
                "package.json": json.dumps(
                    {
                        "name": "@kungfu-tech/libnode-linux-x64",
                        "version": preview.LIBNODE_VERSION,
                    }
                ).encode(),
                "dist/node/libnode.so.127": libnode_bytes,
                "dist/node/include/node.h": b"// mock header\n",
            }
            local_copilot = root / "copilot-src.tgz"
            local_libnode = root / "libnode-src.tgz"
            make_tgz(local_copilot, copilot_files)
            make_tgz(local_libnode, libnode_files)
            lock = {
                "packages": {
                    "node_modules/@github/copilot": {
                        "version": preview.COPILOT_VERSION,
                        "resolved": "https://registry.npmjs.org/@github/copilot/-/copilot-0.0.369.tgz",
                        "integrity": sri512(local_copilot.read_bytes()),
                    },
                    "node_modules/@kungfu-tech/libnode-linux-x64": {
                        "version": preview.LIBNODE_VERSION,
                        "resolved": "https://registry.npmjs.org/@kungfu-tech/libnode-linux-x64/-/libnode-linux-x64-22.22.3-kf.4.tgz",
                        "integrity": sri512(local_libnode.read_bytes()),
                    },
                }
            }
            lockfile = root / "package-lock.json"
            lockfile.write_text(json.dumps(lock), encoding="utf-8")
            dest = root / "out"
            work = root / "work"
            home = root / "home"
            cache = root / "cache"
            downloads = []

            def downloader(url, target):
                downloads.append(url)
                source = local_copilot if "@github/copilot" in url else local_libnode
                target.write_bytes(source.read_bytes())

            with (
                mock.patch.object(preview, "COPILOT_ENTRY_SHA256", sha256_bytes(entry_bytes)),
                mock.patch.object(preview, "LIBNODE_SHA256", sha256_bytes(libnode_bytes)),
            ):
                result = preview.fetch_modules(dest, lockfile, work, home, cache, downloader)
            self.assertEqual(len(downloads), 2)
            self.assertEqual(len(result["tarballs_verified"]), 2)
            self.assertEqual(
                (dest / preview.COPILOT_ENTRY_REL).read_bytes(), entry_bytes
            )
            self.assertEqual((dest / preview.LIBNODE_REL).read_bytes(), libnode_bytes)
            self.assertTrue((dest / preview.LIBNODE_REL).parent.joinpath("include/node.h").is_file())
            self.assertEqual(preview.validate_build_out(dest), "owned")
            self.assertTrue((dest / preview.BUILD_MARKER_NAME).is_file())

            # Tampered tarball must be rejected before npm is invoked.
            bad_lock = json.loads(json.dumps(lock))
            bad_lock["packages"]["node_modules/@github/copilot"]["integrity"] = sri512(b"wrong")
            bad_lockfile = root / "bad-lock.json"
            bad_lockfile.write_text(json.dumps(bad_lock), encoding="utf-8")

            def tampered(url, target):
                target.write_bytes(b"tampered")

            with mock.patch.object(preview.shutil, "which", side_effect=AssertionError("npm must not run")):
                with (
                    mock.patch.object(preview, "COPILOT_ENTRY_SHA256", sha256_bytes(entry_bytes)),
                    mock.patch.object(preview, "LIBNODE_SHA256", sha256_bytes(libnode_bytes)),
                ):
                    with self.assertRaises(preview.PreviewError):
                        preview.fetch_modules(
                            root / "other-out", bad_lockfile, work, home, cache, tampered
                        )

    def test_fetch_modules_refuses_unrelated_out_and_symlinks_without_changes(self):
        with temp_root("ozma-preview-safe-fetch-") as td:
            root = Path(td)
            work = root / "work"
            home = root / "home"
            cache = root / "cache"
            called = []

            def downloader(url, target):
                called.append(url)
                target.write_bytes(b"must not be used")

            unrelated = root / "unrelated-out"
            unrelated.mkdir()
            (unrelated / "sentinel.txt").write_text("keep-sentinel", encoding="utf-8")
            old_modules = unrelated / "node_modules"
            (old_modules / "foreign").mkdir(parents=True)
            (old_modules / "foreign/keep.txt").write_text("keep-nm", encoding="utf-8")
            old_stage = unrelated / ".ozma-preview-stage-existing"
            old_stage.mkdir()
            (old_stage / "keep.txt").write_text("keep-stage", encoding="utf-8")
            old_backup = unrelated / ".node_modules.previous-existing"
            old_backup.mkdir()
            (old_backup / "keep.txt").write_text("keep-backup", encoding="utf-8")
            before = sorted(
                (str(path.relative_to(unrelated)), path.read_bytes())
                for path in unrelated.rglob("*")
                if path.is_file()
            )
            with self.assertRaises(preview.PreviewError):
                preview.fetch_modules(
                    unrelated,
                    preview.DEFAULT_LOCKFILE,
                    work,
                    home,
                    cache,
                    downloader,
                )
            self.assertEqual(called, [])
            after = sorted(
                (str(path.relative_to(unrelated)), path.read_bytes())
                for path in unrelated.rglob("*")
                if path.is_file()
            )
            self.assertEqual(before, after)
            self.assertTrue((old_stage / "keep.txt").is_file())
            self.assertTrue((old_backup / "keep.txt").is_file())

            # Marker-owned prior build with a symlinked node_modules is refused
            # and the symlink target is left untouched.
            external = root / "external-node-modules"
            external.mkdir()
            (external / "sentinel.txt").write_text("keep-external", encoding="utf-8")
            marked = root / "marked-out"
            marked.mkdir()
            (marked / preview.BUILD_MARKER_NAME).write_text(
                json.dumps(preview.BUILD_MARKER), encoding="utf-8"
            )
            os.symlink(external, marked / "node_modules")
            with self.assertRaises(preview.PreviewError):
                preview.fetch_modules(
                    marked,
                    preview.DEFAULT_LOCKFILE,
                    work,
                    home,
                    cache,
                    downloader,
                )
            self.assertEqual(called, [])
            self.assertTrue((marked / "node_modules").is_symlink())
            self.assertEqual((external / "sentinel.txt").read_text(), "keep-external")
            self.assertEqual(sorted(p.name for p in external.iterdir()), ["sentinel.txt"])

            # Symlinked output directory itself is refused before anything changes.
            linked_out = root / "linked-out"
            os.symlink(external, linked_out)
            with self.assertRaises(preview.PreviewError):
                preview.fetch_modules(
                    linked_out,
                    preview.DEFAULT_LOCKFILE,
                    work,
                    home,
                    cache,
                    downloader,
                )
            self.assertEqual(called, [])
            self.assertTrue(linked_out.is_symlink())
            self.assertEqual(sorted(p.name for p in external.iterdir()), ["sentinel.txt"])

    def test_verify_build_rejects_mismatched_entry(self):
        with temp_root("ozma-preview-verify-") as td:
            root = Path(td) / "out"
            for rel in ("ozma-js", "ozma-run", "libozma_dispatch.so", "dispatch/preload.cjs"):
                write_executable(root / rel, "#!/bin/sh\nexit 0\n")
            (root / "node_modules/@github/copilot").mkdir(parents=True)
            (root / "node_modules/@kungfu-tech/libnode-linux-x64/dist/node/include").mkdir(parents=True)
            (root / "node_modules/@github/copilot/index.js").write_text("not pinned")
            (root / "node_modules/@github/copilot/package.json").write_text(
                json.dumps({"version": preview.COPILOT_VERSION})
            )
            (root / "node_modules/@kungfu-tech/libnode-linux-x64/package.json").write_text(
                json.dumps({"version": preview.LIBNODE_VERSION})
            )
            libnode = root / preview.LIBNODE_REL
            libnode.write_text("not pinned")
            (libnode.parent / "include/node.h").write_text("// header")
            with self.assertRaises(preview.PreviewError):
                preview.verify_build(root)


class NoNetworkSandboxTests(unittest.TestCase):
    def test_fail_closed_without_libseccomp(self):
        with self.assertRaises(preview_sandbox.SandboxError):
            preview_sandbox.load_libseccomp("/nonexistent/libseccomp.so.2")
        with mock.patch.object(
            preview_sandbox,
            "load_libseccomp",
            side_effect=preview_sandbox.SandboxError("missing for test"),
        ):
            self.assertEqual(preview.sandbox_exec(["/bin/true"], ctty=False), 125)

    def test_no_network_proof_preserves_unix_sockets(self):
        """Proof: INET socket creation and inherited INET connect fail; AF_UNIX works."""
        with temp_root("ozma-preview-netproof-") as td:
            root = Path(td)
            child = root / "child.py"
            child.write_text(
                "import errno, json, socket, sys\n"
                "fd = int(sys.argv[1]); unix_path = sys.argv[2]; port = int(sys.argv[3])\n"
                "result = {}\n"
                "for name, fam in (('inet', socket.AF_INET), ('inet6', socket.AF_INET6)):\n"
                "    try:\n"
                "        s = socket.socket(fam, socket.SOCK_STREAM); result[name] = 'allowed'; s.close()\n"
                "    except OSError as exc:\n"
                "        result[name] = exc.errno\n"
                "s = socket.socket(fileno=fd)\n"
                "try:\n"
                "    s.connect(('127.0.0.1', port)); result['inherited_connect'] = 'allowed'\n"
                "except OSError as exc:\n"
                "    result['inherited_connect'] = exc.errno\n"
                "finally:\n"
                "    s.close()\n"
                "a, b = socket.socketpair(socket.AF_UNIX, socket.SOCK_STREAM)\n"
                "a.sendall(b'unixpair'); result['unixpair'] = b.recv(8) == b'unixpair'\n"
                "a.close(); b.close()\n"
                "u = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)\n"
                "u.connect(unix_path); u.sendall(b'unix-ok'); u.close()\n"
                "result['unix_connect'] = 'ok'\n"
                "print(json.dumps(result))\n",
                encoding="utf-8",
            )

            listener = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
            listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
            listener.bind(("127.0.0.1", 0))
            listener.listen(1)
            port = listener.getsockname()[1]

            inherited = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
            unix_path = root / "unix.sock"
            unix_listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            unix_listener.bind(str(unix_path))
            unix_listener.listen(1)
            unix_listener.settimeout(10)
            try:
                command = [
                    sys.executable,
                    "-B",
                    str(PREVIEW_DIR / "preview.py"),
                    "sandbox-exec",
                    "--",
                    "/usr/bin/python3",
                    str(child),
                    str(inherited.fileno()),
                    str(unix_path),
                    str(port),
                ]
                proc = subprocess.Popen(
                    command,
                    stdout=subprocess.PIPE,
                    stderr=subprocess.PIPE,
                    text=True,
                    pass_fds=(inherited.fileno(),),
                )
                conn, _ = unix_listener.accept()
                with conn:
                    self.assertEqual(conn.recv(16), b"unix-ok")
                stdout, stderr = proc.communicate(timeout=15)
            finally:
                inherited.close()
                listener.close()
                unix_listener.close()
            self.assertEqual(proc.returncode, 0, stderr)
            result = json.loads(stdout.strip().splitlines()[-1])
            self.assertEqual(result["inet"], errno.EPERM)
            self.assertEqual(result["inet6"], errno.EPERM)
            self.assertIn(result["inherited_connect"], (errno.EACCES, errno.EPERM))
            self.assertTrue(result["unixpair"])
            self.assertEqual(result["unix_connect"], "ok")


class BuildScriptTests(unittest.TestCase):
    def _make_mock_tree(self, root: Path, config_path: Path, receipt: Path):
        source_preview = root / "js_runner" / "preview"
        shutil.copytree(
            PREVIEW_DIR,
            source_preview,
            ignore=shutil.ignore_patterns("out", "__pycache__", "*.pyc"),
        )
        js_runner = source_preview.parent
        for component in ("host", "selection", "dispatch"):
            (js_runner / component).mkdir(parents=True, exist_ok=True)
            (js_runner / component / "Cargo.toml").write_text(
                f'[workspace]\n[package]\nname = "mock-{component}"\nversion = "0.0.1"\n',
                encoding="utf-8",
            )
        (js_runner / "selection" / "src").mkdir(parents=True, exist_ok=True)
        (js_runner / "selection" / "src" / "main.rs").write_text("fn main() {}\n")
        (js_runner / "dispatch" / "src").mkdir(parents=True, exist_ok=True)
        (js_runner / "dispatch" / "src" / "lib.rs").write_text("pub fn x() {}\n")
        (js_runner / "dispatch" / "preload.cjs").write_text("// mock preload\n")

        fake_bin = root / "fake-bin"
        fake_bin.mkdir()
        cargo_script = fake_bin / "cargo"
        cargo_script.write_text(
            f"""#!/usr/bin/python3
import json, os, sys
from pathlib import Path
args = sys.argv[1:]
receipt = Path({str(receipt)!r})
config = json.loads(Path({str(config_path)!r}).read_text()) if Path({str(config_path)!r}).exists() else {{}}
record = {{
    "args": args,
    "env": {{
        "OZMA_LIBNODE": os.environ.get("OZMA_LIBNODE"),
        "OZMA_NODE_INCLUDE": os.environ.get("OZMA_NODE_INCLUDE"),
        "CARGO_NET_OFFLINE": os.environ.get("CARGO_NET_OFFLINE"),
        "HOME": os.environ.get("HOME"),
        "TMPDIR": os.environ.get("TMPDIR"),
        "CARGO_REGISTRY_TOKEN": os.environ.get("CARGO_REGISTRY_TOKEN"),
    }},
}}
with receipt.open("a", encoding="utf-8") as stream:
    stream.write(json.dumps(record) + "\\n")
if config.get("fail_offline") and "--offline" in args:
    print("simulated missing offline dependency", file=sys.stderr)
    raise SystemExit(1)
manifest = args[args.index("--manifest-path") + 1]
target = Path(args[args.index("--target-dir") + 1])
label = Path(manifest).parent.name
release = target / "release"
release.mkdir(parents=True, exist_ok=True)
names = {{"host": "ozma-js", "selection": "ozma-run", "dispatch": "libozma_dispatch.so"}}
output = release / names[label]
output.write_text("#!/bin/sh\\nexit 0\\n" if label != "dispatch" else "mock dispatch")
output.chmod(0o755)
""",
            encoding="utf-8",
        )
        cargo_script.chmod(0o755)

        fake_python = root / "fake-python"
        fake_python.write_text(
            """#!/usr/bin/python3
import json, os, sys
from pathlib import Path
args = sys.argv[1:]
if args and args[0].endswith("preview.py"):
    args = args[1:]
if args and args[0] == "prepare-build-out":
    out = Path(args[args.index("--out") + 1])
    out.mkdir(parents=True, exist_ok=True)
    raise SystemExit(0)
if args and args[0] == "fetch-modules":
    dest = Path(args[args.index("--dest") + 1])
    node = dest / "node_modules/@kungfu-tech/libnode-linux-x64/dist/node"
    (node / "include").mkdir(parents=True, exist_ok=True)
    (node / "libnode.so.127").write_text("mock libnode")
    (node / "include/node.h").write_text("// mock header")
    print(json.dumps({"mock": "fetch"}))
    raise SystemExit(0)
if args and args[0] == "verify-build":
    out = Path(args[args.index("--out") + 1])
    required = ["ozma-js", "ozma-run", "libozma_dispatch.so", "dispatch/preload.cjs",
                "node_modules/@kungfu-tech/libnode-linux-x64/dist/node/libnode.so.127"]
    missing = [name for name in required if not (out / name).is_file()]
    if missing:
        print("missing: " + ", ".join(missing), file=sys.stderr)
        raise SystemExit(1)
    raise SystemExit(0)
print("unexpected fake python args: " + repr(args), file=sys.stderr)
raise SystemExit(2)
""",
            encoding="utf-8",
        )
        fake_python.chmod(0o755)
        return source_preview / "build.sh", fake_bin, fake_python

    def _run_build(self, build_script: Path, fake_bin: Path, fake_python: Path, extra_args, tmpdir: Path):
        env = dict(os.environ)
        env["PATH"] = f"{fake_bin}:{os.environ.get('PATH', '/usr/bin:/bin')}"
        env["PYTHON"] = str(fake_python)
        env["TMPDIR"] = str(tmpdir)
        env["CARGO_REGISTRY_TOKEN"] = "super-secret-test-token"
        env["GITHUB_TOKEN"] = "super-secret-github-token"
        return subprocess.run(
            ["bash", str(build_script), *extra_args],
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            timeout=60,
        )

    def test_build_mock_separate_target_dirs_and_cleanup(self):
        with temp_root("ozma-preview-buildtest-") as td:
            root = Path(td)
            tmpdir = root / "tmp"
            tmpdir.mkdir(mode=0o700)
            config = root / "cargo-config.json"
            config.write_text(json.dumps({"fail_offline": False}), encoding="utf-8")
            receipt = root / "cargo-receipt.jsonl"
            build_script, fake_bin, fake_python = self._make_mock_tree(root, config, receipt)
            out = root / "out"
            result = self._run_build(
                build_script, fake_bin, fake_python, ["--out", str(out)], tmpdir
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("Built host (offline, --locked)", result.stderr)
            for rel in ("ozma-js", "ozma-run", "libozma_dispatch.so", "dispatch/preload.cjs"):
                self.assertTrue((out / rel).is_file(), rel)
            self.assertTrue(out.joinpath("node_modules/@kungfu-tech/libnode-linux-x64/dist/node/libnode.so.127").is_file())
            records = [json.loads(line) for line in receipt.read_text().splitlines() if line]
            self.assertEqual(len(records), 3)
            target_dirs = []
            for record, label in zip(records, ("host", "selection", "dispatch")):
                args = record["args"]
                self.assertIn("--locked", args)
                self.assertIn("--release", args)
                self.assertIn("--offline", args)
                self.assertIn(str(out / "node_modules/@kungfu-tech/libnode-linux-x64/dist/node/libnode.so.127"), [record["env"]["OZMA_LIBNODE"]])
                self.assertEqual(record["env"]["CARGO_NET_OFFLINE"], "true")
                self.assertIsNone(record["env"]["CARGO_REGISTRY_TOKEN"])
                target = Path(args[args.index("--target-dir") + 1])
                target_dirs.append(target)
                self.assertTrue(target.is_absolute())
                self.assertNotIn(str(root / "js_runner"), str(target))
                self.assertEqual(target.parent.name, "targets")
                self.assertFalse(out in target.parents)
                self.assertEqual(target.parent.parent.parent, tmpdir)
                self.assertTrue(target.parent.parent.name.startswith("ozma-js-preview-build."))
            self.assertEqual(len(set(target_dirs)), 3)
            for target in target_dirs:
                self.assertFalse(target.parent.parent.exists(), f"temp build dir left behind: {target}")
            envs = [record["env"] for record in records]
            self.assertEqual(len({env["HOME"] for env in envs}), 1)
            self.assertEqual(len({env["TMPDIR"] for env in envs}), 1)
            self.assertNotEqual(envs[0]["HOME"], os.environ.get("HOME"))

    def test_build_refuses_unrelated_out_sentinels_node_modules_and_symlinks(self):
        with temp_root("ozma-preview-buildsafe-") as td:
            root = Path(td)
            tmpdir = root / "tmp"
            tmpdir.mkdir(mode=0o700)
            config = root / "cargo-config.json"
            config.write_text(json.dumps({"fail_offline": False}), encoding="utf-8")
            cargo_receipt = root / "cargo-receipt.jsonl"
            build_script, fake_bin, _ = self._make_mock_tree(
                root / "project", config, cargo_receipt
            )
            launcher = root / "preview-test-python"
            write_preview_test_python(launcher)

            # Unrelated non-empty directory: sentinel, foreign node_modules,
            # and pre-existing staging/backup names must all stay unchanged.
            unrelated = root / "unrelated-out"
            unrelated.mkdir()
            (unrelated / "sentinel.txt").write_text("keep-sentinel", encoding="utf-8")
            foreign = unrelated / "node_modules" / "foreign"
            foreign.mkdir(parents=True)
            (foreign / "keep.txt").write_text("keep-nm", encoding="utf-8")
            old_stage = unrelated / ".ozma-preview-stage-old"
            old_stage.mkdir()
            (old_stage / "keep.txt").write_text("keep-stage", encoding="utf-8")
            old_backup = unrelated / ".node_modules.previous-old"
            old_backup.mkdir()
            (old_backup / "keep.txt").write_text("keep-backup", encoding="utf-8")

            def snapshot(directory: Path):
                return sorted(
                    (str(path.relative_to(directory)), path.is_symlink(), path.read_bytes() if path.is_file() and not path.is_symlink() else b"")
                    for path in directory.rglob("*")
                )

            before = snapshot(unrelated)
            result = self._run_build(
                build_script,
                fake_bin,
                launcher,
                ["--out", str(unrelated)],
                tmpdir,
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("refusing non-empty unrelated output directory", result.stderr)
            self.assertEqual(snapshot(unrelated), before)
            self.assertEqual((unrelated / "sentinel.txt").read_text(), "keep-sentinel")
            self.assertEqual((foreign / "keep.txt").read_text(), "keep-nm")
            self.assertFalse((unrelated / "ozma-js").exists())
            self.assertFalse(cargo_receipt.exists())

            # Marker-owned directory with an unowned sentinel also stays intact.
            marked = root / "marked-out"
            marked.mkdir()
            (marked / preview.BUILD_MARKER_NAME).write_text(
                json.dumps(preview.BUILD_MARKER), encoding="utf-8"
            )
            (marked / "sentinel.txt").write_text("keep-marked-sentinel", encoding="utf-8")
            marked_nm = marked / "node_modules" / "foreign"
            marked_nm.mkdir(parents=True)
            (marked_nm / "keep.txt").write_text("keep-marked-nm", encoding="utf-8")
            marked_before = snapshot(marked)
            result = self._run_build(
                build_script,
                fake_bin,
                launcher,
                ["--out", str(marked)],
                tmpdir,
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("unowned entries", result.stderr)
            self.assertEqual(snapshot(marked), marked_before)
            self.assertFalse(cargo_receipt.exists())

            # Symlinked output directory is refused without touching its target.
            external = root / "external-out"
            external.mkdir()
            (external / "sentinel.txt").write_text("keep-external", encoding="utf-8")
            link_out = root / "link-out"
            os.symlink(external, link_out)
            result = self._run_build(
                build_script,
                fake_bin,
                launcher,
                ["--out", str(link_out)],
                tmpdir,
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("refusing symlink output directory", result.stderr)
            self.assertTrue(link_out.is_symlink())
            self.assertEqual((external / "sentinel.txt").read_text(), "keep-external")
            self.assertEqual(list(external.iterdir()), [external / "sentinel.txt"])
            self.assertFalse(cargo_receipt.exists())
            self.assertEqual(list(tmpdir.iterdir()), [])

    def test_offline_failure_is_explicit_and_online_requires_flag(self):
        with temp_root("ozma-preview-buildfail-") as td:
            root = Path(td)
            tmpdir = root / "tmp"
            tmpdir.mkdir(mode=0o700)
            config = root / "cargo-config.json"
            config.write_text(json.dumps({"fail_offline": True}), encoding="utf-8")
            receipt = root / "cargo-receipt.jsonl"
            build_script, fake_bin, fake_python = self._make_mock_tree(root, config, receipt)
            result = self._run_build(
                build_script, fake_bin, fake_python, ["--out", str(root / "out1")], tmpdir
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("--online", result.stderr)
            records = [json.loads(line) for line in receipt.read_text().splitlines() if line]
            self.assertEqual(len(records), 1)
            self.assertIn("--offline", records[0]["args"])

            online_receipt = root / "online-receipt.jsonl"
            receipt = online_receipt
            build_script, fake_bin, fake_python = self._make_mock_tree(root / "online", config, receipt)
            result = self._run_build(
                build_script,
                fake_bin,
                fake_python,
                ["--out", str(root / "out2"), "--online"],
                tmpdir,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("retrying with online dependency access", result.stderr)
            records = [json.loads(line) for line in receipt.read_text().splitlines() if line]
            self.assertEqual(len(records), 6)
            for index in range(0, 6, 2):
                offline, online = records[index], records[index + 1]
                self.assertIn("--offline", offline["args"])
                self.assertNotIn("--offline", online["args"])
                self.assertEqual(offline["env"]["CARGO_NET_OFFLINE"], "true")
                self.assertIsNone(online["env"]["CARGO_NET_OFFLINE"])
                self.assertIn("--locked", online["args"])


class DemoScriptTests(unittest.TestCase):
    def setUp(self):
        self._tmp = temp_root("ozma-preview-demotest-")
        self.root = Path(self._tmp.name)
        os.chmod(self.root, 0o700)
        self.private_tmp = self.root / "tmp"
        self.private_tmp.mkdir(mode=0o700)
        self.launcher = self.root / "preview-test-python"
        write_preview_test_python(self.launcher)

    def tearDown(self):
        self._tmp.cleanup()

    def _make_mock_out(self, receipt: Path) -> Path:
        return write_mock_out(self.root / "mock-out", receipt)

    def _run_demo(self, args):
        env = dict(os.environ)
        env["PYTHON"] = str(self.launcher)
        env["TMPDIR"] = str(self.private_tmp)
        env["GITHUB_TOKEN"] = "mock-should-not-leak"
        env["GH_TOKEN"] = "mock-should-not-leak"
        env["CARGO_REGISTRY_TOKEN"] = "mock-should-not-leak"
        return subprocess.run(
            ["bash", str(PREVIEW_DIR / "demo.sh"), *args],
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            timeout=30,
        )

    def test_version_disable_no_stats_argv_env_sandbox_and_cleanup(self):
        receipt = self.root / "receipt.json"
        out = self._make_mock_out(receipt)
        result = self._run_demo(
            ["--out", str(out), "--version", "--disable", "--no-stats"]
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("MOCK-VERSION", result.stdout)
        record = json.loads(receipt.read_text())
        argv = record["argv"]
        self.assertEqual(
            argv,
            [
                str((out / "ozma-run").resolve()),
                "--host",
                str((out / "ozma-js").resolve()),
                "--preload",
                str((out / "dispatch/preload.cjs").resolve()),
                "--addon",
                str((out / "libozma_dispatch.so").resolve()),
                "--disable",
                str((out / preview.COPILOT_ENTRY_REL).resolve()),
                "--version",
            ],
        )
        self.assertNotIn("--stats", argv)
        self.assertNotIn("--low-memory", argv)
        self.assertEqual(record["stat_home_mode"], "0o700")
        self.assertEqual(record["stat_work_mode"], "0o700")
        env = record["env"]
        self.assertTrue(env["HOME"].startswith(str(self.private_tmp.resolve())))
        self.assertNotIn(env["HOME"], (os.environ.get("HOME"),))
        self.assertEqual(env["PATH"], "/usr/bin:/bin")
        self.assertEqual(env["TERM"], "xterm-256color")
        self.assertEqual(env["LANG"], "C.UTF-8")
        self.assertEqual(env["COPILOT_AUTO_UPDATE"], "false")
        self.assertEqual(env["COPILOT_OFFLINE"], "true")
        self.assertEqual(env["HTTP_PROXY"], "http://127.0.0.1:1")
        self.assertEqual(env["HTTPS_PROXY"], "http://127.0.0.1:1")
        for forbidden in (
            "GITHUB_TOKEN",
            "GH_TOKEN",
            "CARGO_REGISTRY_TOKEN",
            "OZMA_LIBNODE",
        ):
            self.assertIsNone(env[forbidden], forbidden)
            self.assertNotIn(forbidden, record["env_keys"])
        self.assertEqual(record["net"]["inet"], errno.EPERM)
        self.assertEqual(record["net"]["inet6"], errno.EPERM)
        self.assertTrue(record["net"]["unixpair"])
        self.assertFalse(Path(env["HOME"]).exists())
        self.assertFalse(Path(env["HOME"]).parent.exists())
        self.assertEqual(list(self.private_tmp.iterdir()), [])

    def test_help_default_stats_is_preserved_before_disable(self):
        receipt = self.root / "receipt-help.json"
        out = self._make_mock_out(receipt)
        result = self._run_demo(["--out", str(out), "--help", "--disable"])
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("MOCK-HELP", result.stdout)
        self.assertIn('{"mock_stats": true}', result.stderr)
        record = json.loads(receipt.read_text())
        argv = record["argv"]
        self.assertIn("--stats", argv)
        self.assertNotIn("--low-memory", argv)
        self.assertEqual(
            argv[-3:],
            ["--disable", str((out / preview.COPILOT_ENTRY_REL).resolve()), "--help"],
        )
        self.assertLess(argv.index("--stats"), argv.index("--disable"))
        self.assertFalse(Path(record["env"]["HOME"]).exists())
        self.assertEqual(list(self.private_tmp.iterdir()), [])

    def test_low_memory_flag_is_opt_in_and_independent_of_disable(self):
        receipt = self.root / "receipt-low-memory.json"
        out = self._make_mock_out(receipt)
        entry = str((out / preview.COPILOT_ENTRY_REL).resolve())

        both = self._run_demo(
            ["--out", str(out), "--version", "--low-memory", "--disable"]
        )
        self.assertEqual(both.returncode, 0, both.stderr)
        argv = json.loads(receipt.read_text())["argv"]
        self.assertIn("--stats", argv)
        self.assertIn("--disable", argv)
        self.assertIn("--low-memory", argv)
        self.assertLess(argv.index("--disable"), argv.index("--low-memory"))
        self.assertLess(argv.index("--low-memory"), argv.index(entry))
        self.assertLess(argv.index(entry), argv.index("--version"))

        receipt.unlink()
        only = self._run_demo(["--out", str(out), "--version", "--low-memory"])
        self.assertEqual(only.returncode, 0, only.stderr)
        argv = json.loads(receipt.read_text())["argv"]
        self.assertIn("--low-memory", argv)
        self.assertNotIn("--disable", argv)
        self.assertLess(argv.index("--low-memory"), argv.index(entry))
        self.assertEqual(list(self.private_tmp.iterdir()), [])

    def test_interactive_controlled_pty_resize_double_ctrl_c(self):
        receipt = self.root / "receipt-interactive.json"
        out = self._make_mock_out(receipt)
        started = time.monotonic()
        result = self._run_demo(["--out", str(out), "--interactive"])
        elapsed = time.monotonic() - started
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertLess(elapsed, 20)
        self.assertGreaterEqual(result.stdout.count("Confirm with number keys"), 2)
        summary_line = next(
            line for line in result.stderr.splitlines() if line.startswith("ozma preview PTY: ")
        )
        summary = json.loads(summary_line.split("ozma preview PTY: ", 1)[1])
        self.assertTrue(summary["confirmation"])
        self.assertTrue(summary["resized"])
        self.assertTrue(summary["redraw"])
        self.assertEqual(summary["interrupts_to_exit"], 2)
        self.assertEqual(summary["exit_status"], 0)
        self.assertIsNone(summary["failure"])
        record = json.loads(receipt.read_text())
        argv = record["argv"]
        self.assertIn("--stats", argv)
        self.assertNotIn("--low-memory", argv)
        self.assertEqual(
            argv[-1], str((out / preview.COPILOT_ENTRY_REL).resolve())
        )  # no --version/--help argument in interactive mode
        self.assertEqual(record["net"]["inet"], errno.EPERM)
        self.assertFalse(Path(record["env"]["HOME"]).exists())
        self.assertEqual(list(self.private_tmp.iterdir()), [])

    def test_rejects_unsupported_modes_and_account_arguments(self):
        receipt = self.root / "receipt-invalid.json"
        out = self._make_mock_out(receipt)
        for args in (
            ["--out", str(out), "--version", "--login"],
            ["--out", str(out), "login"],
            ["--out", str(out), "--version", "--help"],
            ["--out", str(out), "--version", "extra"],
            ["--out", str(out), "--version", "--disable=1"],
            ["--out", str(out), "--version", "--low-memory=1"],
        ):
            result = self._run_demo(args)
            self.assertNotEqual(result.returncode, 0, args)
            self.assertFalse(receipt.exists(), args)


class PackageScriptTests(unittest.TestCase):
    def _make_project(self, root: Path) -> Path:
        project = root / "project" / "ozma"
        js_runner = project / "scripts/intent_pilot/js_runner"
        preview_mock = js_runner / "preview"
        shutil.copytree(
            PREVIEW_DIR,
            preview_mock,
            ignore=shutil.ignore_patterns("out", "__pycache__", "*.pyc"),
        )
        (project / "COPYING").write_text("project copying text\n", encoding="utf-8")
        (project / "LICENSE.txt").write_text("project license text\n", encoding="utf-8")

        host = js_runner / "host"
        for relative, content in {
            "Cargo.toml": "[workspace]\n",
            "Cargo.lock": "# mock lock\n",
            "build.rs": "fn main() {}\n",
            "csrc/bridge.cc": "// bridge\n",
            "src/main.rs": "fn main() {}\n",
            "README.md": "# host\n",
            "tests/fixtures/argv.mjs": "console.log('fixture');\n",
            "tests/fixtures/data.json": '{"fixture": true}\n',
            "repro/run.sh": "#!/bin/sh\nexit 0\n",
        }.items():
            path = host / relative
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(content, encoding="utf-8")
        selection = js_runner / "selection"
        (selection / "src").mkdir(parents=True)
        (selection / "Cargo.toml").write_text("[workspace]\n", encoding="utf-8")
        (selection / "Cargo.lock").write_text("# mock lock\n", encoding="utf-8")
        (selection / "src/main.rs").write_text(
            'static CATALOG: &str = include_str!("../catalog.json");\nfn main() {}\n',
            encoding="utf-8",
        )
        (selection / "catalog.json").write_text('{"catalog": true}\n', encoding="utf-8")
        (selection / "tables").mkdir()
        (selection / "tables/extra.json").write_text('{"extra": true}\n', encoding="utf-8")
        (selection / "README.md").write_text("# selection\n", encoding="utf-8")
        dispatch = js_runner / "dispatch"
        (dispatch / "src").mkdir(parents=True)
        (dispatch / "Cargo.toml").write_text("[workspace]\n", encoding="utf-8")
        (dispatch / "Cargo.lock").write_text("# mock lock\n", encoding="utf-8")
        (dispatch / "src/lib.rs").write_text("pub fn dispatch() {}\n", encoding="utf-8")
        (dispatch / "preload.cjs").write_text("// preload\n", encoding="utf-8")
        (dispatch / "README.md").write_text("# dispatch\n", encoding="utf-8")

        # Things that must never be packaged.
        forbidden = {
            "host/results/gate.json": '{"result": "pass"}\n',
            "host/target/release/ozma-js": "#!/bin/sh\nexit 0\n",
            "host/node_modules/pkg/index.js": "module.exports = {};\n",
            "host/vendor/libfoo.so": "binary vendor data\n",
            "host/copilot/index.js": "copied copilot placeholder\n",
            "host/build.rs.bak": "backup\n",
            "host/leak.so": "binary\n",
            "host/.hidden": "hidden\n",
            "host/tests/fixtures/blob.bin": "binary\n",
            "host/tests/fixtures/elf.rs": "\x7fELF binary disguised as source\n",
            "host/tests/fixtures/large.rs": "x" * (preview.MAX_SOURCE_FILE_BYTES + 1),
            "selection/target/debug/out": "target output\n",
            "selection/results/selection.json": "{}\n",
            "dispatch/results/dispatch.json": "{}\n",
            "dispatch/node_modules/x/index.js": "module.exports = {};\n",
            "preview/out/ozma-js": "built artifact\n",
            "preview/__pycache__/preview.cpython-312.pyc": "pyc\n",
        }
        for relative, content in forbidden.items():
            path = js_runner / relative
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(content, encoding="utf-8")
        return preview_mock

    def test_package_source_only_filters_forbidden_and_verifies_paths(self):
        with temp_root("ozma-preview-package-") as td:
            root = Path(td)
            preview_mock = self._make_project(root)
            out1 = root / "release1.tar.gz"
            out2 = root / "release2.tar.gz"
            for output in (out1, out2):
                result = subprocess.run(
                    ["bash", str(preview_mock / "package-release.sh"), "--out", str(output)],
                    stdout=subprocess.PIPE,
                    stderr=subprocess.PIPE,
                    text=True,
                    timeout=60,
                )
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn("wrote", result.stdout)
            self.assertEqual(preview.sha256_file(out1), preview.sha256_file(out2))

            info = preview.verify_archive(out1)
            self.assertGreater(info["files"], 10)
            with tarfile.open(out1, "r:gz") as archive:
                members = archive.getmembers()
                names = [member.name for member in members]
                contents = {
                    member.name: archive.extractfile(member).read() for member in members
                }
            for name in names:
                self.assertTrue(name.startswith("ozma-js-preview/"), name)
                self.assertFalse(name.startswith("/"), name)
                self.assertNotIn("..", name.split("/"))
                self.assertNotIn("\\", name)
            required = [
                "ozma-js-preview/COPYING",
                "ozma-js-preview/LICENSE.txt",
                "ozma-js-preview/host/Cargo.toml",
                "ozma-js-preview/host/tests/fixtures/argv.mjs",
                "ozma-js-preview/selection/src/main.rs",
                "ozma-js-preview/selection/catalog.json",
                "ozma-js-preview/selection/tables/extra.json",
                "ozma-js-preview/dispatch/src/lib.rs",
                "ozma-js-preview/dispatch/preload.cjs",
                "ozma-js-preview/preview/build.sh",
                "ozma-js-preview/preview/demo.sh",
                "ozma-js-preview/preview/package-release.sh",
                "ozma-js-preview/preview/package-lock.json",
                "ozma-js-preview/preview/preview.py",
                "ozma-js-preview/preview/preview_sandbox.py",
                "ozma-js-preview/preview/README.md",
            ]
            for name in required:
                self.assertIn(name, names)
            forbidden_fragments = (
                "node_modules",
                "results",
                "/target/",
                "/vendor/",
                "/copilot/",
                "/out/",
                "__pycache__",
                "/.hidden",
                ".so",
                ".bin",
                ".bak",
                "gate.json",
                "elf.rs",
                "large.rs",
            )
            for name in names:
                for fragment in forbidden_fragments:
                    self.assertNotIn(fragment, name, name)
            self.assertEqual(contents["ozma-js-preview/COPYING"], b"project copying text\n")
            self.assertEqual(contents["ozma-js-preview/LICENSE.txt"], b"project license text\n")
            shipped_lock = json.loads(contents["ozma-js-preview/preview/package-lock.json"])
            self.assertEqual(
                set(shipped_lock["packages"]),
                {
                    "node_modules/@github/copilot",
                    "node_modules/@kungfu-tech/libnode-linux-x64",
                },
            )
            self.assertNotIn("ozma-js-preview/selection/results/selection.json", names)
            dev_home_needle = b"/" + b"home" + b"/" + b"matt"
            workspace_needle = b"/" + b"applications" + b"/data" + b"/projects"
            tmp_opencode_needle = b"/" + b"tmp" + b"/" + b"opencode"
            for name, data in contents.items():
                self.assertNotIn(dev_home_needle, data, name)
                self.assertNotIn(workspace_needle, data, name)
                self.assertNotIn(tmp_opencode_needle, data, name)

            # Extract and confirm scripts work from their relative packaged location.
            extracted = root / "unpacked"
            extracted.mkdir()
            with tarfile.open(out1, "r:gz") as archive:
                archive.extractall(extracted, filter="data")
            unpacked_preview = extracted / "ozma-js-preview" / "preview"
            for script in ("build.sh", "demo.sh", "package-release.sh"):
                self.assertTrue((unpacked_preview / script).is_file())
                syntax = subprocess.run(
                    ["bash", "-n", str(unpacked_preview / script)],
                    stdout=subprocess.PIPE,
                    stderr=subprocess.PIPE,
                    text=True,
                )
                self.assertEqual(syntax.returncode, 0, syntax.stderr)
            # The packaged help path resolves relative to the unpacked tree.
            help_run = subprocess.run(
                ["bash", str(unpacked_preview / "package-release.sh"), "--help"],
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
            )
            self.assertEqual(help_run.returncode, 0, help_run.stderr)
            self.assertIn("source-only release tarball", help_run.stdout)

    def test_private_extracted_tarball_build_and_demo_against_mock_siblings(self):
        with temp_root("ozma-preview-extract-") as td:
            root = Path(td)
            os.chmod(root, 0o700)
            preview_mock = self._make_project(root)
            archive_path = root / "ozma-js-preview-source.tar.gz"
            packaged = subprocess.run(
                ["bash", str(preview_mock / "package-release.sh"), "--out", str(archive_path)],
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                timeout=60,
            )
            self.assertEqual(packaged.returncode, 0, packaged.stderr)

            extracted = root / "extracted"
            extracted.mkdir(mode=0o700)
            with tarfile.open(archive_path, "r:gz") as archive:
                archive.extractall(extracted, filter="data")
            unpacked = extracted / "ozma-js-preview"
            unpacked_preview = unpacked / "preview"
            self.assertTrue((unpacked_preview / "package-lock.json").is_file())
            self.assertTrue((unpacked / "selection/catalog.json").is_file())
            self.assertFalse((unpacked / "selection/results/selection.json").exists())

            private_tmp = root / "private-tmp"
            private_tmp.mkdir(mode=0o700)
            launcher = root / "preview-test-python"
            write_preview_test_python(launcher)
            receipt = root / "runner-receipt.json"
            artifacts = root / "artifacts"
            artifacts.mkdir(mode=0o700)
            write_executable(artifacts / "ozma-run", mock_runner_source(receipt))
            write_executable(artifacts / "ozma-js", "#!/bin/sh\nexit 0\n")
            (artifacts / "libozma_dispatch.so").write_text(
                "mock dispatch library\n", encoding="utf-8"
            )
            fake_bin = root / "fake-bin"
            fake_bin.mkdir()
            cargo_receipt = root / "cargo-receipt.jsonl"
            write_fake_cargo_with_artifacts(
                fake_bin / "cargo", cargo_receipt, artifacts
            )

            env = dict(os.environ)
            env["PATH"] = f"{fake_bin}:{os.environ.get('PATH', '/usr/bin:/bin')}"
            env["PYTHON"] = str(launcher)
            env["TMPDIR"] = str(private_tmp)
            env["CARGO_REGISTRY_TOKEN"] = "mock-should-not-leak"
            env["GITHUB_TOKEN"] = "mock-should-not-leak"
            out = root / "out"
            build = subprocess.run(
                ["bash", str(unpacked_preview / "build.sh"), "--out", str(out)],
                env=env,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                timeout=60,
            )
            self.assertEqual(build.returncode, 0, build.stderr)
            self.assertIn(str(unpacked_preview / "package-lock.json"), build.stderr)
            self.assertIn("Built dispatch (offline, --locked)", build.stderr)
            for rel in ("ozma-js", "ozma-run", "libozma_dispatch.so", "dispatch/preload.cjs"):
                self.assertTrue((out / rel).is_file(), rel)
            build_records = [
                json.loads(line)
                for line in cargo_receipt.read_text().splitlines()
                if line
            ]
            self.assertEqual(len(build_records), 3)
            for record in build_records:
                target = Path(record["args"][record["args"].index("--target-dir") + 1])
                self.assertEqual(target.parent.parent.parent, private_tmp)
                self.assertFalse(target.parent.parent.exists())
                self.assertIsNone(record["env"]["CARGO_REGISTRY_TOKEN"])
                self.assertEqual(
                    record["env"]["OZMA_LIBNODE"],
                    str(out / preview.LIBNODE_REL),
                )
            self.assertEqual(list(private_tmp.iterdir()), [])

            demo = subprocess.run(
                [
                    "bash",
                    str(unpacked_preview / "demo.sh"),
                    "--out",
                    str(out),
                    "--version",
                    "--disable",
                    "--low-memory",
                    "--no-stats",
                ],
                env=env,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                timeout=30,
            )
            self.assertEqual(demo.returncode, 0, demo.stderr)
            self.assertIn("MOCK-VERSION", demo.stdout)
            record = json.loads(receipt.read_text())
            argv = record["argv"]
            entry = str((out / preview.COPILOT_ENTRY_REL).resolve())
            self.assertEqual(
                argv,
                [
                    str((out / "ozma-run").resolve()),
                    "--host",
                    str((out / "ozma-js").resolve()),
                    "--preload",
                    str((out / "dispatch/preload.cjs").resolve()),
                    "--addon",
                    str((out / "libozma_dispatch.so").resolve()),
                    "--disable",
                    "--low-memory",
                    entry,
                    "--version",
                ],
            )
            self.assertNotIn("--stats", argv)
            self.assertLess(argv.index("--disable"), argv.index("--low-memory"))
            self.assertLess(argv.index("--low-memory"), argv.index(entry))
            self.assertEqual(record["net"]["inet"], errno.EPERM)
            self.assertTrue(record["net"]["unixpair"])
            self.assertTrue(
                record["env"]["HOME"].startswith(str(private_tmp.resolve()))
            )
            self.assertFalse(Path(record["env"]["HOME"]).exists())
            self.assertNotIn("GITHUB_TOKEN", record["env_keys"])
            self.assertNotIn("CARGO_REGISTRY_TOKEN", record["env_keys"])
            self.assertEqual(list(private_tmp.iterdir()), [])

    def test_package_requires_components_and_license(self):
        with temp_root("ozma-preview-package-fail-") as td:
            root = Path(td)
            preview_mock = self._make_project(root)
            project = preview_mock.parents[3]  # project/ozma
            (project / "COPYING").unlink()
            result = subprocess.run(
                ["bash", str(preview_mock / "package-release.sh"), "--out", str(root / "x.tar.gz")],
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("project license missing", result.stderr)
            self.assertFalse((root / "x.tar.gz").exists())


if __name__ == "__main__":
    unittest.main(verbosity=2)
