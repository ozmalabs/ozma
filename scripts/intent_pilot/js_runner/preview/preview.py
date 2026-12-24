#!/usr/bin/env python3
"""Ozma JS preview helpers: pinned module fetch, sandboxed CLI run, packaging.

This file uses only the Python standard library. See README.md for the safety
boundary: package retrieval/build may access the network only when explicitly
allowed, while every preview CLI execution is placed behind the fail-closed
no-network sandbox in preview_sandbox.py.
"""

from __future__ import annotations

import argparse
import base64
import fcntl
import gzip
import hashlib
import hmac
import io
import json
import os
import pty
import select
import shutil
import signal
import struct
import subprocess
import sys
import tarfile
import tempfile
import termios
import time
import urllib.parse
import urllib.request
from pathlib import Path, PurePosixPath
from typing import Optional

HERE = Path(__file__).resolve().parent
JS_RUNNER_ROOT = HERE.parent
PROJECT_ROOT = HERE.parents[3]
DEFAULT_LOCKFILE = HERE / "package-lock.json"

# Pins copied from ../demo.sh (pinned npm module versions and SHA-256 hashes).
COPILOT_VERSION = "0.0.369"
LIBNODE_VERSION = "22.22.3-kf.4"
COPILOT_ENTRY_SHA256 = (
    "8d92a3f72ae19ed0cc0b18cd4e37bac0f4bf198f78fe9532f52482c4d7f482cf"
)
LIBNODE_SHA256 = (
    "835aaf1749fa8700ff2b636c3acf42d2becc6244d0069326ad116e7eea288bf6"
)

COPILOT_PACKAGE = "@github/copilot"
LIBNODE_PACKAGE = "@kungfu-tech/libnode-linux-x64"
COPILOT_ENTRY_REL = Path("node_modules/@github/copilot/index.js")
LIBNODE_REL = Path(
    "node_modules/@kungfu-tech/libnode-linux-x64/dist/node/libnode.so.127"
)
PRELOAD_REL = Path("dispatch/preload.cjs")
HOST_REL = Path("ozma-js")
RUNNER_REL = Path("ozma-run")
ADDON_REL = Path("libozma_dispatch.so")

TAR_PREFIX = "ozma-js-preview"
PACKAGE_COMPONENTS = ("host", "selection", "dispatch", "preview")
BUILD_MARKER_NAME = ".ozma-preview-build.json"
BUILD_MARKER = {"owner": "ozma-js-preview", "schema": 1}
OWNED_OUTPUT_ENTRIES = {
    BUILD_MARKER_NAME,
    "node_modules",
    "ozma-js",
    "ozma-run",
    "libozma_dispatch.so",
    "dispatch",
}
MAX_SOURCE_FILE_BYTES = 4 * 1024 * 1024
MAX_TARBALL_BYTES = 256 * 1024 * 1024

FORBIDDEN_PARTS = {
    "node_modules",
    "target",
    "results",
    "vendor",
    "__pycache__",
    ".git",
    ".cargo",
    "out",
    "build",
    "dist",
    ".venv",
    "@github",
    "copilot",
}
FORBIDDEN_SUFFIXES = {
    ".so",
    ".a",
    ".o",
    ".rlib",
    ".rmeta",
    ".pyc",
    ".pyo",
    ".dll",
    ".dylib",
    ".exe",
    ".node",
    ".wasm",
    ".bin",
    ".tgz",
    ".gz",
    ".zip",
    ".deb",
    ".rpm",
    ".log",
    ".db",
    ".sqlite",
    ".sqlite3",
}
ALLOWED_BASENAMES = {
    "Cargo.toml",
    "Cargo.lock",
    "build.rs",
    "rust-toolchain.toml",
    "README",
    "README.md",
    "LICENSE",
    "LICENSE.md",
    "NOTICE",
    "COPYING",
    "preload.cjs",
}
ALLOWED_SUFFIXES = {
    ".rs",
    ".c",
    ".cc",
    ".cpp",
    ".cxx",
    ".h",
    ".hh",
    ".hpp",
    ".py",
    ".sh",
    ".js",
    ".mjs",
    ".cjs",
    ".json",
    ".toml",
    ".md",
    ".txt",
    ".lock",
}
REQUIRED_PACKAGE_FILES = (
    "COPYING",
    "LICENSE.txt",
    "host/Cargo.toml",
    "host/build.rs",
    "host/csrc/bridge.cc",
    "host/src/main.rs",
    "selection/Cargo.toml",
    "dispatch/Cargo.toml",
    "preview/build.sh",
    "preview/demo.sh",
    "preview/package-release.sh",
    "preview/package-lock.json",
    "preview/preview.py",
    "preview/preview_sandbox.py",
    "preview/README.md",
)

BINARY_MAGICS = (
    b"\x7fELF",
    b"MZ",
    b"\x1f\x8b",
    b"PK\x03\x04",
    b"\xcf\xfa\xed\xfe",
    b"\xce\xfa\xed\xfe",
    b"\xca\xfe\xba\xbe",
    b"\x00asm",
    b"SQLite format 3\x00",
)


class PreviewError(RuntimeError):
    pass


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def ensure_linux_x86_64() -> None:
    if sys.platform != "linux" or os.uname().machine != "x86_64":
        raise PreviewError("Linux x86-64 is required")


def ensure_private_dir(path: Path) -> None:
    path.mkdir(parents=True, exist_ok=True)
    if path.is_symlink() or not path.is_dir():
        raise PreviewError(f"not a private directory: {path}")
    os.chmod(path, 0o700)


def ensure_minimal_env_dirs(home: Path, tmpdir: Path, work: Path) -> None:
    for directory in (home, tmpdir, work):
        ensure_private_dir(directory)
    for relative in (".config", ".cache", ".local/share", ".local/state"):
        ensure_private_dir(home / relative)


# ---------------------------------------------------------------------------
# Pinned npm module retrieval and verification
# ---------------------------------------------------------------------------


