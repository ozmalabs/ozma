"""Authorized local media file and HTTP byte-range primitives."""

from __future__ import annotations

from dataclasses import dataclass
import hashlib
import json
import fcntl
import os
from pathlib import Path
import re
import stat
from typing import Mapping


_TAG_MEMBER = re.compile(r'[ \t]*(?:(W/)?("[!#-~\x80-\xff]*")[ \t]*)?,')


def _matches_entity_tag(fields: list[str], etag: str, *, weak: bool) -> bool:
    value = ",".join(fields).strip(" \t")
    if value == "*":
        return True
    # Consume whole quoted tags (commas are legal opaque data). A final comma
    # gives every member the same delimiter, including empty list elements.
    value += ","
    pos = 0
    matched = False
    while pos < len(value):
        member = _TAG_MEMBER.match(value, pos)
        if member is None:
            return False
        if member[2] == etag and (weak or member[1] is None):
            matched = True
        pos = member.end()
    return matched


def media_precondition_status(
    etag: str, *, if_match: list[str], if_none_match: list[str],
) -> int | None:
    """Evaluate GET/HEAD conditions for an existing file with a strong ETag."""
    if if_match and not _matches_entity_tag(if_match, etag, weak=False):
        return 412
    if if_none_match and _matches_entity_tag(if_none_match, etag, weak=True):
        return 304
    return None


class InvalidByteRange(ValueError):
    """A single HTTP byte range is malformed or unsatisfiable."""


@dataclass(frozen=True)
class ByteRange:
    start: int
    end: int

    @property
    def length(self) -> int:
        return self.end - self.start + 1


def parse_single_byte_range(value: str, size: int) -> ByteRange:
    if size <= 0:
        raise InvalidByteRange("Empty files do not have a satisfiable byte range.")
    if not isinstance(value, str) or "," in value:
        raise InvalidByteRange("Only one byte range is supported.")
    match = re.fullmatch(r"bytes=([0-9]*)-([0-9]*)", value.strip(), re.IGNORECASE)
    if match is None or not (match[1] or match[2]):
        raise InvalidByteRange("Byte range syntax is invalid.")
    if len(match[1]) > 20 or len(match[2]) > 20:
        raise InvalidByteRange("Byte range integer exceeds supported file sizes.")
    if not match[1]:
        suffix = int(match[2])
        if suffix <= 0:
            raise InvalidByteRange("Byte range suffix must be positive.")
        return ByteRange(max(0, size - suffix), size - 1)
    start = int(match[1])
    end = int(match[2]) if match[2] else size - 1
    if start >= size or end < start:
        raise InvalidByteRange("Byte range is unsatisfiable.")
    return ByteRange(start, min(end, size - 1))


def configured_source_roots(environ: Mapping[str, str] | None = None) -> tuple[Path, ...]:
    env = os.environ if environ is None else environ
    value = env.get("OZMA_MEDIA_SOURCE_ROOTS", "").strip()
    if not value:
        return ()
    try:
        roots = json.loads(value)
    except json.JSONDecodeError as exc:
        raise ValueError("OZMA_MEDIA_SOURCE_ROOTS must be a JSON array of absolute paths.") from exc
    if not isinstance(roots, list) or not roots or len(roots) > 64:
        raise ValueError("OZMA_MEDIA_SOURCE_ROOTS must contain between 1 and 64 paths.")
    checked: list[Path] = []
    for item in roots:
        if not isinstance(item, str) or not item:
            raise ValueError("Media source roots must be absolute paths.")
        path = Path(item).expanduser()
        if not path.is_absolute():
            raise ValueError("Media source roots must be absolute paths.")
        try:
            info = path.lstat()
            if not stat.S_ISDIR(info.st_mode):
                raise ValueError("Media source roots must be real directories.")
            checked.append(path.resolve(strict=True))
        except OSError as exc:
            raise ValueError("A configured media source root is unavailable.") from exc
    if len(set(checked)) != len(checked):
        raise ValueError("Media source roots must be unique.")
    return tuple(checked)


def open_verified_media_file(
    path: Path, *, expected_sha256: str, expected_path_sha256: str,
) -> tuple[int, int, str, tuple[int, int, int, int]]:
    """Open and hash one stable regular file, retaining the verified descriptor."""
    if not re.fullmatch(r"[0-9a-f]{64}", expected_sha256) or not re.fullmatch(
        r"[0-9a-f]{64}", expected_path_sha256,
    ):
        raise ValueError("Media readback hashes are invalid.")
    fd: int | None = None
    try:
        canonical_path = path.resolve(strict=True)
        path_hash = hashlib.sha256(str(canonical_path).encode()).hexdigest()
        if path_hash != expected_path_sha256:
            raise ValueError("Media path no longer matches its verified readback.")
        fd = os.open(path, os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0))
        fcntl.flock(fd, fcntl.LOCK_SH | fcntl.LOCK_NB)
    except OSError as exc:
        if fd is not None:
            os.close(fd)
        raise ValueError("Media file is unavailable.") from exc
    assert fd is not None
    try:
        before = os.fstat(fd)
        if not stat.S_ISREG(before.st_mode) or before.st_size <= 0:
            raise ValueError("Media path is not a non-empty regular file.")
        digest = hashlib.sha256()
        offset = 0
        while offset < before.st_size:
            chunk = os.pread(fd, min(1024 * 1024, before.st_size - offset), offset)
            if not chunk:
                raise ValueError("Media file changed during verification.")
            digest.update(chunk)
            offset += len(chunk)
        after = os.fstat(fd)
        path_info = os.stat(path, follow_symlinks=False)
        identity_before = (before.st_dev, before.st_ino, before.st_size, before.st_mtime_ns)
        if identity_before != (after.st_dev, after.st_ino, after.st_size, after.st_mtime_ns):
            raise ValueError("Media file changed during verification.")
        if identity_before != (
            path_info.st_dev, path_info.st_ino, path_info.st_size, path_info.st_mtime_ns,
        ):
            raise ValueError("Media path changed during verification.")
        content_sha256 = digest.hexdigest()
        if content_sha256 != expected_sha256:
            raise ValueError("Media bytes no longer match their verified readback.")
        identity = (before.st_dev, before.st_ino, before.st_size, before.st_mtime_ns)
        return fd, before.st_size, content_sha256, identity
    except BaseException:
        os.close(fd)
        raise


def media_descriptor_is_stable(
    fd: int, identity: tuple[int, int, int, int], *, path: Path | None = None,
) -> bool:
    try:
        info = os.fstat(fd)
        path_info = os.stat(path, follow_symlinks=False) if path is not None else info
    except OSError:
        return False
    expected = (info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns)
    observed_path = (path_info.st_dev, path_info.st_ino, path_info.st_size, path_info.st_mtime_ns)
    return stat.S_ISREG(info.st_mode) and identity == expected == observed_path
