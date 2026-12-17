# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Bounded discovery of one concrete FFmpeg/ffprobe installation."""

from __future__ import annotations

from dataclasses import dataclass
import hashlib
import json
import os
from pathlib import Path
import re
import shutil

from .probe import ProbeError, run_bounded_output


MAX_INVENTORY_OUTPUT_BYTES = 512 * 1024


class FfmpegDiscoveryError(RuntimeError):
    """The selected FFmpeg build could not be inventoried."""


@dataclass(frozen=True)
class FfmpegBuildInventory:
    ffmpeg_path: str
    ffprobe_path: str
    version: str
    configuration: tuple[str, ...]
    encoders: tuple[str, ...]
    decoders: tuple[str, ...]
    filters: tuple[str, ...]

    @property
    def revision(self) -> str:
        """Stable fingerprint of version, configuration, and discovered tables."""
        payload = json.dumps(
            {
                "ffmpeg_path": self.ffmpeg_path,
                "version": self.version,
                "configuration": self.configuration,
                "encoders": self.encoders,
                "decoders": self.decoders,
                "filters": self.filters,
            },
            separators=(",", ":"),
            sort_keys=True,
        ).encode()
        return f"{self.version}+{hashlib.sha256(payload).hexdigest()[:16]}"

    @property
    def execution_instance_id(self) -> str:
        """Identify this concrete executable path and inventory revision."""
        return f"ffmpeg:{self.ffmpeg_path}:{self.revision}"

    def to_dict(self) -> dict:
        return {
            "ffmpeg_path": self.ffmpeg_path,
            "ffprobe_path": self.ffprobe_path,
            "version": self.version,
            "revision": self.revision,
            "execution_instance_id": self.execution_instance_id,
            "configuration": list(self.configuration),
            "encoders": list(self.encoders),
            "decoders": list(self.decoders),
            "filters": list(self.filters),
        }


def _resolve_binary(explicit: str | None, env_name: str, fallback: str) -> str:
    value = explicit or os.environ.get(env_name) or fallback
    found = shutil.which(value)
    return found or value


def _parse_listing(output: str, *, listing: str) -> tuple[str, ...]:
    """Parse capability tables across FFmpeg's two/three-column flag layouts.

    Encoder/decoder flags have appeared in different widths across builds;
    filter flags are shorter. Legend rows and headings deliberately do not
    count as capabilities. An empty/unrecognized table is an inventory error,
    never evidence that a requested capability is absent.
    """
    if listing not in {"encoders", "decoders", "filters"}:
        raise ValueError(f"Unsupported FFmpeg inventory table: {listing}")
    allowed = r"[A-Z.]" if listing in {"encoders", "decoders"} else r"[TSC.]"
    maximum = 7 if listing in {"encoders", "decoders"} else 3
    pattern = re.compile(rf"^\s*({allowed}{{2,{maximum}}})\s+([A-Za-z0-9_-]+)(?:\s+.+)?$")
    names = {
        match[2]
        for line in output.splitlines()
        if (match := pattern.match(line))
    }
    if not names:
        raise FfmpegDiscoveryError(f"FFmpeg returned an empty or unrecognized {listing} inventory.")
    return tuple(sorted(names))


def _listing(binary: str, command: str, *, timeout_seconds: float) -> tuple[str, ...]:
    try:
        output = run_bounded_output(
            [binary, "-hide_banner", command],
            timeout_seconds,
            max_output_bytes=MAX_INVENTORY_OUTPUT_BYTES,
            merge_stderr=True,
        ).decode("utf-8", errors="replace")
    except (OSError, ProbeError) as exc:
        raise FfmpegDiscoveryError(f"Could not inventory FFmpeg {command}.") from exc
    return _parse_listing(output, listing=command.removeprefix("-"))


def _filters(binary: str, *, timeout_seconds: float) -> tuple[str, ...]:
    try:
        output = run_bounded_output(
            [binary, "-hide_banner", "-filters"],
            timeout_seconds,
            max_output_bytes=MAX_INVENTORY_OUTPUT_BYTES,
            merge_stderr=True,
        ).decode("utf-8", errors="replace")
    except (OSError, ProbeError) as exc:
        raise FfmpegDiscoveryError("Could not inventory FFmpeg filters.") from exc
    return _parse_listing(output, listing="filters")


def discover_ffmpeg_build(
    ffmpeg: str | None = None,
    ffprobe: str | None = None,
    *,
    timeout_seconds: float = 10.0,
) -> FfmpegBuildInventory:
    """Read version, build flags, encoder/decoder wrappers and filters.

    Listing a codec is discovery evidence only. Hardware or media transform
    capabilities still need an operation-level verification before planning.
    """
    if timeout_seconds <= 0:
        raise ValueError("Discovery timeout must be positive.")
    binary = _resolve_binary(ffmpeg, "OZMA_FFMPEG", "ffmpeg")
    selected_probe = ffprobe or os.environ.get("OZMA_FFPROBE")
    if selected_probe is None:
        binary_path = Path(binary)
        sibling = binary_path.with_name("ffprobe") if binary_path.parent != Path(".") else None
        selected_probe = str(sibling) if sibling and sibling.is_file() else "ffprobe"
    selected_probe = _resolve_binary(selected_probe, "OZMA_FFPROBE", "ffprobe")
    try:
        version_output = run_bounded_output(
            [binary, "-version"], timeout_seconds,
            max_output_bytes=64 * 1024, merge_stderr=True,
        ).decode("utf-8", errors="replace")
    except (OSError, ProbeError) as exc:
        raise FfmpegDiscoveryError("Could not read the selected FFmpeg version.") from exc
    first_line = next(iter(version_output.splitlines()), "")
    match = re.match(r"ffmpeg version\s+(\S+)", first_line)
    if not match:
        raise FfmpegDiscoveryError("Selected binary did not report an FFmpeg version.")
    configuration_line = next(
        (line.split(":", 1)[1].strip() for line in version_output.splitlines() if line.startswith("configuration:")),
        "",
    )
    configuration = tuple(configuration_line.split())
    return FfmpegBuildInventory(
        ffmpeg_path=binary,
        ffprobe_path=selected_probe,
        version=match[1],
        configuration=configuration,
        encoders=_listing(binary, "-encoders", timeout_seconds=timeout_seconds),
        decoders=_listing(binary, "-decoders", timeout_seconds=timeout_seconds),
        filters=_filters(binary, timeout_seconds=timeout_seconds),
    )
