"""Unit tests for the Discord desktop measurement helpers (no app launch)."""

from __future__ import annotations

import json
import sys
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parent))
import measure_desktop as md


def test_parse_smaps_rollup_reads_kb_fields():
    text = (
        "00400000-7fff0000 ---p 00000000 00:00 0 [rollup]\n"
        "Rss:             1115764 kB\n"
        "Pss:              694402 kB\n"
        "Pss_Anon:         415104 kB\n"
        "Pss_File:         264038 kB\n"
        "Pss_Shmem:         15300 kB\n"
    )
    parsed = md.parse_smaps_rollup(text)
    assert parsed == {
        "rss_kb": 1115764,
        "pss_kb": 694402,
        "pss_anon_kb": 415104,
        "pss_file_kb": 264038,
        "pss_shmem_kb": 15300,
    }


def test_classify_role_distinguishes_electron_processes():
    base = "/tmp/run-1/xdg/discord/app-1.0.177/Discord"
    assert md.classify_role(f"{base}\x00--no-sandbox") == "browser"
    assert md.classify_role(f"{base}\x00--type=zygote\x00--no-sandbox") == "zygote"
    assert md.classify_role(f"{base}\x00--type=renderer\x00--lang=en-US") == "renderer"
    assert (
        md.classify_role(f"{base}\x00--type=gpu-process\x00--no-sandbox")
        == "gpu-process"
    )
    assert (
        md.classify_role(
            f"{base}\x00--type=utility\x00--utility-sub-type=network.mojom.NetworkService"
        )
        == "utility:network"
    )
    crashpad = (
        "/tmp/run-1/xdg/discord/app-1.0.177/chrome_crashpad_handler\x00--monitor-self"
    )
    assert md.classify_role(crashpad) == "crashpad"


def test_read_ppid_handles_comm_with_spaces_and_parens():
    assert md.read_ppid("123 (Discord Helper (x)) S 45 1 1 0 -1") == 45
    assert md.read_ppid("malformed") == 0


def test_extract_key_lines_selects_expected_lines_only():
    log = (
        "Discord 1.0.177\n"
        "noise line\n"
        "09:36:44.085 › [useAuthWebsocket] [806ms] handshake complete awaiting remote auth.\n"
        "|  renderer-first-paint: 2122.75\n"
        "09:36:32.067 › [DatabaseManager] active user changed (now: undefined, was: null)"
    )
    lines = md.extract_key_lines(log)
    texts = [entry["text"] for entry in lines]
    assert "Discord 1.0.177" in texts
    assert any("handshake complete awaiting remote auth" in text for text in texts)
    assert any("renderer-first-paint:" in text for text in texts)
    assert any("active user changed" in text for text in texts)
    assert all("noise line" != text for text in texts)
    assert [entry["line"] for entry in lines] == sorted(
        entry["line"] for entry in lines
    )


def test_parse_timing_marks_keeps_latest_value():
    log = (
        "|  renderer-first-paint:                           2122.75\n"
        "|  renderer-first-contentful-paint:                2622.75 (500.00)\n"
        "|  renderer-first-paint:                           2500.00\n"
        "|  unrelated:                                      1.00"
    )
    marks = md.parse_timing_marks(log)
    assert marks == {
        "renderer-first-paint": 2500.0,
        "renderer-first-contentful-paint": 2622.75,
    }


def test_compute_medians_across_runs():
    def sample(at_s, pss, rss, anon, file, count):
        return {
            "at_s": at_s,
            "process_count": count,
            "pss_kb": pss,
            "rss_kb": rss,
            "pss_anon_kb": anon,
            "pss_file_kb": file,
        }

    runs = [
        {
            "readiness": {"elapsed_since_launch_s": 10.0},
            "samples": [
                sample(5, 100, 200, 50, 40, 8),
                sample(30, 90, 190, 45, 40, 8),
            ],
        },
        {
            "readiness": {"elapsed_since_launch_s": 14.0},
            "samples": [
                sample(5, 300, 400, 150, 40, 10),
                sample(30, 270, 370, 135, 40, 10),
            ],
        },
        {
            "readiness": {"elapsed_since_launch_s": 12.0},
            "samples": [
                sample(5, 200, 300, 100, 40, 9),
                sample(30, 180, 280, 90, 40, 9),
            ],
        },
    ]
    medians = md.compute_medians(runs)
    assert medians["readiness_since_launch_s"] == 12.0
    assert medians["5"] == {
        "runs": 3,
        "process_count": 9,
        "pss_kb": 200.0,
        "rss_kb": 300.0,
        "pss_anon_kb": 100.0,
        "pss_file_kb": 40.0,
        "pss_mib": 0.2,
        "rss_mib": 0.29,
        "pss_anon_mib": 0.1,
        "pss_file_mib": 0.04,
    }
    assert medians["30"]["pss_kb"] == 180.0
    assert medians["10"]["runs"] == 0
    assert medians["10"]["pss_kb"] is None


