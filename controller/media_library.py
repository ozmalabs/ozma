# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Operator initiated registration of media files under configured roots."""

from __future__ import annotations

from datetime import datetime, timedelta, timezone
import hashlib
import json
import os
from pathlib import Path
import shutil
import stat
import subprocess
import uuid

if __package__:
    from .delivery_offers import DeliveryOffer, OfferEvidence, OfferEvidenceKind, OfferGrant, OfferReadiness
    from .media_delivery import configured_source_roots, open_verified_media_file
    from .media_index import MediaIndex, ProviderMediaItem
else:
    from delivery_offers import DeliveryOffer, OfferEvidence, OfferEvidenceKind, OfferGrant, OfferReadiness
    from media_delivery import configured_source_roots, open_verified_media_file
    from media_index import MediaIndex, ProviderMediaItem

PROVIDER = "ozma-local"
VIDEO_SUFFIXES = frozenset({".mkv", ".mp4", ".m4v", ".mov", ".webm", ".avi", ".ts", ".m2ts"})
MAX_FILES = 10_000
MAX_FILE_BYTES = 2 * 1024**4


def _probe(path: Path) -> tuple[int, int, str, tuple[str, ...], tuple[str, ...]]:
    executable = shutil.which("ffprobe")
    if executable is None:
        raise RuntimeError("ffprobe is required for local media registration")
    result = subprocess.run(
        [executable, "-v", "error", "-show_entries",
         "stream=index,codec_type,codec_name,width,height", "-of", "json", str(path)],
        check=True, capture_output=True, text=True, timeout=30,
    )
    payload = json.loads(result.stdout)
    streams = payload.get("streams") if isinstance(payload, dict) else None
    if not isinstance(streams, list) or any(not isinstance(item, dict) for item in streams):
        raise ValueError("ffprobe did not return valid media streams")
    video = next((item for item in streams if item.get("codec_type") == "video"), None)
    if not isinstance(video, dict):
        raise ValueError("registered media must contain a video stream")
    width, height, codec = video.get("width"), video.get("height"), video.get("codec_name")
    if (
        not isinstance(width, int) or isinstance(width, bool)
        or not isinstance(height, int) or isinstance(height, bool)
        or min(width, height) <= 0
    ):
        raise ValueError("video stream dimensions are unavailable")
    if not isinstance(codec, str) or not codec:
        raise ValueError("video stream codec is unavailable")
    stream_indexes = [item.get("index") for item in streams]
    if (
        any(not isinstance(index, int) or isinstance(index, bool) or index < 0 for index in stream_indexes)
        or len(stream_indexes) != len(set(stream_indexes))
    ):
        raise ValueError("ffprobe stream indexes are missing, invalid, or duplicated")
    for item in streams:
        if item.get("codec_type") in {"audio", "subtitle"} and (
            not isinstance(item.get("codec_name"), str) or not item["codec_name"]
        ):
            raise ValueError("audio or subtitle stream metadata is unavailable")
    audio = tuple(str(item["index"]) for item in streams if item.get("codec_type") == "audio")
    subtitles = tuple(str(item["index"]) for item in streams if item.get("codec_type") == "subtitle")
    return width, height, codec.casefold(), audio, subtitles


def _walk(roots: tuple[Path, ...]):
    def fail(error: OSError) -> None:
        raise error

    for root_index, root in enumerate(roots):
        for directory, names, files in os.walk(root, followlinks=False, onerror=fail):
            directory_path = Path(directory)
            names[:] = [name for name in names
                        if not (directory_path / name).is_symlink()]
            for name in files:
                path = directory_path / name
                if path.suffix.casefold() in VIDEO_SUFFIXES:
                    info = path.lstat()
                    if stat.S_ISREG(info.st_mode):
                        yield root_index, root, path


def _hash_path(path: Path, max_bytes: int) -> tuple[str, str, tuple[int, int, int, int]]:
    canonical = path.resolve(strict=True)
    fd = os.open(path, os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0))
    try:
        before = os.fstat(fd)
        if not stat.S_ISREG(before.st_mode) or before.st_size <= 0 or before.st_size > max_bytes:
            raise ValueError("Media file size or type is outside registration limits")
        digest = hashlib.sha256()
        while True:
            chunk = os.read(fd, 1024 * 1024)
            if not chunk:
                break
            digest.update(chunk)
        after = os.fstat(fd)
        path_info = path.lstat()
        identity = (before.st_dev, before.st_ino, before.st_size, before.st_mtime_ns)
        if (identity != (after.st_dev, after.st_ino, after.st_size, after.st_mtime_ns)
                or identity != (path_info.st_dev, path_info.st_ino, path_info.st_size, path_info.st_mtime_ns)
                or not stat.S_ISREG(path_info.st_mode)):
            raise ValueError("Media file changed during registration")
        return digest.hexdigest(), hashlib.sha256(str(canonical).encode()).hexdigest(), identity
    finally:
        os.close(fd)


