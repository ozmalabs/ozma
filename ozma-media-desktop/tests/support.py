# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Shared helpers for the desktop tests (temporary files only, no providers)."""
from __future__ import annotations

import json
import os
from pathlib import Path
import shlex
import sys
import time
from typing import Callable

DESKTOP_ROOT = Path(__file__).resolve().parents[1]
REPO_ROOT = DESKTOP_ROOT.parent
FAKE_NATIVE = DESKTOP_ROOT / "tests" / "fake_native.py"
_REAL_NATIVE_CANDIDATES = (
    REPO_ROOT / "ozma-media-native" / "target" / "release" / "ozma-media-native",
    REPO_ROOT / "ozma-media-native" / "target" / "debug" / "ozma-media-native",
)
REAL_NATIVE = next(
    (path for path in _REAL_NATIVE_CANDIDATES if path.is_file() and os.access(path, os.X_OK)),
    REPO_ROOT / "ozma-media-native" / "target" / "release" / "ozma-media-native",
)
TEST_TOKEN = "desktop-test-secret-token-4f9c2a71e6"


def make_fake_native(directory: Path, name: str = "fake-native") -> Path:
    directory.mkdir(parents=True, exist_ok=True)
    launcher = directory / name
    launcher.write_text(
        "#!/bin/sh\n"
        f"exec {shlex.quote(sys.executable)} {shlex.quote(str(FAKE_NATIVE))} \"$@\"\n",
        encoding="utf-8",
    )
    launcher.chmod(0o755)
    return launcher


def make_token_file(directory: Path, token: str = TEST_TOKEN, mode: int = 0o600) -> Path:
    directory.mkdir(parents=True, exist_ok=True)
    path = directory / "media.token"
    path.write_text(token + "\n", encoding="utf-8")
    path.chmod(mode)
    return path


def read_log(path: Path) -> list[dict]:
    if not path.exists():
        return []
    entries = []
    for line in path.read_text(encoding="utf-8").splitlines():
        line = line.strip()
        if line:
            entries.append(json.loads(line))
    return entries


def events_named(path: Path, name: str) -> list[dict]:
    return [entry for entry in read_log(path) if entry.get("event") == name]


def wait_until(
    predicate: Callable[[], bool],
    timeout: float = 10.0,
    interval: float = 0.02,
    pump: Callable[[], None] | None = None,
    message: str = "condition",
) -> None:
    deadline = time.monotonic() + timeout
    while True:
        if pump is not None:
            pump()
        if predicate():
            return
        if time.monotonic() >= deadline:
            raise AssertionError(f"timed out after {timeout:.1f}s waiting for {message}")
        time.sleep(interval)
