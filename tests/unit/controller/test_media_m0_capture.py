from __future__ import annotations

import importlib.util
import sys
from pathlib import Path

import pytest


CAPTURE_PATH = Path(__file__).resolve().parents[3] / "docs/media-migration/m0/capture.py"


@pytest.fixture(scope="module")
def capture():
    spec = importlib.util.spec_from_file_location("media_m0_capture", CAPTURE_PATH)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def _case(doc, case_id):
    return next(case for case in doc["cases"] if case["id"] == case_id)


def test_jellyfin_catalog_sync_probes_viewer_identity_before_paging(capture):
    doc = capture.capture_jellyfin_catalog_sync()
    assert doc["all_requests_read_only"] is True
    assert doc["all_requests_viewer_scoped"] is True

    full = _case(doc, "jellyfin.full-scan-paged-viewer-scope")
    assert [row["path"] for row in full["requests"]] == ["/Users/Me", "/Items", "/Items"]
    assert full["requests"][0]["query"] == []
    assert [
        dict(row["query"])["StartIndex"] for row in full["requests"][1:]
    ] == ["0", "1"]
    assert all(
        dict(row["query"])["UserId"] == "fixture-user"
        for row in full["requests"][1:]
    )

    delta = _case(doc, "jellyfin.incremental-overlap-updates-one-item")
    assert [row["path"] for row in delta["requests"]] == ["/Users/Me", "/Items"]
    assert "MinDateLastSaved" in dict(delta["requests"][1]["query"])

    partial = _case(doc, "jellyfin.failed-partial-snapshot-is-not-published")
    assert [row["path"] for row in partial["requests"]] == [
        "/Users/Me", "/Items", "/Items",
    ]
    assert partial["result"]["error"] == "Jellyfin catalog returned HTTP 503."

    changed_total = _case(doc, "jellyfin.changed-page-total-is-not-published")
    assert [row["path"] for row in changed_total["requests"]] == [
        "/Users/Me", "/Items", "/Items",
    ]
    assert changed_total["result"]["error"] == (
        "Jellyfin catalog changed during the paged snapshot."
    )

    malformed = _case(
        doc, "jellyfin.malformed-page-is-sanitized-and-preserves-unknown-catalog",
    )
    assert [row["path"] for row in malformed["requests"]] == ["/Users/Me", "/Items"]
    assert malformed["result"]["error"] == "Jellyfin catalog page is not valid JSON."

    rejected = _case(doc, "jellyfin.credential-rejection-preserves-unknown-catalog")
    assert [row["path"] for row in rejected["requests"]] == ["/Users/Me"]


def test_check_reports_stale_fixture_without_writing(capture, monkeypatch, tmp_path, capsys):
    fixture = tmp_path / "jellyfin-sync.json"
    fixture.write_text("old\n", encoding="utf-8")
    monkeypatch.setattr(capture, "OUT", tmp_path)
    monkeypatch.setattr(capture, "render", lambda: {"jellyfin-sync.json": "new\n"})
    monkeypatch.setattr(sys, "argv", ["capture.py", "--check"])

    assert capture.main() == 1
    assert capsys.readouterr().out.strip() == "stale: jellyfin-sync.json"
    assert fixture.read_text(encoding="utf-8") == "old\n"
    assert sorted(path.name for path in tmp_path.iterdir()) == ["jellyfin-sync.json"]
