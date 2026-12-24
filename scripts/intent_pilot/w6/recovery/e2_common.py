"""Shared constants and helpers for the W6 E2 recovery qualification."""

from __future__ import annotations

from hashlib import sha256
import json
from pathlib import Path
import re

HERE = Path(__file__).resolve().parent
PILOT_ROOT = HERE.parent.parent
RUST_BINARY = PILOT_ROOT / "rust" / "target" / "debug" / "intent-pilot"
RUST_LIB = PILOT_ROOT / "rust" / "src" / "lib.rs"
FIXTURE_PY = PILOT_ROOT / "fixture.py"
INDEX_HTML = PILOT_ROOT / "index.html"
COMPONENT_DIR = PILOT_ROOT / "components"
RESULTS_DIR = HERE / "results"
REPORT_PATH = RESULTS_DIR / "e2-report.json"

# Seeded markers are defined in source and deliberately seeded into synthetic
# HTTP responses / browser harness content.  Generated reports and artifacts
# must never contain these literals.
SECRET_MARKER = "E2_SECRET_7b1f9d2c4a6e"
CONTENT_MARKER = "E2_CONTENT_5a8e3f1b7c2d"
DRAFT_MARKER = "E2_DRAFT_4d9f2a6b1e7c"
MARKS = {
    "secret": SECRET_MARKER,
    "content": CONTENT_MARKER,
    "draft": DRAFT_MARKER,
}

SANITIZER_PATTERNS = [
    (SECRET_MARKER, "[redacted-secret-marker]"),
    (CONTENT_MARKER, "[redacted-content-marker]"),
    (DRAFT_MARKER, "[redacted-draft-marker]"),
]

W6_COMPONENT_PATHS = (
    "/components/message-list.js",
    "/components/message-list.css",
    "/components/channel-controls.css",
)
W6_API_PATHS = ("/history", "/events")


def digest_bytes(data: bytes) -> str:
    return "sha256:" + sha256(data).hexdigest()


def digest_json(value) -> str:
    encoded = json.dumps(value, sort_keys=True, separators=(",", ":")).encode()
    return digest_bytes(encoded)


def sanitize_text(text: str) -> str:
    """Remove seeded marker literals and obvious bearer-like values."""
    value = str(text)
    for marker, replacement in SANITIZER_PATTERNS:
        value = value.replace(marker, replacement)
    # Synthetic fixture has no real credentials; redact generic bearer tokens
    # if a fault message ever echoed headers.
    value = re.sub(r"(?i)bearer\s+[A-Za-z0-9._~+/=-]+", "Bearer [redacted]", value)
    return value


def sanitize_json(value):
    if isinstance(value, dict):
        return {sanitize_text(k): sanitize_json(v) for k, v in value.items()}
    if isinstance(value, list):
        return [sanitize_json(v) for v in value]
    if isinstance(value, tuple):
        return [sanitize_json(v) for v in value]
    if isinstance(value, str):
        return sanitize_text(value)
    return value


def seed_markers_present(text: str) -> list[str]:
    return [name for name, marker in MARKS.items() if marker in text]


def scan_artifacts(paths: list[Path]) -> dict:
    scanned = []
    found = []
    for path in paths:
        if path.is_file():
            files = [path]
        elif path.is_dir():
            files = sorted(p for p in path.rglob("*") if p.is_file())
        else:
            files = []
        for file in files:
            raw = file.read_bytes()
            try:
                text = raw.decode("utf-8", errors="replace")
            except Exception:
                text = ""
            try:
                display = str(file.relative_to(HERE))
            except ValueError:
                display = str(file)
            found_markers = seed_markers_present(text)
            if found_markers:
                found.append({"file": display, "markers": found_markers})
            scanned.append({
                "file": display,
                "bytes": len(raw),
                "sha256": sha256(raw).hexdigest(),
            })
    return {"scanned": scanned, "found": found, "passed": not found}


def classify_http_state(status: int | None, timeout: bool = False, connection_error: bool = False) -> str:
    if timeout or connection_error:
        return "unavailable"
    if status in (401, 403):
        return "denied"
    if status == 429:
        return "throttled"
    if status is not None and status >= 500:
        return "unavailable"
    return "other"


def _full_chromium_executable() -> Path | None:
    roots = [Path.home() / ".cache" / "ms-playwright"]
    candidates = []
    for root in roots:
        if not root.exists():
            continue
        for pattern in ("chromium-*/chrome-linux64/chrome", "chromium-*/chrome-linux/chrome"):
            candidates.extend(root.glob(pattern))
    if not candidates:
        return None
    return sorted(candidates)[-1]


def launch_browser(playwright, name: str, *, bfcache: bool = False):
    """Launch a real browser.  bfcache uses the full Chromium binary because
    Playwright's default Chromium args disable the back/forward cache."""
    if name == "firefox":
        return playwright.firefox.launch()
    if name != "chromium":
        raise ValueError(f"unknown browser: {name}")
    exe = _full_chromium_executable()
    if exe is not None:
        kwargs = {"executable_path": str(exe), "args": ["--no-sandbox"]}
        if bfcache:
            kwargs["ignore_default_args"] = ["--disable-back-forward-cache"]
        return playwright.chromium.launch(**kwargs)
    return playwright.chromium.launch()


def browser_label(browser, name: str, *, bfcache: bool = False) -> str:
    suffix = "+bfcache-enabled" if bfcache else ""
    return f"{name}-{browser.version}{suffix}"


def snapshot_expected():
    """Oracle snapshots for the unmodified W6 fixture workflow."""
    def row(row_id, revision=1, text_suffix=""):
        text = f"a-{row_id}" if text_suffix == "" else text_suffix
        return {"id": row_id, "revision": revision, "author": "Ada", "text": text}

    def snapshot(channel, ids, seq=0, edited=False):
        rows = []
        for row_id in ids:
            if edited and row_id == 3:
                rows.append({"id": 3, "revision": 2, "author": "Ada", "text": f"{channel}-3-edited"})
            else:
                rows.append({"id": row_id, "revision": 1, "author": "Ada", "text": f"{channel}-{row_id}"})
        return {
            "tenant": "demo",
            "channel": channel,
            "seq": seq,
            "rows": rows,
            "next": "older" if ids == [3, 4] else None,
        }

    return [
        snapshot("a", [3, 4]),
        snapshot("a", [1, 2, 3, 4]),
        snapshot("a", [1, 2, 3, 5], seq=3, edited=True),
        snapshot("b", [3, 4]),
        snapshot("a", [1, 2, 3, 5], seq=3, edited=True),
    ]