def _validate_https_registry_url(url: str) -> None:
    parts = urllib.parse.urlsplit(url)
    if parts.scheme != "https" or parts.hostname != "registry.npmjs.org":
        raise PreviewError(f"unsupported module URL in lockfile: {url!r}")
    if parts.username or parts.password or parts.query or parts.fragment:
        raise PreviewError(f"URL must not carry credentials/query/fragment: {url!r}")
    if not parts.path.startswith("/"):
        raise PreviewError(f"invalid module URL path: {url!r}")


def validate_lockfile(lockfile: Path) -> list[dict]:
    try:
        data = json.loads(lockfile.read_text(encoding="utf-8"))
    except (OSError, ValueError) as exc:
        raise PreviewError(f"cannot read locked module metadata {lockfile}: {exc}") from exc
    packages = data.get("packages")
    if not isinstance(packages, dict):
        raise PreviewError(f"lockfile has no packages table: {lockfile}")
    expected = (
        (COPILOT_PACKAGE, COPILOT_VERSION),
        (LIBNODE_PACKAGE, LIBNODE_VERSION),
    )
    entries: list[dict] = []
    for name, version in expected:
        key = f"node_modules/{name}"
        entry = packages.get(key)
        if not isinstance(entry, dict):
            raise PreviewError(f"lockfile is missing {key}")
        if entry.get("version") != version:
            raise PreviewError(
                f"lockfile version mismatch for {name}: "
                f"{entry.get('version')!r} != {version!r}"
            )
        resolved = entry.get("resolved")
        integrity = entry.get("integrity")
        if not isinstance(resolved, str):
            raise PreviewError(f"lockfile has no resolved URL for {name}")
        _validate_https_registry_url(resolved)
        if not isinstance(integrity, str) or not integrity.startswith("sha512-"):
            raise PreviewError(f"lockfile has no sha512 SRI for {name}")
        try:
            digest = base64.b64decode(integrity[len("sha512-") :], validate=True)
        except (ValueError, TypeError) as exc:
            raise PreviewError(f"invalid SRI for {name}: {exc}") from exc
        if len(digest) != 64:
            raise PreviewError(f"invalid sha512 SRI length for {name}")
        entries.append(
            {
                "name": name,
                "version": version,
                "resolved": resolved,
                "integrity": integrity,
            }
        )
    return entries


def verify_tarball_sri(path: Path, integrity: str) -> None:
    if not integrity.startswith("sha512-"):
        raise PreviewError(f"unsupported SRI algorithm: {integrity!r}")
    digest = hashlib.sha512()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    actual = "sha512-" + base64.b64encode(digest.digest()).decode("ascii")
    if not hmac.compare_digest(actual, integrity):
        raise PreviewError(
            f"tarball SRI mismatch for {path.name}: expected {integrity}, got {actual}"
        )


def download_https(url: str, destination: Path) -> None:
    _validate_https_registry_url(url)
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    request = urllib.request.Request(
        url, headers={"User-Agent": "ozma-js-preview-source-fetch/1"}
    )
    try:
        with opener.open(request, timeout=120) as response:
            final = urllib.parse.urlsplit(response.geturl())
            if final.scheme != "https" or final.hostname != "registry.npmjs.org":
                raise PreviewError(f"unexpected redirect target: {response.geturl()!r}")
            length = response.headers.get("Content-Length")
            if length is not None and int(length) > MAX_TARBALL_BYTES:
                raise PreviewError(f"tarball too large for {url}")
            total = 0
            with destination.open("wb") as stream:
                while True:
                    chunk = response.read(1024 * 1024)
                    if not chunk:
                        break
                    total += len(chunk)
                    if total > MAX_TARBALL_BYTES:
                        raise PreviewError(f"tarball exceeds size limit for {url}")
                    stream.write(chunk)
    except PreviewError:
        raise
    except Exception as exc:  # urllib raises several exception classes
        raise PreviewError(f"failed to retrieve {url}: {exc}") from exc


def _npm_environment(home: Path, cache: Path, tmpdir: Path) -> dict:
    userconfig = home / ".npmrc"
    globalconfig = home / ".npmrc-global"
    userconfig.write_text("", encoding="utf-8")
    globalconfig.write_text("", encoding="utf-8")
    return {
        "HOME": str(home),
        "TMPDIR": str(tmpdir),
        "PATH": "/usr/local/bin:/usr/bin:/bin",
        "LANG": "C.UTF-8",
        "npm_config_cache": str(cache),
        "npm_config_userconfig": str(userconfig),
        "npm_config_globalconfig": str(globalconfig),
        "npm_config_update_notifier": "false",
        "npm_config_fund": "false",
        "npm_config_audit": "false",
        "npm_config_ignore_scripts": "true",
        "NO_COLOR": "1",
    }


def _verify_installed_modules(root: Path) -> None:
    entry = root / COPILOT_ENTRY_REL
    libnode = root / LIBNODE_REL
    header = libnode.parent / "include" / "node.h"
    for path, what in ((entry, "Copilot entry"), (libnode, "libnode.so.127"), (header, "node.h")):
        if not path.is_file():
            raise PreviewError(f"missing installed {what}: {path}")
    if sha256_file(entry) != COPILOT_ENTRY_SHA256:
        raise PreviewError("installed Copilot entry SHA-256 does not match ../demo.sh pin")
    if sha256_file(libnode) != LIBNODE_SHA256:
        raise PreviewError("installed libnode.so.127 SHA-256 does not match ../demo.sh pin")
    for package, expected in (
        ("@github/copilot", COPILOT_VERSION),
        ("@kungfu-tech/libnode-linux-x64", LIBNODE_VERSION),
    ):
        metadata = root / "node_modules" / package / "package.json"
        try:
            version = json.loads(metadata.read_text(encoding="utf-8")).get("version")
        except (OSError, ValueError) as exc:
            raise PreviewError(f"cannot read installed package metadata {metadata}: {exc}") from exc
        if version != expected:
            raise PreviewError(
                f"installed package version mismatch for {package}: {version!r} != {expected!r}"
            )


