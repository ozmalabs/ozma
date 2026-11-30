# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""
Cross-platform screen capture for desktop nodes and agents.

Captures the local display via ffmpeg and makes it available as:
  1. An HLS stream (for the controller's web UI)
  2. Single JPEG snapshots (for OCR / preview)

Capture backends (auto-detected in order):
  Linux:
    1. PipeWire screen capture (Wayland + X11)
    2. ffmpeg x11grab (X11 fallback)
  macOS:
    1. ffmpeg avfoundation (screen capture)
  Windows:
    1. ffmpeg gdigrab (screen capture)
"""

from __future__ import annotations

import asyncio
import logging
import os
import platform
import shutil
from collections.abc import Sequence
from pathlib import Path

log = logging.getLogger("ozmalib.capture")


class ScreenCaptureBackend:
    """Captures the local screen via ffmpeg and outputs HLS + JPEG snapshots."""

    def __init__(
        self,
        output_dir: str = "/tmp/ozma-screen-capture",
        width: int = 1920,
        height: int = 1080,
        fps: int = 15,
        *,
        hls_time: int = 1,
        hls_list_size: int = 4,
        crf: int = 28,
        startup_probe_delay: float = 1.0,
        backends: Sequence[str] | None = None,
    ) -> None:
        self._output_dir = Path(output_dir)
        self._width = width
        self._height = height
        self._fps = fps
        self._hls_time = hls_time
        self._hls_list_size = hls_list_size
        self._crf = crf
        self._startup_probe_delay = startup_probe_delay
        self._preferred_backends = tuple(backends) if backends is not None else None
        self._proc: asyncio.subprocess.Process | None = None
        self._active = False
        self._backend = ""

    @property
    def active(self) -> bool:
        """Whether the capture subprocess is currently running."""
        return self._proc is not None and self._proc.returncode is None

    @property
    def stream_path(self) -> str:
        """Path to the HLS playlist file."""
        return str(self._output_dir / "stream.m3u8")

    @property
    def backend(self) -> str:
        """Active capture backend name, or empty string if inactive."""
        return self._backend

    def _build_hls_cmd(self, input_args: list[str], *, scale: bool = True) -> list[str]:
        """Build the ffmpeg HLS output command for a given input specification."""
        cmd = [
            "ffmpeg", "-hide_banner", "-loglevel", "warning", "-y",
            *input_args,
        ]
        if scale:
            cmd.extend(["-vf", f"scale={self._width}:{self._height}"])
        cmd.extend([
            "-c:v", "libx264", "-preset", "ultrafast", "-tune", "zerolatency",
            "-crf", str(self._crf),
            "-f", "hls",
            "-hls_time", str(self._hls_time),
            "-hls_list_size", str(self._hls_list_size),
            "-hls_flags", "delete_segments+independent_segments",
            "-hls_segment_filename", str(self._output_dir / "seg_%05d.ts"),
            str(self._output_dir / "stream.m3u8"),
        ])
        return cmd

    def _backend_allowed(self, name: str) -> bool:
        return self._preferred_backends is None or name in self._preferred_backends

    async def start(self) -> bool:
        """Auto-detect capture backend and start capturing."""
        if not shutil.which("ffmpeg"):
            log.warning("ffmpeg not found — screen capture disabled")
            return False

        self._output_dir.mkdir(parents=True, exist_ok=True)
        system = platform.system()

        if system == "Linux":
            if self._backend_allowed("pipewire") and await self._try_pipewire():
                return True
            if self._backend_allowed("x11grab") and os.environ.get("DISPLAY"):
                if await self._try_x11grab():
                    return True
            log.warning("No screen capture backend available on Linux")
            return False

        if system == "Darwin" and self._backend_allowed("avfoundation"):
            return await self._try_avfoundation()

        if system == "Windows" and self._backend_allowed("gdigrab"):
            return await self._try_gdigrab()

        return False

    async def stop(self) -> None:
        """Stop the active capture subprocess."""
        if self._proc and self._proc.returncode is None:
            self._proc.terminate()
            try:
                await asyncio.wait_for(self._proc.wait(), timeout=5.0)
            except asyncio.TimeoutError:
                self._proc.kill()
        self._proc = None
        self._active = False

    async def _try_pipewire(self) -> bool:
        """Capture via PipeWire (Wayland + X11)."""
        if not shutil.which("pw-cli"):
            return False
        cmd = self._build_hls_cmd([
            "-f", "pipewire", "-framerate", str(self._fps), "-i", "default",
        ])
        return await self._start_ffmpeg(cmd, "pipewire")

    async def _try_x11grab(self) -> bool:
        """Capture via X11 screen grab."""
        display = os.environ.get("DISPLAY", ":0")
        cmd = self._build_hls_cmd(
            [
                "-f", "x11grab",
                "-framerate", str(self._fps),
                "-video_size", f"{self._width}x{self._height}",
                "-i", display,
            ],
            scale=False,
        )
        return await self._start_ffmpeg(cmd, "x11grab")

    async def _try_avfoundation(self) -> bool:
        """Capture via macOS AVFoundation."""
        cmd = self._build_hls_cmd([
            "-f", "avfoundation",
            "-framerate", str(self._fps),
            "-capture_cursor", "1",
            "-i", "1:none",
        ])
        return await self._start_ffmpeg(cmd, "avfoundation")

    async def _try_gdigrab(self) -> bool:
        """Capture via Windows GDI grab."""
        cmd = self._build_hls_cmd([
            "-f", "gdigrab",
            "-framerate", str(self._fps),
            "-i", "desktop",
        ])
        return await self._start_ffmpeg(cmd, "gdigrab")

    async def _start_ffmpeg(self, cmd: list[str], backend: str) -> bool:
        try:
            self._proc = await asyncio.create_subprocess_exec(
                *cmd,
                stdout=asyncio.subprocess.DEVNULL,
                stderr=asyncio.subprocess.PIPE,
            )
            if self._startup_probe_delay > 0:
                await asyncio.sleep(self._startup_probe_delay)
            if self._proc.returncode is not None:
                stderr = await self._proc.stderr.read() if self._proc.stderr else b""
                log.debug("Screen capture %s failed: %s", backend, stderr.decode(errors="replace")[:200])
                return False

            self._backend = backend
            self._active = True
            log.info(
                "Screen capture active: %s (%dx%d@%dfps) → %s",
                backend, self._width, self._height, self._fps, self._output_dir,
            )
            asyncio.create_task(self._monitor(), name="screen-capture-log")
            return True
        except Exception as e:
            log.debug("Screen capture %s failed: %s", backend, e)
            return False

    async def _monitor(self) -> None:
        if not self._proc or not self._proc.stderr:
            return
        try:
            async for line in self._proc.stderr:
                text = line.decode(errors="replace").rstrip()
                if text:
                    log.debug("Screen capture: %s", text)
        except Exception:
            pass
        self._active = False

    async def snapshot(self) -> bytes | None:
        """Capture a single JPEG frame of the current screen."""
        system = platform.system()

        if system == "Linux" and os.environ.get("DISPLAY"):
            input_args = [
                "-f", "x11grab", "-framerate", "1",
                "-video_size", f"{self._width}x{self._height}",
                "-i", os.environ["DISPLAY"],
            ]
        elif system == "Darwin":
            input_args = ["-f", "avfoundation", "-framerate", "1", "-i", "1:none"]
        elif system == "Windows":
            input_args = ["-f", "gdigrab", "-framerate", "1", "-i", "desktop"]
        else:
            return None

        cmd = [
            "ffmpeg", "-hide_banner", "-loglevel", "error",
            *input_args,
            "-frames:v", "1", "-f", "image2pipe", "-vcodec", "mjpeg", "pipe:1",
        ]

        try:
            proc = await asyncio.create_subprocess_exec(
                *cmd, stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.DEVNULL,
            )
            stdout, _ = await asyncio.wait_for(proc.communicate(), timeout=10)
            return stdout if stdout else None
        except Exception:
            return None

    def to_dict(self) -> dict:
        """Return screen capture status as a JSON-serializable dictionary."""
        return {
            "active": self.active,
            "backend": self._backend,
            "resolution": f"{self._width}x{self._height}",
            "fps": self._fps,
            "stream_path": self.stream_path if self.active else None,
        }


__all__ = ["ScreenCaptureBackend"]
