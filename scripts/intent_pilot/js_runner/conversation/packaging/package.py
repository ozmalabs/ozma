#!/usr/bin/env python3
"""Build a deterministic, source-only archive for the JS conversation pilot.

The source tree is resolved relative to this script:

    <ozma>/scripts/intent_pilot/js_runner/conversation/packaging/package.py

Only an explicit source allowlist is packaged. Binaries, dependencies,
generated outputs, result/user-data directories, symlinks, real Copilot
material and oversized files are excluded. The destination is never
overwritten.
"""

from __future__ import annotations

import argparse
import errno
import gzip
import hashlib
import io
import os
import shutil
import stat
import sys
import tarfile
import tempfile
from pathlib import Path, PurePosixPath
from typing import Optional

TAR_PREFIX = "ozma-js-conversation"
MAX_SOURCE_FILE_BYTES = 1024 * 1024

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
    "coverage",
    "output",
    "outputs",
    "logs",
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
    ".bz2",
    ".xz",
    ".tar",
    ".zip",
    ".7z",
    ".deb",
    ".rpm",
    ".whl",
    ".class",
    ".jar",
    ".log",
    ".db",
    ".sqlite",
    ".sqlite3",
    ".bak",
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

# Directories copied recursively with the source allowlist.
WALKED_COMPONENTS = (
    "host",
    "dispatch",
    "conversation/demo",
    "conversation/profile",
)

# Exact files copied in addition to the walked components.
REQUIRED_EXACT_FILES = (
    "preview/package-lock.json",
    "session/newer/probe.py",
    "conversation/engine24/portable.sh",
    "conversation/acceptance.json",
    "conversation/attribution/observer.cjs",
)

REQUIRED_ARCHIVE_FILES = (
    "COPYING",
    "LICENSE.txt",
    "host/Cargo.toml",
    "host/build.rs",
    "host/src/main.rs",
    "dispatch/Cargo.toml",
    "dispatch/preload.cjs",
    "dispatch/src/lib.rs",
    "preview/package-lock.json",
    "session/newer/probe.py",
    "conversation/engine24/portable.sh",
    "conversation/acceptance.json",
    "conversation/attribution/observer.cjs",
)


class PackageError(RuntimeError):
    pass


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def _logical_allowed(logical: PurePosixPath) -> bool:
    if not logical.parts:
        return False
    for part in logical.parts:
        if not part or part in (".", "..") or part.startswith("."):
            return False
        if part in FORBIDDEN_PARTS:
            return False
    name = logical.name
    suffix = PurePosixPath(name).suffix.lower()
    if suffix in FORBIDDEN_SUFFIXES:
        return False
    if name in ALLOWED_BASENAMES:
        return True
    if name.startswith("Cargo.") and len(name) > len("Cargo."):
        return True
    return suffix in ALLOWED_SUFFIXES


def _text_payload(data: bytes) -> bool:
    if b"\x00" in data:
        return False
    if any(data.startswith(magic) for magic in BINARY_MAGICS):
        return False
    try:
        data.decode("utf-8")
    except UnicodeDecodeError:
        return False
    return True


def _read_if_source(path: Path, logical: PurePosixPath) -> Optional[bytes]:
    if path.is_symlink() or not _logical_allowed(logical):
        return None
    try:
        info = path.stat(follow_symlinks=False)
    except OSError:
        return None
    if not stat.S_ISREG(info.st_mode):
        return None
    if info.st_size > MAX_SOURCE_FILE_BYTES:
        return None
    try:
        data = path.read_bytes()
    except OSError:
        return None
    if len(data) > MAX_SOURCE_FILE_BYTES:
        return None
    if not _text_payload(data):
        return None
    return data


def _read_required_text(path: Path, label: str) -> bytes:
    if path.is_symlink():
        raise PackageError(f"required source is a symlink: {label}")
    if not path.is_file():
        raise PackageError(f"required source file missing: {label}")
    try:
        info = path.stat(follow_symlinks=False)
    except OSError as exc:
        raise PackageError(f"cannot stat required source {label}: {exc}") from exc
    if not stat.S_ISREG(info.st_mode):
        raise PackageError(f"required source is not a regular file: {label}")
    if info.st_size > MAX_SOURCE_FILE_BYTES:
        raise PackageError(f"required source exceeds 1 MiB: {label}")
    try:
        data = path.read_bytes()
    except OSError as exc:
        raise PackageError(f"cannot read required source {label}: {exc}") from exc
    if len(data) > MAX_SOURCE_FILE_BYTES:
        raise PackageError(f"required source exceeds 1 MiB: {label}")
    if not _text_payload(data):
        raise PackageError(f"required source is binary or not UTF-8 text: {label}")
    return data


def _skip_directory(path: Path, name: str) -> bool:
    if name.startswith("."):
        return True
    if name in FORBIDDEN_PARTS:
        return True
    return path.is_symlink()


