"""CUDA device ordering for child processes that use NVIDIA encoders."""

from __future__ import annotations

import os
from collections.abc import Mapping, Sequence


def uses_nvenc(encoder: str | None) -> bool:
    return bool(encoder and encoder.casefold().endswith("_nvenc"))


def ffmpeg_command_uses_nvenc(command: Sequence[str]) -> bool:
    """Return whether an FFmpeg argv explicitly selects an NVENC encoder."""
    encoder_options = {"-c:v", "-codec:v", "-vcodec"}
    return any(
        arg in encoder_options and index + 1 < len(command)
        and uses_nvenc(command[index + 1])
        for index, arg in enumerate(command)
    )


def needs_pci_order(
    encoder: str | None = None,
    *,
    command: Sequence[str] | None = None,
) -> bool:
    """Return whether NVENC selection needs PCI device ordering.

    This predicate depends only on the supplied encoder and argv. It does not
    inspect or copy the process environment, so launchers can use it while
    constructing an environment from their own inputs.
    """
    return uses_nvenc(encoder) or (
        command is not None and ffmpeg_command_uses_nvenc(command)
    )


def nvenc_child_environment(
    encoder: str | None = None,
    *,
    command: Sequence[str] | None = None,
    environ: Mapping[str, str] | None = None,
) -> dict[str, str] | None:
    """Set CUDA ordinals to PCI order for NVENC without changing the parent.

    FFmpeg's default CUDA ordering can differ from ``nvidia-smi`` ordering on
    multi-GPU hosts. With PCI ordering, configured GPU ordinals refer to the
    same device order operators see in ``nvidia-smi``.
    """
    if not needs_pci_order(encoder, command=command):
        return None
    child_environment = dict(os.environ if environ is None else environ)
    child_environment["CUDA_DEVICE_ORDER"] = "PCI_BUS_ID"
    return child_environment