def _remove_own_temp(path: Optional[Path]) -> None:
    """Remove a unique temp path created by this process, never a symlink."""
    if path is None:
        return
    try:
        if path.is_symlink():
            return
        if path.is_dir():
            shutil.rmtree(path)
        elif path.exists():
            path.unlink()
    except OSError:
        pass


def _write_build_marker(out: Path) -> None:
    marker = out / BUILD_MARKER_NAME
    if marker.is_symlink():
        raise PreviewError(f"refusing symlink build marker: {marker}")
    if marker.exists():
        raise PreviewError(f"refusing to overwrite existing build marker: {marker}")
    descriptor, temporary = tempfile.mkstemp(
        prefix=".ozma-preview-marker-", dir=str(out)
    )
    temp_path = Path(temporary)
    try:
        with os.fdopen(descriptor, "w", encoding="utf-8") as stream:
            json.dump(BUILD_MARKER, stream, sort_keys=True)
            stream.write("\n")
            stream.flush()
            os.fsync(stream.fileno())
        os.chmod(temp_path, 0o600)
        if marker.is_symlink() or marker.exists():
            raise PreviewError(f"build marker appeared unexpectedly: {marker}")
        os.replace(temp_path, marker)
    finally:
        if temp_path.exists() or temp_path.is_symlink():
            try:
                temp_path.unlink()
            except OSError:
                pass


def _validate_marker(out: Path) -> bool:
    marker = out / BUILD_MARKER_NAME
    if marker.is_symlink():
        raise PreviewError(f"refusing symlink build marker: {marker}")
    if not marker.exists():
        return False
    if not marker.is_file():
        raise PreviewError(f"refusing non-file build marker: {marker}")
    try:
        data = json.loads(marker.read_text(encoding="utf-8"))
    except (OSError, ValueError) as exc:
        raise PreviewError(f"invalid build marker {marker}: {exc}") from exc
    if data != BUILD_MARKER:
        raise PreviewError(f"unrecognized build marker ownership in {out}")
    return True


def validate_build_out(
    out: Path,
    *,
    create: bool = False,
    claim_marker: bool = False,
) -> str:
    """Validate that OUT is empty or a marker-owned prior preview build.

    Returns "empty" or "owned". Refuses non-empty unrelated directories,
    unknown entries (including any pre-existing staging/backup paths), and
    symlinks anywhere in the owned layout, without modifying or deleting them.
    """
    raw = Path(out)
    if raw.is_symlink():
        raise PreviewError(f"refusing symlink output directory: {raw}")
    if not raw.exists():
        if not create:
            raise PreviewError(
                f"refusing missing output directory {raw}; create an empty directory first"
            )
        raw.mkdir(parents=True, mode=0o700, exist_ok=True)
        if raw.is_symlink() or not raw.is_dir():
            raise PreviewError(f"refusing unsafe output path: {raw}")
    elif not raw.is_dir():
        raise PreviewError(f"refusing non-directory output path: {raw}")
    out_dir = raw.resolve(strict=True)
    entries = sorted(path.name for path in out_dir.iterdir())
    if not entries:
        state = "empty"
    else:
        if not _validate_marker(out_dir):
            raise PreviewError(
                f"refusing non-empty unrelated output directory {out_dir}: "
                "output must be empty or owned by a prior preview build marker"
            )
        unknown = [name for name in entries if name not in OWNED_OUTPUT_ENTRIES]
        if unknown:
            raise PreviewError(
                f"refusing output directory {out_dir} with unowned entries: "
                + ", ".join(unknown)
            )
        for name in entries:
            path = out_dir / name
            if path.is_symlink():
                raise PreviewError(f"refusing symlink in output directory: {path}")
            if name == BUILD_MARKER_NAME:
                if not path.is_file():
                    raise PreviewError(f"refusing non-file build marker: {path}")
            elif name == "node_modules":
                if not path.is_dir():
                    raise PreviewError(f"refusing non-directory node_modules: {path}")
            elif name == "dispatch":
                if not path.is_dir():
                    raise PreviewError(f"refusing non-directory dispatch path: {path}")
                for child in sorted(path.iterdir()):
                    if child.name != "preload.cjs" or child.is_symlink() or not child.is_file():
                        raise PreviewError(
                            f"refusing unowned or symlink dispatch entry: {child}"
                        )
            else:
                if not path.is_file():
                    raise PreviewError(f"refusing non-file build artifact: {path}")
        state = "owned"
    if claim_marker and state == "empty":
        _write_build_marker(out_dir)
        state = "owned"
    return state


def prepare_build_out(out: Path) -> str:
    """Create/claim an empty output directory or validate a marker-owned one."""
    return validate_build_out(out, create=True, claim_marker=True)