def _walk_component(
    js_runner_root: Path,
    component: str,
    files: list[tuple[str, bytes]],
) -> int:
    component_root = js_runner_root / component
    if component_root.is_symlink():
        raise PackageError(f"source component is a symlink: {component}")
    if not component_root.is_dir():
        raise PackageError(f"source component directory missing: {component}")
    count = 0
    for dirpath, dirnames, filenames in os.walk(
        component_root, topdown=True, followlinks=False
    ):
        current = Path(dirpath)
        dirnames[:] = sorted(
            name
            for name in dirnames
            if not _skip_directory(current / name, name)
        )
        for filename in sorted(filenames):
            path = current / filename
            rel = path.relative_to(component_root)
            logical = PurePosixPath(component) / PurePosixPath(rel.as_posix())
            data = _read_if_source(path, logical)
            if data is None:
                continue
            files.append((f"{TAR_PREFIX}/{logical.as_posix()}", data))
            count += 1
    if count == 0:
        raise PackageError(f"no allowlisted source files found for {component}")
    return count


def collect_source_files(
    js_runner_root: Path, project_root: Path
) -> list[tuple[str, bytes]]:
    js_runner_root = js_runner_root.resolve()
    project_root = project_root.resolve()
    files: list[tuple[str, bytes]] = []

    for license_source in ("COPYING", "LICENSE.txt"):
        license_data = _read_required_text(
            project_root / license_source, f"ozma/{license_source}"
        )
        if not license_data:
            raise PackageError(f"required source is empty: ozma/{license_source}")
        files.append((f"{TAR_PREFIX}/{license_source}", license_data))

    for component in WALKED_COMPONENTS:
        _walk_component(js_runner_root, component, files)

    for relative in REQUIRED_EXACT_FILES:
        logical = PurePosixPath(relative)
        if not _logical_allowed(logical):
            raise PackageError(f"required source is excluded by policy: {relative}")
        data = _read_required_text(js_runner_root / relative, relative)
        files.append((f"{TAR_PREFIX}/{relative}", data))

    # The README is optional, but when available it is also exposed at the
    # archive root for readers unpacking the source bundle.
    readme_path = js_runner_root / "conversation" / "README.md"
    conversation_root = js_runner_root / "conversation"
    if not conversation_root.is_symlink() and os.path.lexists(readme_path):
        readme = _read_if_source(readme_path, PurePosixPath("conversation/README.md"))
        if readme is not None:
            files.append((f"{TAR_PREFIX}/conversation/README.md", readme))
            files.append((f"{TAR_PREFIX}/README.md", readme))

    files.sort(key=lambda item: item[0])
    names = [name for name, _ in files]
    if len(names) != len(set(names)):
        raise PackageError("collected duplicate archive member names")

    missing = [
        name
        for name in REQUIRED_ARCHIVE_FILES
        if f"{TAR_PREFIX}/{name}" not in names
    ]
    if missing:
        raise PackageError(
            "required source files missing from package: " + ", ".join(missing)
        )
    for component in WALKED_COMPONENTS:
        prefix = f"{TAR_PREFIX}/{component}/"
        if not any(name.startswith(prefix) for name in names):
            raise PackageError(f"no source files collected for {component}")
    return files


def _write_archive(files: list[tuple[str, bytes]], destination: Path) -> None:
    with destination.open("wb") as raw:
        with gzip.GzipFile(
            filename="", mode="wb", fileobj=raw, mtime=0, compresslevel=9
        ) as gz:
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
                    info.type = tarfile.REGTYPE
                    archive.addfile(info, io.BytesIO(data))


def _safe_archive_member(rel: str) -> PurePosixPath:
    if (
        not rel
        or "\\" in rel
        or "\x00" in rel
        or rel.startswith("/")
        or any(part in ("", ".", "..") for part in rel.split("/"))
    ):
        raise PackageError(f"unsafe archive member name: {rel!r}")
    path = PurePosixPath(rel)
    if path.is_absolute():
        raise PackageError(f"unsafe archive member name: {rel!r}")
    if rel in ("COPYING", "LICENSE.txt", "README.md", "conversation/README.md"):
        return path
    if rel in REQUIRED_EXACT_FILES:
        return path
    for component in WALKED_COMPONENTS:
        prefix = f"{component}/"
        if rel.startswith(prefix) and len(rel) > len(prefix):
            if _logical_allowed(path):
                return path
            raise PackageError(f"forbidden archive member: {rel!r}")
    raise PackageError(f"archive member outside allowed source scope: {rel!r}")