def test_prepare_isolated_run_copies_seed_and_cleans_volatile_state(tmp_path):
    seed_config = tmp_path / "seed-config"
    seed_home = tmp_path / "seed-home"
    discord_dir = seed_config / "discord"
    app_dir = discord_dir / "app-1.0.177"
    app_dir.mkdir(parents=True)
    (app_dir / "Discord").write_bytes(b"binary")
    (discord_dir / "settings.json").write_text('{"BACKGROUND_COLOR":"#121214"}')
    (discord_dir / "install-state").mkdir()
    (discord_dir / "install-state" / "app.toml").write_text('next = "1.0.177"\n')
    (discord_dir / "Cookies").write_text("session")
    (discord_dir / "SingletonLock").symlink_to("old-host-1")
    (discord_dir / "logs").mkdir()
    (discord_dir / "logs" / "x.log").write_text("old log")
    (discord_dir / "Cache").mkdir()
    (seed_home / ".cache").mkdir(parents=True)
    (seed_home / ".cache" / "fontconfig").write_text("cache")

    run_dir = md.prepare_isolated_run(tmp_path / "runs", 2, seed_config, seed_home)
    copied = run_dir / "xdg" / "discord"
    assert run_dir.name == "run-2"
    assert (copied / "app-1.0.177" / "Discord").read_bytes() == b"binary"
    assert (copied / "settings.json").is_file()
    assert (copied / "install-state" / "app.toml").is_file()
    assert (run_dir / "home" / ".cache" / "fontconfig").is_file()
    for removed in ("Cookies", "SingletonLock", "logs", "Cache"):
        assert not (copied / removed).exists()
    assert (run_dir / "run").stat().st_mode & 0o777 == 0o700
    # Seed originals are untouched.
    assert (discord_dir / "Cookies").read_text() == "session"
    assert (discord_dir / "logs" / "x.log").is_file()


def test_missing_app_dir_has_no_processes(tmp_path):
    sample = md.sample_process_tree(tmp_path / "does-not-exist")
    assert sample["process_count"] == 0
    assert sample["pss_kb"] == 0


def test_generated_report_if_present_has_required_contract():
    report_path = Path(__file__).resolve().parent / "results" / "desktop_report.json"
    if not report_path.is_file():
        pytest.skip("desktop_report.json not generated yet")
    report = json.loads(report_path.read_text())
    assert report["measurement"]["runs_requested"] == 3
    assert report["measurement"]["runs_completed"] == 3
    assert report["unauthenticated"]["account_signed_in"] is False
    assert report["unauthenticated"]["credentials_used"] is False
    assert "remote_auth_is_unauthenticated" in report["unauthenticated"]
    assert len(report["runs"]) == 3
    for run in report["runs"]:
        assert run["readiness"]["elapsed_since_launch_s"] is not None
        assert [s["at_s"] for s in run["samples"]] == [5, 10, 20, 30]
        assert run["kill"]["clean"] is True
        assert run["kill"]["lingering_pids"] == []
        assert run["app_binary_sha256_matches_package"] is True
        sample = run["samples"][0]
        for key in ("process_count", "pss_kb", "rss_kb", "pss_anon_kb", "pss_file_kb"):
            assert isinstance(sample[key], int)
    for anchor in ("5", "10", "20", "30"):
        assert report["medians"][anchor]["runs"] == 3
    assert report["summary"]["all_kills_clean"] is True
    assert report["package"]["version"] == "1.0.177"