def fetch_modules(
    dest: Path,
    lockfile: Path,
    workdir: Path,
    home: Path,
    cache: Path,
    downloader=download_https,
) -> dict:
    """Retrieve, verify and install pinned npm modules under dest/node_modules."""
    ensure_linux_x86_64()
    entries = validate_lockfile(lockfile)
    # Validate destination ownership before downloading or touching anything.
    state = validate_build_out(dest, create=True, claim_marker=False)
    dest = Path(dest).resolve(strict=True)
    ensure_private_dir(workdir)
    ensure_private_dir(home)
    ensure_private_dir(cache)

    download_root: Optional[Path] = None
    stage_root: Optional[Path] = None
    backup_root: Optional[Path] = None
    marker_created = False
    try:
        download_root = Path(
            tempfile.mkdtemp(prefix="ozma-js-preview-download-", dir=str(workdir))
        )
        tarballs: list[Path] = []
        for entry in entries:
            safe_name = entry["name"].replace("/", "_").replace("@", "")
            target = download_root / f"{safe_name}-{entry['version']}.tgz"
            downloader(entry["resolved"], target)
            if not target.is_file() or target.is_symlink():
                raise PreviewError(f"tarball was not written safely: {target}")
            # Mandatory SRI verification before the tarball is passed to npm.
            verify_tarball_sri(target, entry["integrity"])
            tarballs.append(target)

        npm = shutil.which("npm", path="/usr/local/bin:/usr/bin:/bin")
        if not npm:
            raise PreviewError("npm executable not found in /usr/local/bin:/usr/bin:/bin")

        # Unique private staging directory beside OUT (same filesystem), never
        # a predictable name inside OUT and never replacing an existing path.
        stage_root = Path(
            tempfile.mkdtemp(prefix=".ozma-preview-stage-", dir=str(dest.parent))
        )
        os.chmod(stage_root, 0o700)
        command = [
            npm,
            "install",
            "--prefix",
            str(stage_root),
            "--ignore-scripts",
            "--no-audit",
            "--no-fund",
            "--offline",
            "--loglevel=error",
            *[str(tarball) for tarball in tarballs],
        ]
        result = subprocess.run(
            command,
            env=_npm_environment(home, cache, workdir),
            cwd=str(workdir),
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            timeout=180,
        )
        if result.returncode != 0:
            raise PreviewError(
                "npm offline install from verified tarballs failed:\n"
                + (result.stdout or "")
                + (result.stderr or "")
            )
        staged_modules = stage_root / "node_modules"
        if staged_modules.is_symlink() or not staged_modules.is_dir():
            raise PreviewError("npm did not create a safe node_modules from verified tarballs")
        _verify_installed_modules(stage_root)

        # Re-validate immediately before placement; unknown/symlink entries
        # introduced since the first check are refused, never deleted.
        current_state = validate_build_out(dest, create=False, claim_marker=False)
        if current_state != state:
            raise PreviewError(
                f"refusing output directory whose ownership changed during install: {dest}"
            )
        if state == "empty":
            _write_build_marker(dest)
            marker_created = True
            state = "owned"

        target_modules = dest / "node_modules"
        if target_modules.is_symlink():
            raise PreviewError(f"refusing symlink node_modules target: {target_modules}")
        moved_old = False
        try:
            if target_modules.exists():
                if not target_modules.is_dir():
                    raise PreviewError(
                        f"refusing non-directory node_modules target: {target_modules}"
                    )
                backup_root = Path(
                    tempfile.mkdtemp(
                        prefix=".ozma-preview-backup-", dir=str(dest.parent)
                    )
                )
                os.chmod(backup_root, 0o700)
                old_location = backup_root / "node_modules"
                os.rename(target_modules, old_location)
                moved_old = True
            os.rename(staged_modules, target_modules)
        except Exception:
            if moved_old and backup_root is not None:
                old_location = backup_root / "node_modules"
                if old_location.exists() and not target_modules.exists():
                    os.rename(old_location, target_modules)
                moved_old = False
            if marker_created:
                marker = dest / BUILD_MARKER_NAME
                if marker.is_file() and not marker.is_symlink():
                    try:
                        marker.unlink()
                    except OSError:
                        pass
                marker_created = False
            raise
        finally:
            if backup_root is not None:
                _remove_own_temp(backup_root)
                backup_root = None
        marker_created = False

        _verify_installed_modules(dest)
        return {
            "copilot_version": COPILOT_VERSION,
            "copilot_entry_sha256": COPILOT_ENTRY_SHA256,
            "libnode_version": LIBNODE_VERSION,
            "libnode_sha256": LIBNODE_SHA256,
            "tarballs_verified": [entry["integrity"] for entry in entries],
        }
    finally:
        _remove_own_temp(stage_root)
        _remove_own_temp(download_root)


# ---------------------------------------------------------------------------
# Runtime preparation, sandbox wrapper and preview execution
# ---------------------------------------------------------------------------


def verify_build(out: Path) -> dict:
    out = out.resolve()
    if not out.is_dir():
        raise PreviewError(f"build output directory not found: {out}")

    def require(rel: Path, executable: bool = False) -> Path:
        path = out / rel
        if not path.is_file():
            raise PreviewError(f"missing build artifact: {path}")
        if executable and not os.access(path, os.X_OK):
            raise PreviewError(f"build artifact is not executable: {path}")
        return path.resolve(strict=True)

    host = require(HOST_REL, executable=True)
    runner = require(RUNNER_REL, executable=True)
    addon = require(ADDON_REL)
    preload = require(PRELOAD_REL)
    entry = require(COPILOT_ENTRY_REL)
    libnode = require(LIBNODE_REL)
    header = libnode.parent / "include" / "node.h"
    if not header.is_file():
        raise PreviewError(f"missing Node headers for libnode: {header}")
    if sha256_file(entry) != COPILOT_ENTRY_SHA256:
        raise PreviewError("Copilot entry does not match pinned SHA-256")
    if sha256_file(libnode) != LIBNODE_SHA256:
        raise PreviewError("libnode.so.127 does not match pinned SHA-256")
    for package, expected in (
        ("@github/copilot", COPILOT_VERSION),
        ("@kungfu-tech/libnode-linux-x64", LIBNODE_VERSION),
    ):
        metadata = out / "node_modules" / package / "package.json"
        try:
            version = json.loads(metadata.read_text(encoding="utf-8")).get("version")
        except (OSError, ValueError) as exc:
            raise PreviewError(f"cannot read module metadata {metadata}: {exc}") from exc
        if version != expected:
            raise PreviewError(
                f"module version mismatch for {package}: {version!r} != {expected!r}"
            )
    return {
        "out": str(out),
        "host": str(host),
        "runner": str(runner),
        "addon": str(addon),
        "preload": str(preload),
        "entry": str(entry),
        "libnode": str(libnode),
    }


