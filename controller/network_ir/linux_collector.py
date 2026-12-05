"""Read-only Linux collector producing input for ``linux.import_*``.

Commands run through an injected runner, so the collector never chooses how
privilege or a remote target is reached. Only the fixed read-only argv lists in
``READ_COMMANDS`` are accepted; anything else raises before the runner is called.
"""
from __future__ import annotations

import json
import subprocess
from typing import Any, Callable

Runner = Callable[[list[str]], tuple[int, str, str]]

READ_COMMANDS: dict[str, list[str]] = {
    "links": ["ip", "-j", "-details", "link", "show"],
    "addresses": ["ip", "-j", "address", "show"],
    "routes": ["ip", "-j", "-details", "route", "show", "table", "all"],
    "nftables": ["nft", "-j", "list", "ruleset"],
}


def subprocess_runner(argv: list[str], timeout: float = 10.0) -> tuple[int, str, str]:
    """Run argv without a shell. A missing binary maps to exit 127 like a shell."""
    try:
        done = subprocess.run(argv, capture_output=True, text=True, timeout=timeout, check=False)
    except FileNotFoundError as exc:
        return 127, "", str(exc)
    except subprocess.TimeoutExpired:
        return 124, "", f"timed out after {timeout}s"
    return done.returncode, done.stdout, done.stderr


def _run(runner: Runner, key: str) -> tuple[Any, str | None]:
    argv = READ_COMMANDS[key]
    code, stdout, stderr = runner(list(argv))
    if code != 0:
        return None, f"{' '.join(argv)} exited {code}: {stderr.strip()}"
    try:
        return json.loads(stdout), None
    except json.JSONDecodeError as exc:
        return None, f"{' '.join(argv)} returned invalid JSON: {exc}"


def collect_rtnetlink(runner: Runner = subprocess_runner) -> tuple[dict[str, Any] | None, list[str]]:
    """Return (raw, errors). A failed or non-list section is left out so the
    importer reports it as partial. ``raw`` is None when every section failed."""
    raw: dict[str, Any] = {}
    errors: list[str] = []
    for key in ("links", "addresses", "routes"):
        value, error = _run(runner, key)
        if error is None and not isinstance(value, list):
            error = f"{' '.join(READ_COMMANDS[key])} returned JSON that is not a list"
        if error:
            errors.append(error)
        else:
            raw[key] = value
    return (raw or None), errors


def collect_nftables(scope: str, runner: Runner = subprocess_runner) -> tuple[dict[str, Any] | None, list[str]]:
    """Return (raw, errors) shaped for ``import_nftables``.

    On failure the raw dict has a scope and an ``error`` but no ``nftables``
    key, so the importer reports partial rather than an empty ruleset.
    """
    value, error = _run(runner, "nftables")
    if error is None and not (isinstance(value, dict) and isinstance(value.get("nftables"), list)):
        error = "nft -j list ruleset returned JSON without an nftables list"
    if error:
        return {"scope": scope, "error": error}, [error]
    return {**value, "scope": scope}, []
