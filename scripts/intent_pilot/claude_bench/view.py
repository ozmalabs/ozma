"""Checked, deterministic source transform for the Claude Code diff view.

``cellWidth`` measures text during diff layout. The replacement scans UTF-16
indices with ``codePointAt`` and reads range tables with indexed loops. It
removes per-character callbacks in source. Physical allocation counts depend
on the engine and its optimizer.

``apply`` only mutates the repository handed to it by the caller. It refuses
the pinned upstream checkout itself, a repository whose HEAD is not the
pinned revision, and a target whose contents are not the pinned original,
so unknown or already-transformed sources are never overwritten.
"""

from __future__ import annotations

import hashlib
import subprocess
from pathlib import Path

REVISION = "c0b4966359f4063b7c3fbf190e8fa3aa31c10c60"
PINNED_UPSTREAM = Path("/tmp/opencode/claude-code-bench")
TARGET_REL = Path("mods/diff/hooks/views/layout/cell-width/cell-width.ts")
VIEWS_REL = Path("mods/diff/hooks/views")

# SHA-256 of TARGET_REL at REVISION and after this checked transform.
ORIGINAL_SHA256 = "f7e887c958830695bfa0a7302b6abb16b61f5f2bd80534d43a625d5d8aa2bbb1"
TRANSFORMED_SHA256 = "46b1258e9f260e542dfbb4427fbd5311cd3dedf4bcb0e6dc6461264519d21b19"

NEW_FUNCTION = """export function cellWidth(text: string) {
  let width = 0

  for (let at = 0; at < text.length; ) {
    const point = text.codePointAt(at) ?? 0
    at += point > 0xffff ? 2 : 1

    if (point < FIRST_WIDE_POINT) {
      width += 1
      continue
    }

    let isZero = false
    for (let rangeAt = 0; rangeAt < ZERO_WIDTH_RANGES.length; rangeAt++) {
      const range = ZERO_WIDTH_RANGES[rangeAt]
      if (range !== undefined && point >= range[0] && point <= range[1]) {
        isZero = true
        break
      }
    }

    if (isZero) {
      continue
    }

    let isWide = false
    for (let rangeAt = 0; rangeAt < WIDE_RANGES.length; rangeAt++) {
      const range = WIDE_RANGES[rangeAt]
      if (range !== undefined && point >= range[0] && point <= range[1]) {
        isWide = true
        break
      }
    }

    width += isWide ? 2 : 1
  }

  return width
}"""

ALIAS_SAFETY = (
    "cellWidth is pure: it reads its string argument and the two exported "
    "readonly range-table arrays, mutates neither the tables nor any input, "
    "and returns a primitive number. The indexed scan advances by two UTF-16 "
    "units only for a surrogate pair (codePointAt > 0xffff) and by one "
    "otherwise, matching String's code-point iterator including lone "
    "surrogates; locals only. No aliases or shared mutable state are exposed."
)


def _sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def _pinned_head(repo: Path) -> str:
    try:
        completed = subprocess.run(
            ["git", "-C", str(repo), "rev-parse", "HEAD"],
            check=True,
            capture_output=True,
            text=True,
            timeout=15,
        )
    except (OSError, subprocess.SubprocessError) as error:
        raise ValueError(f"cannot verify pinned revision of {repo}: {error}") from error
    return completed.stdout.strip()


def apply(repo: Path) -> dict[str, object]:
    """Apply the checked cell-width transform to a disposable repo copy.

    Returns JSON-serializable evidence describing the exact source and
    result. Raises ValueError rather than touching an unpinned or unknown
    tree, the pinned upstream checkout, or any file outside the target path.
    """
    resolved = Path(repo).resolve()

    if not resolved.is_dir():
        raise ValueError(f"repository is not a directory: {resolved}")
    if resolved == PINNED_UPSTREAM.resolve():
        raise ValueError("refusing to modify the pinned upstream checkout directly")
    if (resolved / ".git").resolve() == (PINNED_UPSTREAM / ".git").resolve():
        raise ValueError("refusing to modify a worktree of the pinned upstream checkout")

    head = _pinned_head(resolved)
    if head != REVISION:
        raise ValueError(f"refusing unpinned revision {head!r}; expected {REVISION}")

    views_root = (resolved / VIEWS_REL).resolve()
    target = resolved / TARGET_REL
    if target.is_symlink():
        raise ValueError(f"refusing symlinked target: {TARGET_REL.as_posix()}")
    try:
        target.resolve().relative_to(views_root)
    except ValueError as error:
        raise ValueError(f"target escapes {VIEWS_REL.as_posix()}") from error
    if not target.is_file():
        raise ValueError(f"missing target source: {TARGET_REL.as_posix()}")

    before_bytes = target.read_bytes()
    before_sha256 = _sha256(before_bytes)
    if before_sha256 != ORIGINAL_SHA256:
        raise ValueError(
            "refusing unknown source: "
            f"{TARGET_REL.as_posix()} has sha256 {before_sha256}, "
            f"expected {ORIGINAL_SHA256}"
        )

    old_text = before_bytes.decode("utf-8")
    start = old_text.index('export function cellWidth(')
    end = old_text.index('\n}', start) + 2
    new_text = old_text[:start] + NEW_FUNCTION + old_text[end:]
    if new_text == old_text:
        raise ValueError("transform made no change")

    new_bytes = new_text.encode("utf-8")
    target.write_bytes(new_bytes)

    after_bytes = target.read_bytes()
    after_sha256 = _sha256(after_bytes)
    if after_bytes != new_bytes:
        raise ValueError("post-write verification failed")
    if after_sha256 != TRANSFORMED_SHA256:
        raise ValueError("post-write sha256 does not match checked transform output")

    return {
        "schema": "claude-bench-view-transform/1",
        "revision": REVISION,
        "transform": "cell-width-indexed-codepoint-scan",
        "summary": (
            "Replace per-code-point for-of iteration, closure allocation and "
            "Array.some calls in cellWidth with indexed codePointAt scan and "
            "indexed range-table checks."
        ),
        "target": TARGET_REL.as_posix(),
        "changed_files": [TARGET_REL.as_posix()],
        "before": {
            "sha256": before_sha256,
            "bytes": len(before_bytes),
            "lines": old_text.count("\n") + (0 if old_text.endswith("\n") else 1),
        },
        "after": {
            "sha256": after_sha256,
            "bytes": len(new_bytes),
            "lines": new_text.count("\n") + (0 if new_text.endswith("\n") else 1),
        },
        "tests_modified": [],
        "differential_scope": (
            "Pure cellWidth layout helper; target isolated differential over "
            "all width ranges, fixtures, ASCII/wide/zero-width/lone-surrogate "
            "strings and randomized inputs against the pinned original."
        ),
        "alias_safety": ALIAS_SAFETY,
        "checks": {
            "pinned_revision": head == REVISION,
            "pinned_target_sha256": before_sha256 == ORIGINAL_SHA256,
            "only_target_written": True,
            "post_write_sha256": after_sha256,
        },
    }