def runtime_environment(home: Path, work: Path, tmpdir: Path) -> dict:
    ensure_minimal_env_dirs(home, tmpdir, work)
    home = home.resolve()
    tmpdir = tmpdir.resolve()
    return {
        "HOME": str(home),
        "TMPDIR": str(tmpdir),
        "PATH": "/usr/bin:/bin",
        "TERM": "xterm-256color",
        "LANG": "C.UTF-8",
        "XDG_CONFIG_HOME": str(home / ".config"),
        "XDG_CACHE_HOME": str(home / ".cache"),
        "XDG_DATA_HOME": str(home / ".local/share"),
        "XDG_STATE_HOME": str(home / ".local/state"),
        "COPILOT_AUTO_UPDATE": "false",
        "COPILOT_OFFLINE": "true",
        "HTTP_PROXY": "http://127.0.0.1:1",
        "HTTPS_PROXY": "http://127.0.0.1:1",
        "NO_PROXY": "",
    }


def build_ozma_argv(
    paths: dict,
    mode: str,
    disable: bool,
    stats: bool,
    low_memory: bool = False,
) -> list[str]:
    if mode not in ("interactive", "version", "help"):
        raise PreviewError(f"unsupported preview mode: {mode!r}")
    argv = [
        paths["runner"],
        "--host",
        paths["host"],
        "--preload",
        paths["preload"],
        "--addon",
        paths["addon"],
    ]
    if stats:
        argv.append("--stats")
    if disable:
        argv.append("--disable")
    if low_memory:
        argv.append("--low-memory")
    argv.append(paths["entry"])
    if mode == "version":
        argv.append("--version")
    elif mode == "help":
        argv.append("--help")
    return argv


def _sandbox_wrapper_argv(command: list[str], ctty: bool) -> list[str]:
    prefix = [
        sys.executable,
        "-B",
        str(Path(__file__).resolve()),
        "sandbox-exec",
    ]
    if ctty:
        prefix.append("--ctty")
    prefix.append("--")
    return prefix + command


def _kill_process_group(proc: subprocess.Popen) -> None:
    if proc.poll() is not None:
        return
    try:
        os.killpg(proc.pid, signal.SIGKILL)
    except (ProcessLookupError, PermissionError):
        try:
            proc.kill()
        except ProcessLookupError:
            pass
    try:
        proc.wait(timeout=5)
    except subprocess.TimeoutExpired:
        pass


def _write_all(fd: int, data: bytes) -> None:
    if not data:
        return
    view = memoryview(data)
    while view:
        try:
            written = os.write(fd, view)
        except OSError:
            return
        view = view[written:]


def _normalize_exit(code: int) -> int:
    if code < 0:
        return 128 + (-code)
    return code


def _run_noninteractive(paths: dict, cli_argv: list[str], env: dict, work: Path, timeout: float) -> int:
    wrapped = _sandbox_wrapper_argv(cli_argv, ctty=False)
    try:
        proc = subprocess.Popen(
            wrapped,
            env=env,
            cwd=str(work),
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            start_new_session=True,
            close_fds=True,
        )
    except OSError as exc:
        print(f"ozma preview: failed to start sandboxed runner: {exc}", file=sys.stderr)
        return 125
    try:
        stdout, stderr = proc.communicate(timeout=timeout)
    except subprocess.TimeoutExpired:
        _kill_process_group(proc)
        stdout, stderr = proc.communicate()
        _write_all(sys.stdout.fileno(), stdout)
        _write_all(sys.stderr.fileno(), stderr)
        print(f"ozma preview: timed out after {timeout:g}s", file=sys.stderr)
        return 124
    _write_all(sys.stdout.fileno(), stdout)
    _write_all(sys.stderr.fileno(), stderr)
    return _normalize_exit(proc.returncode)


def _set_pty_size(fd: int, rows: int, cols: int) -> None:
    fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))