def register_local_library(
    index: MediaIndex,
    principal_scope: str,
    *,
    roots: tuple[Path, ...] | None = None,
    at: datetime | None = None,
) -> dict[str, int]:
    """Scan all configured roots and publish fresh path-bound playback offers.

    Identity is derived from configured-root position and relative path, never
    from a filename. Work identity remains an asset identity until metadata
    supplies a reviewed external work ID.
    """
    scan_time = at or datetime.now(timezone.utc)
    if not principal_scope.strip() or scan_time.tzinfo is None or scan_time.utcoffset() is None:
        raise ValueError("A scope and timezone-aware scan time are required")
    allowed_roots = roots if roots is not None else configured_source_roots()
    if not allowed_roots:
        raise ValueError("No local media roots are configured")
    normalized = tuple(root.resolve(strict=True) for root in allowed_roots)
    if len(set(normalized)) != len(normalized):
        raise ValueError("Configured local media roots must be unique")

    discovered = []
    for root_index, root, path in _walk(normalized):
        if len(discovered) >= MAX_FILES:
            raise ValueError(f"Local media registration exceeds the {MAX_FILES}-file limit")
        relative = path.relative_to(root).as_posix()
        if not relative or relative.startswith("../"):
            raise ValueError("Media file escaped its configured root")
        if not path.resolve(strict=True).is_relative_to(root):
            raise ValueError("Media file resolves outside its configured root")
        digest, path_digest, identity = _hash_path(path, MAX_FILE_BYTES)
        fd = None
        try:
            fd, size, checked_digest, checked_identity = open_verified_media_file(
                path, expected_sha256=digest, expected_path_sha256=path_digest,
            )
            if (size != identity[2] or checked_digest != digest
                    or checked_identity != identity):
                raise ValueError("Media file changed during registration")
        finally:
            if fd is not None:
                os.close(fd)
        width, height, codec, audio, subtitles = _probe(path)
        stable_key = hashlib.sha256(f"{root_index}\0{relative}".encode()).hexdigest()
        item_id = stable_key
        discovered.append((root_index, relative, path, item_id, digest, width, height, codec, audio, subtitles))

    observed = scan_time.astimezone(timezone.utc)
    catalog = [ProviderMediaItem(
        provider=PROVIDER, provider_item_id=item_id, principal_scope=principal_scope,
        title=Path(relative).stem, media_type="movie", source_revision=digest,
        raw_reference={"root_index": root_index, "relative_path": relative},
        observed_at=observed.isoformat(),
    ) for root_index, relative, _path, item_id, digest, *_rest in discovered]
    verified_offers = []
    for root_index, relative, path, item_id, digest, width, height, codec, audio, subtitles in discovered:
        path_digest = hashlib.sha256(str(path.resolve(strict=True)).encode()).hexdigest()
        fd, _size, checked_digest, _identity = open_verified_media_file(
            path, expected_sha256=digest, expected_path_sha256=path_digest,
        )
        os.close(fd)
        observed_at = scan_time.astimezone(timezone.utc) if at is not None else datetime.now(timezone.utc)
        evidence = OfferEvidence(
            kind=OfferEvidenceKind.destination_readback, source_revision=digest,
            observed_at=observed_at, reference=f"local-readback:{item_id}",
            provider_item_id=item_id, content_sha256=digest,
            destination_path_sha256=path_digest, video_codec=codec,
            width=width, height=height,
        )
        offer = DeliveryOffer(
            offer_id=f"ozma-local:{item_id}", work_id=f"asset:ozma-local:{item_id}",
            edition_id=f"ozma-local:{item_id}", rendition_id="source",
            provider=PROVIDER, provider_item_id=item_id, principal_scope=principal_scope,
            source_revision=digest, readiness=OfferReadiness.ready, observed_at=observed_at,
            width=width, height=height, video_codec=codec, audio_track_ids=audio,
            subtitle_track_ids=subtitles, verified_readiness_evidence=evidence,
        )
        grant = OfferGrant(
            grant_id=f"local-scan:{uuid.uuid4().hex}", offer_id=offer.offer_id,
            principal_scope=principal_scope, permissions=frozenset({"playback.read"}),
            valid_from=observed_at, valid_until=observed_at + timedelta(days=365),
        )
        if checked_digest != digest:
            raise ValueError("Media bytes changed before offer publication")
        verified_offers.append((offer, evidence, grant))

    generation_id = uuid.uuid4().hex
    index.begin_scan(PROVIDER, principal_scope, generation_id, len(catalog), started_at=observed)
    try:
        index.stage_scan_page(PROVIDER, principal_scope, generation_id, catalog)
        index.publish_scan(
            PROVIDER, principal_scope, generation_id, cursor=None,
            checked_at=observed, verified_offers=verified_offers,
        )
    except Exception:
        index.discard_scan(PROVIDER, principal_scope, generation_id)
        raise
    return {"scanned": len(discovered), "offers_published": len(verified_offers)}


def resolve_registered_local_path(
    index: MediaIndex, principal_scope: str, provider_item_id: str,
    roots: tuple[Path, ...],
) -> Path | None:
    item = index.get_catalog_item(principal_scope, PROVIDER, provider_item_id)
    if item is None:
        return None
    reference = item.get("raw_reference")
    if not isinstance(reference, dict):
        return None
    root_index, relative = reference.get("root_index"), reference.get("relative_path")
    if (not isinstance(root_index, int) or isinstance(root_index, bool)
            or not 0 <= root_index < len(roots) or not isinstance(relative, str)
            or not relative or Path(relative).is_absolute()):
        return None
    root = roots[root_index].resolve(strict=True)
    candidate = root.joinpath(*Path(relative).parts)
    try:
        info = candidate.lstat()
        resolved = candidate.resolve(strict=True)
        if (stat.S_ISLNK(info.st_mode) or not stat.S_ISREG(info.st_mode)
                or not resolved.is_relative_to(root)):
            return None
    except OSError:
        return None
    return candidate
