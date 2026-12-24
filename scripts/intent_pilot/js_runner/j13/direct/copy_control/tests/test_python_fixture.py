#!/usr/bin/env python3
"""Differential check: copy-control output == Python pty_engine24.synthetic_reply."""

from __future__ import annotations

import hashlib
import json
import os
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
JS_RUNNER = ROOT.parent.parent.parent
SESSION_NEWER = JS_RUNNER / "session" / "newer"
DEFAULT_ENGINE = Path("/tmp/opencode/ozma-engine24/cargo-target/release/ozma-js")
EMIT = HERE / "emit_copy.cjs"
OUT = ROOT / "results" / "python_fixture.json"


def main() -> int:
    sys.dont_write_bytecode = True
    sys.path.insert(0, str(SESSION_NEWER))
    import pty_engine24  # noqa: PLC0415

    engine = Path(os.environ.get("OZMA_J13_ENGINE", str(DEFAULT_ENGINE))).resolve()
    result = {
        "suite": "python_fixture",
        "ok": False,
        "cases": 0,
        "turns": [0, 1, 7, 12, 42, 99, 100, 649, 999, 9999],
        "lines": [0, 1, 10, 1000],
        "exact_bytes_match": False,
        "max_reply_bytes": 53056,
        "max_reply_sha256": None,
        "error": None,
    }
    exit_code = 0
    try:
        for turn in result["turns"]:
            for lines in result["lines"]:
                expected = pty_engine24.synthetic_reply(turn, lines).encode("latin1")
                completed = subprocess.run(
                    [str(engine), str(EMIT), str(turn), str(lines)],
                    cwd=str(ROOT),
                    stdout=subprocess.PIPE,
                    stderr=subprocess.PIPE,
                    timeout=15,
                    check=False,
                )
                if completed.returncode != 0:
                    raise RuntimeError(
                        f"emit failed for turn={turn} lines={lines}: "
                        f"{completed.stderr.decode('utf-8', 'replace').strip()}"
                    )
                if completed.stdout != expected:
                    raise RuntimeError(f"byte mismatch for turn={turn} lines={lines}")
                result["cases"] += 1
                if turn == 9999 and lines == 1000:
                    result["max_reply_sha256"] = hashlib.sha256(completed.stdout).hexdigest()
        result["exact_bytes_match"] = True
        result["ok"] = True
        print(f"python_fixture ok: {result['cases']} cases exact bytes match")
    except Exception as error:  # noqa: BLE001
        exit_code = 1
        result["error"] = {
            "name": type(error).__name__,
            "message": str(error).replace(str(ROOT), "<copy-control>").replace("/tmp/opencode", "<private-tmp>"),
        }
        print(f"python_fixture FAILED: {error}", file=sys.stderr)
    OUT.parent.mkdir(parents=True, exist_ok=True)
    temporary = OUT.with_name(f"{OUT.name}.tmp-{os.getpid()}")
    temporary.write_text(json.dumps(result, indent=2) + "\n")
    os.chmod(temporary, 0o600)
    temporary.replace(OUT)
    return exit_code


if __name__ == "__main__":
    raise SystemExit(main())