def _run_interactive(paths: dict, cli_argv: list[str], env: dict, work: Path, timeout: float) -> int:
    prompt = b"Confirm with number keys"
    try:
        master, slave = pty.openpty()
    except OSError as exc:
        print(
            "ozma preview: interactive mode requires a PTY; "
            f"PTY allocation failed ({exc}). Use --version or --help instead.",
            file=sys.stderr,
        )
        return 2

    try:
        _set_pty_size(slave, 40, 120)
    except OSError as exc:
        os.close(master)
        os.close(slave)
        print(f"ozma preview: cannot configure PTY size: {exc}", file=sys.stderr)
        return 2

    wrapped = _sandbox_wrapper_argv(cli_argv, ctty=True)
    try:
        proc = subprocess.Popen(
            wrapped,
            env=env,
            cwd=str(work),
            stdin=slave,
            stdout=slave,
            stderr=subprocess.PIPE,
            start_new_session=True,
            close_fds=True,
        )
    except OSError as exc:
        os.close(master)
        os.close(slave)
        print(f"ozma preview: failed to start interactive runner: {exc}", file=sys.stderr)
        return 125
    finally:
        try:
            os.close(slave)
        except OSError:
            pass

    stdout_fd = sys.stdout.fileno()
    stderr_fd = sys.stderr.fileno()
    os.set_blocking(master, False)
    err_fd = proc.stderr.fileno() if proc.stderr is not None else None
    if err_fd is not None:
        os.set_blocking(err_fd, False)
    open_fds = {master}
    if err_fd is not None:
        open_fds.add(err_fd)

    transcript = bytearray()
    phase = bytearray()
    prompt_seen = False
    resized = False
    redraw_seen = False
    interrupts_sent = 0
    interrupts_to_exit: Optional[int] = None
    state = "wait_prompt"
    phase_deadline = time.monotonic() + min(timeout, 30.0)
    overall_deadline = time.monotonic() + timeout
    failure: Optional[str] = None

    def drain_available() -> None:
        nonlocal transcript, phase, prompt_seen, redraw_seen, state, phase_deadline
        while open_fds:
            ready, _, _ = select.select(list(open_fds), [], [], 0)
            if not ready:
                break
            for fd in ready:
                try:
                    chunk = os.read(fd, 65536)
                except BlockingIOError:
                    continue
                except OSError:
                    chunk = b""
                if not chunk:
                    open_fds.discard(fd)
                    continue
                if fd == master:
                    _write_all(stdout_fd, chunk)
                    transcript.extend(chunk)
                    if len(transcript) > 2 * 1024 * 1024:
                        del transcript[: len(transcript) - 2 * 1024 * 1024]
                    phase.extend(chunk)
                    if len(phase) > 1024 * 1024:
                        del phase[: len(phase) - 1024 * 1024]
                else:
                    _write_all(stderr_fd, chunk)

    try:
        while True:
            now = time.monotonic()
            if proc.poll() is not None:
                drain_available()
                if interrupts_sent and interrupts_to_exit is None:
                    interrupts_to_exit = interrupts_sent
                break
            if now >= overall_deadline:
                failure = f"timed out after {timeout:g}s"
                break

            drain_available()

            if state == "wait_prompt":
                if prompt in transcript:
                    prompt_seen = True
                    phase.clear()
                    try:
                        # TIOCSWINSZ on the master updates the terminal size
                        # and delivers SIGWINCH to the foreground group.
                        _set_pty_size(master, 32, 100)
                        resized = True
                    except OSError as exc:
                        failure = f"PTY resize failed: {exc}"
                        break
                    state = "wait_redraw"
                    phase_deadline = time.monotonic() + 5.0
            elif state == "wait_redraw":
                if prompt in phase:
                    redraw_seen = True
                    _write_all(master, b"\x03")
                    interrupts_sent = 1
                    state = "wait_exit"
                    phase_deadline = time.monotonic() + 1.0
                elif time.monotonic() >= phase_deadline:
                    # Proceed to interrupts even without a redraw observation,
                    # but record the missing redraw as a failure below.
                    _write_all(master, b"\x03")
                    interrupts_sent = 1
                    state = "wait_exit"
                    phase_deadline = time.monotonic() + 1.0
            elif state == "wait_exit":
                if proc.poll() is not None:
                    interrupts_to_exit = interrupts_sent
                    drain_available()
                    break
                if time.monotonic() >= phase_deadline:
                    if interrupts_sent == 0:
                        failure = "prompt was not observed"
                        break
                    if interrupts_sent == 1:
                        _write_all(master, b"\x03")
                        interrupts_sent = 2
                        phase_deadline = time.monotonic() + 5.0
                    else:
                        failure = "process did not exit after two Ctrl+C interrupts"
                        break

            if proc.poll() is not None:
                drain_available()
                if interrupts_sent:
                    interrupts_to_exit = interrupts_sent
                break
            if state == "wait_prompt" and time.monotonic() >= phase_deadline:
                failure = "confirmation prompt was not observed in interactive preview"
                break

            # Main loop is polled at ~20 Hz; select happens in drain_available.
            time.sleep(0.02)

        if proc.poll() is None:
            _kill_process_group(proc)
            failure = failure or "process did not exit cleanly"
        # Final short drain to catch stats/exit output.
        drain_end = time.monotonic() + 0.2
        while open_fds and time.monotonic() < drain_end:
            drain_available()
            if not open_fds:
                break
            time.sleep(0.02)
        drain_available()
    finally:
        if proc.poll() is None:
            _kill_process_group(proc)
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            pass
        for fd in list(open_fds):
            try:
                if fd != err_fd:
                    os.close(fd)
                else:
                    if proc.stderr is not None:
                        proc.stderr.close()
            except OSError:
                pass
        try:
            os.close(master)
        except OSError:
            pass
        if proc.stderr is not None:
            try:
                proc.stderr.close()
            except OSError:
                pass

    exit_status = proc.returncode
    if not prompt_seen and failure is None:
        failure = "confirmation prompt was not observed"
    if resized and not redraw_seen and failure is None:
        failure = "prompt did not redraw after PTY resize"
    if failure is None and not resized:
        failure = "PTY was not resized"
    if failure is None and interrupts_to_exit is None:
        failure = "no interrupt exit was observed"

    summary = {
        "confirmation": prompt_seen,
        "resized": resized,
        "redraw": redraw_seen,
        "interrupts_to_exit": interrupts_to_exit,
        "exit_status": exit_status,
        "failure": failure,
    }
    print("ozma preview PTY: " + json.dumps(summary), file=sys.stderr)
    if failure is not None:
        return 1
    if exit_status != 0:
        return _normalize_exit(exit_status)
    if interrupts_to_exit not in (1, 2):
        return 1
    return 0


def run_preview(
    out: Path,
    mode: str,
    disable: bool,
    stats: bool,
    home: Path,
    work: Path,
    tmpdir: Path,
    timeout: Optional[float] = None,
    low_memory: bool = False,
) -> int:
    ensure_linux_x86_64()
    if mode not in ("interactive", "version", "help"):
        raise PreviewError(f"unsupported preview mode: {mode!r}")
    paths = verify_build(out)
    env = runtime_environment(home, work, tmpdir)
    cli_argv = build_ozma_argv(paths, mode, disable, stats, low_memory)
    if mode == "interactive":
        return _run_interactive(paths, cli_argv, env, work, timeout or 45.0)
    return _run_noninteractive(paths, cli_argv, env, work, timeout or 60.0)


def sandbox_exec(argv: list[str], ctty: bool) -> int:
    """Install the no-network sandbox, then exec argv without an intermediary."""
    if not argv:
        print("ozma preview sandbox-exec: missing command", file=sys.stderr)
        return 2
    if ctty:
        try:
            fcntl.ioctl(0, termios.TIOCSCTTY, 0)
        except OSError as exc:
            print(f"ozma preview sandbox-exec: cannot acquire controlling PTY: {exc}", file=sys.stderr)
            return 125
    try:
        import preview_sandbox

        preview_sandbox.install_no_network()
    except Exception as exc:  # fail closed on any sandbox setup failure
        print(
            f"ozma preview sandbox-exec: refusing to execute without no-network sandbox: {exc}",
            file=sys.stderr,
        )
        return 125
    try:
        os.execve(argv[0], argv, os.environ)
    except OSError as exc:
        print(f"ozma preview sandbox-exec: cannot exec {argv[0]}: {exc}", file=sys.stderr)
        return 127


