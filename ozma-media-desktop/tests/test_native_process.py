# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
from __future__ import annotations

import json
import os
from pathlib import Path
import queue
import subprocess
import sys
import tempfile
import time
import unittest
from unittest import mock

from tests.support import (
    DESKTOP_ROOT,
    TEST_TOKEN,
    events_named,
    make_fake_native,
    make_token_file,
)

sys.path.insert(0, str(DESKTOP_ROOT))

from ozma_media_desktop.app import format_time, parse_position_ms, parse_stream_index  # noqa: E402
from ozma_media_desktop import native_process  # noqa: E402
from ozma_media_desktop.cli import build_parser  # noqa: E402
from ozma_media_desktop.native_process import (  # noqa: E402
    NativeBackend,
    NativeConfig,
    NativeConfigError,
    parse_status_block,
    parse_tracks_payload,
    resolve_native_bin,
    validate_base_url,
    validate_token_file,
)


class PositionParsingTest(unittest.TestCase):
    def test_seconds_and_clock_formats(self):
        self.assertEqual(parse_position_ms("0"), 0)
        self.assertEqual(parse_position_ms("42"), 42000)
        self.assertEqual(parse_position_ms("12.5"), 12500)
        self.assertEqual(parse_position_ms("1:30"), 90000)
        self.assertEqual(parse_position_ms("01:02:03.5"), 3723500)
        self.assertEqual(parse_position_ms("  0:05  "), 5000)

    def test_invalid_positions_rejected(self):
        for bad in ("", " ", "-1", "abc", "1:60", "1:2:3:4", "nan", "inf", "1:-2", "0:60:00"):
            with self.subTest(bad=bad):
                with self.assertRaises(ValueError):
                    parse_position_ms(bad)

    def test_format_time(self):
        self.assertEqual(format_time(0), "00:00")
        self.assertEqual(format_time(65_000), "01:05")
        self.assertEqual(format_time(3_661_000), "1:01:01")
        self.assertEqual(format_time(-1), "--:--")

    def test_stream_index_parsing(self):
        self.assertIsNone(parse_stream_index(""))
        self.assertIsNone(parse_stream_index("   "))
        self.assertEqual(parse_stream_index("0"), 0)
        self.assertEqual(parse_stream_index(" 3 "), 3)
        self.assertEqual(parse_stream_index("100000"), 100000)
        for bad in ("-1", "1.5", "abc", "+2", "100001", "١٢"):
            with self.subTest(bad=bad):
                with self.assertRaises(ValueError):
                    parse_stream_index(bad)