def verify_archive(archive_path: Path) -> dict:
    archive_path = archive_path.resolve()
    names: list[str] = []
    total = 0
    with tarfile.open(archive_path, mode="r:gz") as archive:
        for member in archive.getmembers():
            if not member.isfile():
                raise PackageError(f"archive member is not a regular file: {member.name!r}")
            if not member.name.startswith(f"{TAR_PREFIX}/"):
                raise PackageError(
                    f"archive member outside {TAR_PREFIX}/: {member.name!r}"
                )
            rel = member.name[len(TAR_PREFIX) + 1 :]
            _safe_archive_member(rel)
            if member.size > MAX_SOURCE_FILE_BYTES:
                raise PackageError(f"archive member exceeds 1 MiB: {member.name!r}")
            extracted = archive.extractfile(member)
            if extracted is None:
                raise PackageError(f"cannot read archive member: {member.name!r}")
            payload = extracted.read()
            if len(payload) != member.size:
                raise PackageError(f"archive member size mismatch: {member.name!r}")
            if not _text_payload(payload):
                raise PackageError(f"binary content in source archive: {member.name!r}")
            total += len(payload)
            names.append(member.name)
    if len(names) != len(set(names)):
        raise PackageError("archive contains duplicate member names")
    if names != sorted(names):
        raise PackageError("archive members are not sorted")
    missing = [
        name
        for name in REQUIRED_ARCHIVE_FILES
        if f"{TAR_PREFIX}/{name}" not in names
    ]
    if missing:
        raise PackageError(
            "archive is missing required files: " + ", ".join(missing)
        )
    for component in WALKED_COMPONENTS:
        prefix = f"{TAR_PREFIX}/{component}/"
        if not any(name.startswith(prefix) for name in names):
            raise PackageError(f"archive is missing source files for {component}")
    return {"files": len(names), "bytes": total, "sha256": sha256_file(archive_path)}


def _publish_copy_exclusive(source: Path, destination: Path) -> None:
    try:
        fd = os.open(
            destination,
            os.O_WRONLY | os.O_CREAT | os.O_EXCL,
            0o644,
        )
    except FileExistsError as exc:
        raise PackageError(
            f"refusing to overwrite existing output: {destination}"
        ) from exc
    try:
        with os.fdopen(fd, "wb") as out, source.open("rb") as inp:
            shutil.copyfileobj(inp, out)
        os.chmod(destination, 0o644)
    except BaseException:
        try:
            destination.unlink()
        except OSError:
            pass
        raise


def _publish_exclusive(tmp_path: Path, destination: Path) -> None:
    try:
        os.link(tmp_path, destination)
    except FileExistsError as exc:
        raise PackageError(
            f"refusing to overwrite existing output: {destination}"
        ) from exc
    except OSError as exc:
        if exc.errno in (
            errno.EPERM,
            errno.EOPNOTSUPP,
            errno.EXDEV,
            errno.EMLINK,
            errno.ENOSYS,
        ):
            _publish_copy_exclusive(tmp_path, destination)
            return
        raise


def build_source_archive(
    js_runner_root: Path, project_root: Path, destination: Path
) -> dict:
    destination = Path(destination).expanduser()
    dest_abs = destination.absolute()
    if os.path.lexists(dest_abs):
        raise PackageError(f"refusing to overwrite existing output: {dest_abs}")

    files = collect_source_files(js_runner_root, project_root)

    try:
        dest_abs.parent.mkdir(parents=True, exist_ok=True)
    except OSError as exc:
        raise PackageError(f"cannot create output directory: {exc}") from exc
    if os.path.lexists(dest_abs):
        raise PackageError(f"refusing to overwrite existing output: {dest_abs}")

    fd, temp_name = tempfile.mkstemp(
        dir=dest_abs.parent, prefix=".ozma-conversation-archive-", suffix=".tmp"
    )
    temp_path = Path(temp_name)
    try:
        with os.fdopen(fd, "wb") as handle:
            handle.close()
        os.chmod(temp_path, 0o600)
        _write_archive(files, temp_path)
        result = verify_archive(temp_path)
        os.chmod(temp_path, 0o644)
        _publish_exclusive(temp_path, dest_abs)
        result["path"] = str(dest_abs)
        result["members"] = [name for name, _ in files]
        return result
    finally:
        try:
            temp_path.unlink()
        except FileNotFoundError:
            pass


def default_roots() -> tuple[Path, Path]:
    here = Path(__file__).resolve()
    # .../js_runner/conversation/packaging/package.py
    js_runner_root = here.parents[2]
    # .../ozma/scripts/intent_pilot/js_runner -> .../ozma
    project_root = js_runner_root.parents[2]
    return js_runner_root, project_root


def main(argv: Optional[list[str]] = None) -> int:
    parser = argparse.ArgumentParser(
        description=(
            "Build a deterministic source-only Ozma JS conversation archive. "
            "The output path must not already exist."
        )
    )
    parser.add_argument(
        "--out",
        required=True,
        metavar="FILE",
        help="destination archive path (refuses to overwrite an existing path)",
    )
    args = parser.parse_args(argv)

    js_runner_root, project_root = default_roots()
    try:
        result = build_source_archive(js_runner_root, project_root, Path(args.out))
    except PackageError as exc:
        print(f"package.py: {exc}", file=sys.stderr)
        return 1
    except OSError as exc:
        print(f"package.py: {exc}", file=sys.stderr)
        return 1
    print(
        f"wrote {result['path']} "
        f"({result['files']} files, {result['bytes']} bytes, sha256 {result['sha256']})"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