# ---------------------------------------------------------------------------
# Source-only release tarball builder
# ---------------------------------------------------------------------------


def _is_source_file(path: Path, logical: Optional[Path] = None) -> bool:
    check_path = logical if logical is not None else path
    name = check_path.name
    if name.startswith("."):
        return False
    if any(part in FORBIDDEN_PARTS or part.startswith(".") for part in check_path.parts):
        return False
    if path.is_symlink() or not path.is_file():
        return False
    suffix = check_path.suffix
    if suffix in FORBIDDEN_SUFFIXES:
        return False
    if name not in ALLOWED_BASENAMES and suffix not in ALLOWED_SUFFIXES:
        return False
    try:
        size = path.stat().st_size
    except OSError:
        return False
    if size > MAX_SOURCE_FILE_BYTES:
        return False
    try:
        head = path.read_bytes()[:4096]
    except OSError:
        return False
    if b"\x00" in head:
        return False
    if any(head.startswith(magic) for magic in BINARY_MAGICS):
        return False
    return True


def collect_source_files(js_runner_root: Path, project_root: Path) -> list[tuple[str, bytes]]:
    js_runner_root = js_runner_root.resolve()
    project_root = project_root.resolve()
    files: list[tuple[str, bytes]] = []

    for license_name in ("COPYING", "LICENSE.txt"):
        license_path = project_root / license_name
        if not license_path.is_file():
            raise PreviewError(f"project license missing: {license_path}")
        data = license_path.read_bytes()
        if not data:
            raise PreviewError(f"project license is empty: {license_path}")
        files.append((f"{TAR_PREFIX}/{license_name}", data))

    for component in PACKAGE_COMPONENTS:
        component_root = js_runner_root / component
        if not component_root.is_dir():
            raise PreviewError(f"source component directory missing: {component_root}")
        component_files = 0
        for dirpath, dirnames, filenames in os.walk(component_root, followlinks=False):
            dirnames[:] = sorted(
                name
                for name in dirnames
                if not name.startswith(".")
                and name not in FORBIDDEN_PARTS
                and not (Path(dirpath) / name).is_symlink()
            )
            for filename in sorted(filenames):
                path = Path(dirpath) / filename
                rel = path.relative_to(component_root)
                logical = Path(component) / rel
                if not _is_source_file(path, logical):
                    continue
                data = path.read_bytes()
                if len(data) > MAX_SOURCE_FILE_BYTES:
                    continue
                files.append((f"{TAR_PREFIX}/{logical.as_posix()}", data))
                component_files += 1
        if component_files == 0:
            raise PreviewError(f"no allowlisted source files found for {component}")
        if component == "selection" and not any(
            name.endswith(".rs") for name, _ in files if name.startswith(f"{TAR_PREFIX}/selection/")
        ):
            raise PreviewError("selection component has no Rust source files")
        if component == "dispatch" and not any(
            PurePosixPath(name).name == "preload.cjs" for name, _ in files
        ):
            raise PreviewError("dispatch component has no preload.cjs source file")

    names = {name for name, _ in files}
    missing = [name for name in REQUIRED_PACKAGE_FILES if f"{TAR_PREFIX}/{name}" not in names]
    if missing:
        raise PreviewError("required source files missing from package: " + ", ".join(missing))
    files.sort(key=lambda item: item[0])
    return files


def _write_archive(files: list[tuple[str, bytes]], destination: Path) -> None:
    destination = destination.absolute()
    if destination.is_symlink():
        raise PreviewError('archive destination cannot be a symlink')
    destination.parent.mkdir(parents=True, exist_ok=True)
    fd, temp_name = tempfile.mkstemp(dir=destination.parent, prefix='.ozma-archive-')
    temp_path = Path(temp_name)
    try:
        with os.fdopen(fd, "wb") as raw:
            with gzip.GzipFile(filename="", mode="wb", fileobj=raw, mtime=0) as gz:
                with tarfile.open(fileobj=gz, mode="w", format=tarfile.PAX_FORMAT) as archive:
                    for name, data in files:
                        info = tarfile.TarInfo(name=name)
                        info.size = len(data)
                        info.mtime = 0
                        info.mode = 0o755 if name.endswith(".sh") else 0o644
                        info.uid = 0
                        info.gid = 0
                        info.uname = ""
                        info.gname = ""
                        archive.addfile(info, io.BytesIO(data))
        os.replace(temp_path, destination)
    finally:
        if temp_path.exists():
            temp_path.unlink()


def _safe_archive_name(name: str) -> PurePosixPath:
    if not name or "\\" in name or "\x00" in name:
        raise PreviewError(f"unsafe archive member name: {name!r}")
    path = PurePosixPath(name)
    if path.is_absolute() or any(part in ("", ".", "..") for part in name.split("/")):
        raise PreviewError(f"archive path is not relative/safe: {name!r}")
    if name.startswith("/"):
        raise PreviewError(f"archive path is absolute: {name!r}")
    if path.parts[0] != TAR_PREFIX:
        raise PreviewError(f"archive member outside {TAR_PREFIX}/: {name!r}")
    for part in path.parts[1:]:
        if part in FORBIDDEN_PARTS or part.startswith("."):
            raise PreviewError(f"forbidden path component in archive: {name!r}")
        if PurePosixPath(part).suffix in FORBIDDEN_SUFFIXES:
            raise PreviewError(f"forbidden binary/artifact suffix in archive: {name!r}")
    return path