class ConfigSecurityTest(unittest.TestCase):
    def test_private_token_file_and_no_secret_in_arguments_or_env(self):
        with tempfile.TemporaryDirectory(prefix="ozma-desktop-cfg-") as tmp:
            tmp_path = Path(tmp)
            fake = make_fake_native(tmp_path)
            token = make_token_file(tmp_path, TEST_TOKEN, 0o600)
            config = NativeConfig(
                native_bin=str(fake),
                base_url="http://127.0.0.1:7382",
                token_file=str(token),
                state_dir=str(tmp_path / "state"),
                destination="desktop-test",
                mpv="mpv",
                headless=True,
            )
            config.validate()
            args = config.global_args()
            self.assertIn("--token-file", args)
            self.assertEqual(args[args.index("--token-file") + 1], str(token))
            self.assertNotIn(TEST_TOKEN, " ".join(args))
            self.assertNotIn("--token", args)
            self.assertIn("--json", args)
            self.assertIn("--headless", args)
            self.assertEqual(args[args.index("--destination") + 1], "desktop-test")
            old = os.environ.get("OZMA_MEDIA_TOKEN")
            os.environ["OZMA_MEDIA_TOKEN"] = TEST_TOKEN
            os.environ["OZMA_MEDIA_TOKEN_FILE"] = str(token)
            os.environ["OZMA_MEDIA_URL"] = "https://evil.invalid"
            try:
                env = config.child_env()
            finally:
                if old is None:
                    os.environ.pop("OZMA_MEDIA_TOKEN", None)
                else:
                    os.environ["OZMA_MEDIA_TOKEN"] = old
                os.environ.pop("OZMA_MEDIA_TOKEN_FILE", None)
                os.environ.pop("OZMA_MEDIA_URL", None)
            self.assertNotIn("OZMA_MEDIA_TOKEN", env)
            self.assertNotIn("OZMA_MEDIA_TOKEN_FILE", env)
            self.assertNotIn("OZMA_MEDIA_URL", env)
            self.assertNotIn(TEST_TOKEN, "\n".join(f"{k}={v}" for k, v in env.items() if k.startswith("OZMA_MEDIA")))

    def test_insecure_or_invalid_token_files_rejected(self):
        with tempfile.TemporaryDirectory(prefix="ozma-desktop-token-") as tmp:
            tmp_path = Path(tmp)
            for mode in (0o644, 0o640, 0o660, 0o604):
                path = tmp_path / f"token-{mode:o}"
                path.write_text(TEST_TOKEN + "\n", encoding="utf-8")
                path.chmod(mode)
                with self.subTest(mode=oct(mode)):
                    with self.assertRaises(NativeConfigError) as ctx:
                        validate_token_file(str(path))
                    self.assertIn("chmod 600", str(ctx.exception))
                    self.assertNotIn(TEST_TOKEN, str(ctx.exception))
            empty = tmp_path / "empty"
            empty.write_text("", encoding="utf-8")
            empty.chmod(0o600)
            with self.assertRaises(NativeConfigError):
                validate_token_file(str(empty))
            with self.assertRaises(NativeConfigError):
                validate_token_file(str(tmp_path))
            with self.assertRaises(NativeConfigError):
                validate_token_file(str(tmp_path / "missing"))

    def test_base_url_validation(self):
        for good in ("http://127.0.0.1:7382", "https://media.example.test", "http://localhost:1/"):
            with self.subTest(good=good):
                validate_base_url(good)
        for bad in (
            "",
            "ftp://127.0.0.1",
            "http://user:pass@127.0.0.1",
            "http://127.0.0.1/?x=1",
            "http://127.0.0.1/#frag",
            "http://127.0.0.1/prefix",
            "http://",
            "http://127.0.0.1:99999",
            "http://127.0.0.1 /x",
            "http://media.example.test",
            "http://192.168.1.20:17480",
        ):
            with self.subTest(bad=bad):
                with self.assertRaises(NativeConfigError):
                    validate_base_url(bad)

    def test_native_binary_fallback_prefers_release_then_debug(self):
        with tempfile.TemporaryDirectory(prefix="ozma-desktop-bin-") as tmp:
            fake_repo = Path(tmp)
            release = fake_repo / "ozma-media-native" / "target" / "release" / "ozma-media-native"
            debug = fake_repo / "ozma-media-native" / "target" / "debug" / "ozma-media-native"
            for path in (release, debug):
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text("#!/bin/sh\n", encoding="utf-8")
                path.chmod(0o755)
            with mock.patch.object(native_process, "APP_REPO_PARENT", fake_repo), \
                 mock.patch.object(native_process.shutil, "which", return_value=None), \
                 mock.patch.dict(os.environ, {}, clear=False):
                os.environ.pop("OZMA_MEDIA_NATIVE_BIN", None)
                self.assertEqual(resolve_native_bin(), str(release))
                release.unlink()
                self.assertEqual(resolve_native_bin(), str(debug))
                debug.chmod(0o644)
                self.assertIsNone(resolve_native_bin())
                explicit = fake_repo / "explicit-native"
                explicit.write_text("#!/bin/sh\n", encoding="utf-8")
                explicit.chmod(0o755)
                self.assertEqual(resolve_native_bin(str(explicit)), str(explicit))
                self.assertIsNone(resolve_native_bin(str(fake_repo / "missing")))

    def test_cli_has_no_token_value_option_and_rejects_insecure_file(self):
        options = {option for action in build_parser()._actions for option in action.option_strings}
        self.assertNotIn("--token", options)
        with tempfile.TemporaryDirectory(prefix="ozma-desktop-cli-") as tmp:
            tmp_path = Path(tmp)
            token = make_token_file(tmp_path, TEST_TOKEN, 0o644)
            env = {"PYTHONPATH": str(DESKTOP_ROOT), "PATH": "/usr/bin:/bin"}
            proc = subprocess.run(
                [
                    sys.executable,
                    "-m",
                    "ozma_media_desktop",
                    "--check",
                    "--base-url",
                    "http://127.0.0.1:7382",
                    "--token-file",
                    str(token),
                ],
                cwd=DESKTOP_ROOT,
                env=env,
                capture_output=True,
                text=True,
                timeout=30,
            )
            self.assertEqual(proc.returncode, 2)
            self.assertIn("insecure mode", proc.stderr)
            self.assertNotIn(TEST_TOKEN, proc.stdout + proc.stderr)
            # Valid --check with config reports config_checked without echoing secrets.
            token.chmod(0o600)
            proc = subprocess.run(
                [
                    sys.executable,
                    "-m",
                    "ozma_media_desktop",
                    "--check",
                    "--base-url",
                    "http://127.0.0.1:7382",
                    "--token-file",
                    str(token),
                ],
                cwd=DESKTOP_ROOT,
                env=env,
                capture_output=True,
                text=True,
                timeout=30,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertIn('"config_checked": true', proc.stdout)
            self.assertNotIn(TEST_TOKEN, proc.stdout + proc.stderr)


class StatusParsingTest(unittest.TestCase):
    def test_parse_full_status_block(self):
        lines = [
            "state: playing",
            "position_ms: 1250 duration_ms: 8000",
            "media: offer_id=offer:clip1 work_id=movie:tmdb:123 edition_id=ozma-local:clip1 source=clip1",
            "transport: encoder_id=direct destination_id=local owner_id=owner-1 mpv_pid=4242",
            "lease: active generation=2 next_sequence=5 server_state=playing session=lease-2 error=-",
            "intent: playing (2) generation=2 sequence=3 bound=true",
            "hls_session_id: hls-abc",
            "warning: saved progress unavailable",
        ]
        status = parse_status_block(lines)
        self.assertTrue(status.connected)
        self.assertEqual(status.state, "playing")
        self.assertEqual(status.position_ms, 1250)
        self.assertEqual(status.duration_ms, 8000)
        self.assertEqual(status.offer_id, "offer:clip1")
        self.assertEqual(status.work_id, "movie:tmdb:123")
        self.assertEqual(status.edition_id, "ozma-local:clip1")
        self.assertEqual(status.encoder_id, "direct")
        self.assertEqual(status.destination_id, "local")
        self.assertEqual(status.lease_state, "active")
        self.assertEqual(status.lease_generation, 2)
        self.assertEqual(status.lease_next_sequence, 5)
        self.assertEqual(status.lease_session_id, "lease-2")
        self.assertEqual(status.intent_state_name, "playing")
        self.assertEqual(status.intent_state, 2)
        self.assertTrue(status.intent_bound)
        self.assertEqual(status.hls_session_id, "hls-abc")
        self.assertEqual(status.warnings, ("saved progress unavailable",))
        self.assertEqual(status.errors, ())

    def test_parse_idle_and_errors(self):
        idle = parse_status_block(["state: idle"])
        self.assertEqual(idle.state, "idle")
        self.assertEqual(idle.intent_state_name, "")
        errored = parse_status_block(["error: reconcile failed", "state: paused", "position_ms: 5 duration_ms: 9"])
        self.assertEqual(errored.state, "paused")
        self.assertEqual(errored.errors, ("reconcile failed",))
        self.assertEqual(errored.position_ms, 5)


class TracksParsingTest(unittest.TestCase):
    def test_valid_tracks_payload_and_burn_in_support(self):
        payload = {
            "offer_id": "offer:clip1",
            "source_revision": "r1",
            "container": "mp4",
            "video_codec": "h264",
            "audio_tracks": [{
                "stream_index": 1, "codec": "aac", "language": "eng",
                "channels": 2, "channel_layout": "stereo", "default": True,
            }],
            "subtitle_tracks": [
                {
                    "stream_index": 3, "codec": "subrip", "kind": "text",
                    "language": "eng", "role": "main", "forced": False,
                    "hearing_impaired": True, "hls_burn_in_supported": True,
                    "hls_burn_in_reason": None,
                },
                {
                    "stream_index": 4, "codec": "hdmv_pgs_subtitle", "kind": "image",
                    "language": "fra", "hls_burn_in_supported": False,
                    "hls_burn_in_reason": "HLS subtitle burn-in requires verified SDR video.",
                },
            ],
        }
        tracks = parse_tracks_payload(payload, expected_offer_id="offer:clip1")
        self.assertEqual(tracks.offer_id, "offer:clip1")
        self.assertEqual(tracks.audio_tracks[0].stream_index, 1)
        self.assertTrue(tracks.audio_tracks[0].default)
        self.assertEqual([t.stream_index for t in tracks.subtitle_tracks], [3, 4])
        self.assertTrue(tracks.subtitle_tracks[0].hls_burn_in_supported)
        self.assertTrue(tracks.subtitle_tracks[0].hearing_impaired)
        self.assertFalse(tracks.subtitle_tracks[1].hls_burn_in_supported)
        self.assertIn("SDR", tracks.subtitle_tracks[1].burn_in_reason_display)

    def test_tracks_payload_rejects_mismatch_and_invalid_tracks(self):
        base = {"offer_id": "offer:a", "audio_tracks": [], "subtitle_tracks": []}
        with self.assertRaises(ValueError) as ctx:
            parse_tracks_payload(base, expected_offer_id="offer:b")
        self.assertIn("does not match", str(ctx.exception))
        with self.assertRaises(ValueError):
            parse_tracks_payload({"offer_id": None, "audio_tracks": [], "subtitle_tracks": []})
        bad_payloads = [
            {"offer_id": "offer:a", "audio_tracks": [{"stream_index": True}], "subtitle_tracks": []},
            {"offer_id": "offer:a", "audio_tracks": [{"stream_index": -1}], "subtitle_tracks": []},
            {"offer_id": "offer:a", "audio_tracks": [], "subtitle_tracks": [{"stream_index": 2}, {"stream_index": 2}]},
            {"offer_id": "offer:a", "audio_tracks": "nope", "subtitle_tracks": []},
        ]
        for payload in bad_payloads:
            with self.subTest(payload=payload):
                with self.assertRaises(ValueError):
                    parse_tracks_payload(payload)


class BackendProcessTest(unittest.TestCase):
    def _backend(self, tmp: Path, **env_overrides):
        fake = make_fake_native(tmp)
        token = make_token_file(tmp, TEST_TOKEN)
        log = tmp / "native.log"
        saved = {}
        for key, value in {"FAKE_NATIVE_LOG": str(log), **env_overrides}.items():
            saved[key] = os.environ.get(key)
            os.environ[key] = value
        def restore():
            for key, value in saved.items():
                if value is None:
                    os.environ.pop(key, None)
                else:
                    os.environ[key] = value
        self.addCleanup(restore)
        config = NativeConfig(
            native_bin=str(fake),
            base_url="http://127.0.0.1:7382",
            token_file=str(token),
            state_dir=str(tmp / "state"),
            headless=True,
        )
        backend = NativeBackend(config)
        return backend, log

    def _wait_event(self, backend: NativeBackend, predicate, timeout: float = 8.0, seen=None):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            try:
                event = backend.events.get(timeout=0.1)
            except queue.Empty:
                continue
            if seen is not None:
                seen.append(event)
            if predicate(event):
                return event
        raise AssertionError(f"timed out waiting for event; seen={seen}")

    def test_repl_commands_observed_status_and_shutdown(self):
        with tempfile.TemporaryDirectory(prefix="ozma-desktop-backend-") as tmp:
            backend, log = self._backend(Path(tmp))
            backend.start()
            seen = []
            self._wait_event(backend, lambda e: e["type"] == "repl_state" and e["state"] == "connected", seen=seen)
            backend.request_status()
            idle = self._wait_event(
                backend, lambda e: e["type"] == "status" and e["status"].state == "idle", seen=seen
            )
            self.assertTrue(idle["status"].connected)

            backend.submit_control("media.play", "play movie:tmdb:123 --edition ozma-local:extended", "play")
            result = self._wait_event(backend, lambda e: e["type"] == "command_result", seen=seen)
            self.assertTrue(result["ok"], result)
            self.assertEqual(result["task_id"], "media.play")
            playing = self._wait_event(
                backend, lambda e: e["type"] == "status" and e["status"].state == "playing", seen=seen
            )
            self.assertEqual(playing["status"].edition_id, "ozma-local:extended")
            self.assertEqual(playing["status"].offer_id, "offer:extended")

            backend.submit_control("media.pause", "pause", "pause")
            result = self._wait_event(backend, lambda e: e["type"] == "command_result", seen=seen)
            self.assertTrue(result["ok"], result)
            self._wait_event(backend, lambda e: e["type"] == "status" and e["status"].state == "paused", seen=seen)

            # A failing command is reported as an error and never confirms state.
            backend.submit_control("media.seek", "seek -1", "seek")
            result = self._wait_event(backend, lambda e: e["type"] == "command_result", seen=seen)
            self.assertFalse(result["ok"])
            self.assertIn("non-negative", result["message"])
            self._wait_event(
                backend, lambda e: e["type"] == "status" and e["status"].state == "paused", seen=seen
            )

            backend.shutdown()
            self.assertTrue(backend.wait_shutdown(10.0))
            invocation = events_named(log, "invoke")[0]
            self.assertNotIn(TEST_TOKEN, json.dumps(invocation))
            self.assertFalse(invocation["has_token_env"])
            completed = events_named(log, "quit")
            self.assertEqual(len(completed), 1)
            self.assertIsNotNone(backend.repl._proc)
            self.assertIsNotNone(backend.repl._proc.poll())


    def test_tracks_worker_and_explicit_owner_reconnect_after_exit(self):
        with tempfile.TemporaryDirectory(prefix="ozma-desktop-tracks-") as tmp:
            backend, log = self._backend(Path(tmp), FAKE_NATIVE_CRASH_ON="pause")
            backend.start()
            seen = []
            self._wait_event(backend, lambda e: e["type"] == "repl_state" and e["state"] == "connected", seen=seen)
            backend.submit_tracks("offer:clip1", "tracks-1")
            result = self._wait_event(
                backend,
                lambda e: e["type"] == "catalog_result" and e.get("action") == "tracks" and e.get("request_id") == "tracks-1",
                seen=seen,
            )
            self.assertTrue(result["ok"], result)
            self.assertEqual(result["data"]["offer_id"], "offer:clip1")
            self.assertEqual([t["stream_index"] for t in result["data"]["audio_tracks"]], [1, 2])
            tracks_invokes = [e for e in events_named(log, "invoke") if "tracks" in e.get("argv", [])]
            self.assertEqual(len(tracks_invokes), 1)
            argv = tracks_invokes[0]["argv"]
            self.assertEqual(argv[argv.index("tracks") + 1], "offer:clip1")
            self.assertIn("--json", argv)

            # An explicit reconnect is refused while the owner still lives.
            old_proc = backend.repl._proc
            self.assertFalse(backend.reconnect_owner())

            # Trigger the simulated owner exit, then reconnect explicitly.
            backend.submit_control("media.pause", "pause", "pause")
            self._wait_event(
                backend,
                lambda e: e["type"] == "repl_state" and e["state"] == "disconnected",
                seen=seen,
            )
            self.assertTrue(backend.reconnect_owner())
            self._wait_event(
                backend,
                lambda e: e["type"] == "repl_state" and e["state"] == "connected",
                seen=seen,
            )
            new_proc = backend.repl._proc
            self.assertIsNot(old_proc, new_proc)
            self.assertIsNotNone(old_proc.poll())
            self.assertIsNone(new_proc.poll())
            self.assertEqual(events_named(log, "play"), [])

            backend.shutdown()
            self.assertTrue(backend.wait_shutdown(10.0))
            self.assertIsNotNone(new_proc.poll())


if __name__ == "__main__":
    unittest.main()