def verify_archive(archive_path: Path) -> dict:
    archive_path = archive_path.resolve()
    members: list[str] = []
    total = 0
    with tarfile.open(archive_path, mode="r:gz") as archive:
        for member in archive.getmembers():
            if not member.isfile():
                raise PreviewError(f"archive member is not a regular file: {member.name!r}")
            _safe_archive_name(member.name)
            data = archive.extractfile(member)
            if data is None:
                raise PreviewError(f"cannot read archive member: {member.name!r}")
            payload = data.read()
            if len(payload) != member.size:
                raise PreviewError(f"archive member size mismatch: {member.name!r}")
            if member.size > MAX_SOURCE_FILE_BYTES:
                raise PreviewError(f"archive member too large: {member.name!r}")
            if b"\x00" in payload[:4096] or any(
                payload.startswith(magic) for magic in BINARY_MAGICS
            ):
                raise PreviewError(f"binary content in source archive: {member.name!r}")
            total += len(payload)
            members.append(member.name)
    names = set(members)
    missing = [name for name in REQUIRED_PACKAGE_FILES if f"{TAR_PREFIX}/{name}" not in names]
    if missing:
        raise PreviewError("archive is missing required files: " + ", ".join(missing))
    if len(members) != len(names):
        raise PreviewError("archive contains duplicate member names")
    return {"files": len(members), "bytes": total, "sha256": sha256_file(archive_path)}


def build_release_tarball(
    js_runner_root: Path,
    project_root: Path,
    destination: Path,
) -> dict:
    files = collect_source_files(js_runner_root, project_root)
    _write_archive(files, destination)
    result = verify_archive(destination)
    result["path"] = str(destination.resolve())
    result["members"] = [name for name, _ in files]
    return result


# ---------------------------------------------------------------------------
# CLI
# ---------------------------------------------------------------------------


def cmd_fetch_modules(args: argparse.Namespace) -> int:
    workdir = args.workdir or Path(os.environ.get("TMPDIR", "/tmp"))
    cache = args.cache or (args.home / ".npm-cache")
    info = fetch_modules(
        dest=args.dest,
        lockfile=args.lockfile,
        workdir=workdir,
        home=args.home,
        cache=cache,
    )
    print(json.dumps(info, indent=2))
    return 0


def cmd_verify_build(args: argparse.Namespace) -> int:
    print(json.dumps(verify_build(args.out), indent=2))
    return 0


def cmd_prepare_build_out(args: argparse.Namespace) -> int:
    print(json.dumps({"out": str(args.out), "state": prepare_build_out(args.out)}))
    return 0


def cmd_run(args: argparse.Namespace) -> int:
    mode = args.mode
    return run_preview(
        out=args.out,
        mode=mode,
        disable=args.disable,
        stats=not args.no_stats,
        home=args.home,
        work=args.work,
        tmpdir=args.tmpdir,
        timeout=args.timeout,
        low_memory=args.low_memory,
    )


def cmd_sandbox_exec(args: argparse.Namespace) -> int:
    command = list(args.command)
    if command and command[0] == "--":
        command = command[1:]
    return sandbox_exec(command, ctty=args.ctty)


def cmd_package(args: argparse.Namespace) -> int:
    js_runner_root = args.js_runner_root or JS_RUNNER_ROOT
    project_root = args.project_root or default_project_root(js_runner_root)
    result = build_release_tarball(js_runner_root, project_root, args.out)
    print(
        f"wrote {result['path']} "
        f"({result['files']} files, {result['bytes']} bytes, sha256 {result['sha256']})"
    )
    return 0


def cmd_verify_archive(args: argparse.Namespace) -> int:
    result = verify_archive(args.archive)
    result["path"] = str(args.archive.resolve())
    print(json.dumps(result, indent=2))
    return 0


def default_project_root(js_runner_root: Path) -> Path:
    # js_runner_root is <project>/ozma/scripts/intent_pilot/js_runner.
    return js_runner_root.resolve().parents[2]


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="subcommand", required=True)

    fetch = sub.add_parser("fetch-modules")
    fetch.add_argument("--dest", type=Path, required=True)
    fetch.add_argument("--lockfile", type=Path, default=DEFAULT_LOCKFILE)
    fetch.add_argument("--workdir", type=Path)
    fetch.add_argument("--home", type=Path, required=True)
    fetch.add_argument("--cache", type=Path)
    fetch.set_defaults(func=cmd_fetch_modules)

    verify = sub.add_parser("verify-build")
    verify.add_argument("--out", type=Path, required=True)
    verify.set_defaults(func=cmd_verify_build)

    prepare = sub.add_parser("prepare-build-out")
    prepare.add_argument("--out", type=Path, required=True)
    prepare.set_defaults(func=cmd_prepare_build_out)

    run = sub.add_parser("run")
    run.add_argument("--out", type=Path, required=True)
    run.add_argument("--mode", choices=("interactive", "version", "help"), required=True)
    run.add_argument("--disable", action="store_true")
    run.add_argument("--low-memory", action="store_true")
    run.add_argument("--no-stats", action="store_true")
    run.add_argument("--home", type=Path, required=True)
    run.add_argument("--work", type=Path, required=True)
    run.add_argument("--tmpdir", type=Path, required=True)
    run.add_argument("--timeout", type=float)
    run.set_defaults(func=cmd_run)

    sandbox = sub.add_parser("sandbox-exec")
    sandbox.add_argument("--ctty", action="store_true")
    sandbox.add_argument("command", nargs=argparse.REMAINDER)
    sandbox.set_defaults(func=cmd_sandbox_exec)

    package = sub.add_parser("package")
    package.add_argument("--out", type=Path, required=True)
    package.add_argument("--js-runner-root", type=Path)
    package.add_argument("--project-root", type=Path)
    package.set_defaults(func=cmd_package)

    verify_tar = sub.add_parser("verify-archive")
    verify_tar.add_argument("--archive", type=Path, required=True)
    verify_tar.set_defaults(func=cmd_verify_archive)
    return parser


def main(argv: Optional[list[str]] = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    try:
        return args.func(args)
    except PreviewError as exc:
        print(f"ozma preview: {exc}", file=sys.stderr)
        return 1
    except KeyboardInterrupt:
        return 130


if __name__ == "__main__":
    raise SystemExit(main())
