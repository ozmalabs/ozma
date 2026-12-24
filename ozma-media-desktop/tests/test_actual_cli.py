# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""End-to-end GUI test with the real Rust ozma-media-native CLI.

The controller is a temporary loopback fake in ``tests/fake_controller.py``;
the media is a locally generated synthetic MP4 played by real headless mpv
through the native CLI. No live providers or external URLs are used.
"""
from __future__ import annotations

import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time
import tkinter as tk
import unittest

from tests.support import (
    DESKTOP_ROOT,
    REAL_NATIVE,
    TEST_TOKEN,
    make_token_file,
    wait_until,
)

sys.path.insert(0, str(DESKTOP_ROOT))

from tests.fake_controller import (  # noqa: E402
    EDITION_EXTENDED,
    OFFER_EXTENDED,
    FakeController,
)
from ozma_media_desktop.app import MediaDesktopApp  # noqa: E402
from ozma_media_desktop.declarations import load_declarations  # noqa: E402
from ozma_media_desktop.native_process import NativeBackend, NativeConfig  # noqa: E402
from ozma_media_desktop.widget_ir import export_document  # noqa: E402

TOOLS_AVAILABLE = bool(shutil.which("ffmpeg") and shutil.which("mpv"))
NATIVE_AVAILABLE = REAL_NATIVE.is_file() and os.access(REAL_NATIVE, os.X_OK)


def _tk_available() -> bool:
    try:
        root = tk.Tk()
    except tk.TclError:
        return False
    root.destroy()
    return True


@unittest.skipUnless(TOOLS_AVAILABLE, "ffmpeg and mpv are required for the actual CLI test")
@unittest.skipUnless(NATIVE_AVAILABLE, f"actual native binary not found at {REAL_NATIVE}")
@unittest.skipUnless(_tk_available(), "Tk display is unavailable (run under xvfb-run)")
class ActualNativeCliTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.media_dir = Path(tempfile.mkdtemp(prefix="ozma-desktop-actual-media-"))
        cls.clip_path = cls.media_dir / "clip.mp4"
        status = subprocess.run(
            [
                "ffmpeg", "-hide_banner", "-loglevel", "error", "-y",
                "-f", "lavfi", "-i", "testsrc=size=320x180:rate=25",
                "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000",
                "-t", "5",
                "-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p",
                "-c:a", "aac", "-shortest", "-movflags", "+faststart",
                str(cls.clip_path),
            ],
            capture_output=True,
            text=True,
            timeout=60,
        )
        if status.returncode != 0 or not cls.clip_path.is_file():
            shutil.rmtree(cls.media_dir, ignore_errors=True)
            raise unittest.SkipTest(f"ffmpeg could not generate synthetic clip: {status.stderr[-300:]}")
        cls.clip_bytes = cls.clip_path.read_bytes()

    @classmethod
    def tearDownClass(cls):
        shutil.rmtree(cls.media_dir, ignore_errors=True)

    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="ozma-desktop-actual-"))
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.token = make_token_file(self.tmp, TEST_TOKEN, 0o600)
        self.controller = FakeController(TEST_TOKEN, self.clip_bytes, duration_ms=5000).start()
        self.addCleanup(self.controller.close)
        self._saved_env = {}
        for key in ("OZMA_MEDIA_TOKEN",):
            self._saved_env[key] = os.environ.get(key)
            os.environ[key] = "must-be-stripped"
        self.addCleanup(self._restore_env)

        self.declarations = load_declarations()
        self.document = export_document(self.declarations)
        config = NativeConfig(
            native_bin=str(REAL_NATIVE),
            base_url=self.controller.base_url,
            token_file=str(self.token),
            state_dir=str(self.tmp / "state"),
            destination="local",
            headless=True,
        )
        self.backend = NativeBackend(config)
        self.root = tk.Tk()
        self.app = MediaDesktopApp(
            self.root,
            self.declarations,
            self.document["widgets"],
            self.backend,
            controller_label=config.base_url,
        )
        self.addCleanup(self._cleanup_gui)
        self.backend.start()

    def _restore_env(self):
        for key, value in self._saved_env.items():
            if value is None:
                os.environ.pop(key, None)
            else:
                os.environ[key] = value

    def _cleanup_gui(self):
        if not self.app.closed:
            try:
                self.app.request_close()
            except tk.TclError:
                pass
            deadline = time.monotonic() + 12.0
            while time.monotonic() < deadline and not self.app.closed:
                try:
                    self.root.update()
                except tk.TclError:
                    break
                time.sleep(0.01)
        self.backend.wait_shutdown(10.0)
        if not self.app.closed:
            try:
                self.root.destroy()
            except tk.TclError:
                pass

    def pump(self):
        if self.app.closed:
            return
        try:
            self.root.update()
        except tk.TclError:
            pass

    def wait(self, predicate, timeout: float = 20.0, message: str = "condition"):
        wait_until(predicate, timeout=timeout, pump=self.pump, message=message)

    def assert_secret_hygiene(self):
        self.pump()
        for widget_text in (
            self.app.playback_state_var.get(),
            self.app.detail_var.get(),
            self.app.activity_var.get(),
            self.app.error_var.get(),
            self.app.offer_var.get(),
        ):
            self.assertNotIn(TEST_TOKEN, widget_text)
        for path in self.tmp.rglob("*"):
            if path.is_file() and path != self.token:
                self.assertNotIn(TEST_TOKEN, path.read_text(encoding="utf-8", errors="ignore"))
        for request in self.controller.requests:
            if request["authorization"] is not None:
                self.assertEqual(request["authorization"], f"Bearer {TEST_TOKEN}")
        # The credential value must not appear in any native process command line.
        proc = self.backend.repl._proc
        if proc is not None and proc.poll() is None:
            cmdline_path = Path(f"/proc/{proc.pid}/cmdline")
            if cmdline_path.exists():
                cmdline = cmdline_path.read_bytes().replace(b"\x00", b" ").decode("utf-8", "replace")
                self.assertNotIn(TEST_TOKEN, cmdline)
                self.assertIn("--token-file", cmdline)
                self.assertIn("repl", cmdline)
            environ_path = Path(f"/proc/{proc.pid}/environ")
            if environ_path.exists():
                environ = environ_path.read_bytes().decode("utf-8", "replace")
                self.assertNotIn(TEST_TOKEN, environ)
                self.assertNotIn("OZMA_MEDIA_TOKEN=", environ)

    def test_real_native_catalog_playback_transport_and_close(self):
        app = self.app
        self.wait(
            lambda: app.connected and app.status.state == "idle",
            message="actual native repl connected and idle",
        )
        self.assert_secret_hygiene()

        # Browse through the real CLI --json one-shot command.
        app._do_browse()
        self.wait(lambda: not app.catalog_busy and app.results_list.size() == 3, message="real browse results")
        self.assertIn("Synthetic Clip Extended", app.results_list.get(1))

        # Search and select the exact extended edition via the GUI flow.
        app.search_var.set("Synthetic")
        app._do_search()
        self.wait(lambda: not app.catalog_busy and app.results_list.size() == 2, message="real search results")
        app._select_result_index(1)
        self.assertEqual(app.edition_var.get(), EDITION_EXTENDED)
        app._do_select()
        self.wait(lambda: not app.catalog_busy and app.selected_offer is not None, message="real exact edition select")
        self.assertEqual(app.selected_offer["offer_id"], OFFER_EXTENDED)
        self.assertEqual(app.selected_offer["edition_id"], EDITION_EXTENDED)
        self.assertIn(f"edition {EDITION_EXTENDED}", app.offer_var.get())

        # The real native CLI tracks --json response populates the picker for
        # this exact offer (one audio track, no subtitles in the clip).
        self.wait(
            lambda: not app.tracks_busy and app.tracks is not None and app.tracks.offer_id == OFFER_EXTENDED,
            message="real tracks picker populated",
        )
        self.assertEqual([t.stream_index for t in app.audio_tracks], [1])
        self.assertEqual([t.stream_index for t in app.subtitle_tracks], [])
        self.assertEqual(list(app.audio_picker.cget("values"))[1:], ["1 · und · mono · aac · default"])
        self.assertIn("Tracks for offer", app.tracks_status_var.get())
        self.assertIn(OFFER_EXTENDED, app.tracks_status_var.get())

        # Play opens a real lease, starts mpv through the loopback proxy and
        # binds the shared intent reducer.
        app._activate_task("media.play")
        self.wait(
            lambda: app.status.state == "playing" and app.command_busy is None and app.pending_task_id is None,
            timeout=25.0,
            message="real playback observed playing",
        )
        self.assertEqual(app.playback_state_var.get(), "Playback status: Playing")
        self.assertEqual(app.status.offer_id, OFFER_EXTENDED)
        self.assertEqual(app.status.edition_id, EDITION_EXTENDED)
        self.assertGreater(app.status.mpv_pid, 0)
        self.assertEqual(app.status.lease_state, "active")
        self.assertEqual(app.status.intent_state_name, "playing")
        self.assertTrue(app.status.intent_bound)
        lease = self.controller.active_lease()
        self.assertIsNotNone(lease)
        assert lease is not None
        self.assertEqual(lease["offer_id"], OFFER_EXTENDED)
        self.assertEqual(lease["encoder_id"], "direct")

        # Observed position advances from the real headless mpv.
        start_position = app.status.position_ms
        try:
            self.wait(
                lambda: app.status.position_ms > start_position + 250,
                timeout=10.0,
                message="real playback position advances",
            )
        except AssertionError as exc:
            self.fail(f"{exc}; status={app.status!r}; activity={app.activity_var.get()!r}; error={app.error_var.get()!r}")

        # Pause -> observed paused.
        app._activate_task("media.pause")
        self.wait(
            lambda: app.status.state == "paused" and app.pending_task_id is None and app.command_busy is None,
            message="real playback paused",
        )
        self.assertEqual(app.playback_state_var.get(), "Playback status: Paused")

        # Seek while paused through the declaration-bound seek control.
        app.seek_var.set("0:02")
        app._apply_seek_from_entry()
        self.wait(
            lambda: app.status.state == "paused"
            and 1500 <= app.status.position_ms <= 3000
            and app.pending_task_id is None
            and app.command_busy is None,
            timeout=15.0,
            message="real seek observed near 2s",
        )
        paused_position = app.status.position_ms
        time.sleep(0.3)
        self.pump()
        self.assertLess(abs(app.status.position_ms - paused_position), 400, "paused position should be stable")

        # Resume -> observed playing and advancing again.
        app._activate_task("media.resume")
        self.wait(
            lambda: app.status.state == "playing" and app.pending_task_id is None and app.command_busy is None,
            timeout=15.0,
            message="real playback resumed",
        )
        resumed_position = app.status.position_ms
        self.wait(
            lambda: app.status.position_ms > resumed_position + 150,
            timeout=10.0,
            message="real playback advances after resume",
        )
        self.assert_secret_hygiene()

        # Stop releases the lease; controller observes a closed terminal event.
        app._activate_task("media.stop")
        self.wait(
            lambda: app.status.state == "closed" and app.pending_task_id is None and app.command_busy is None,
            timeout=20.0,
            message="real playback stopped/closed",
        )
        self.assertEqual(app.playback_state_var.get(), "Playback status: Stopped (closed)")
        self.assertIsNone(self.controller.active_lease())
        events = [name for name, _ in self.controller.lease_events()]
        for expected in ("playing", "paused", "seeked", "closed"):
            self.assertIn(expected, events)
        self.assertEqual(events[-1], "closed")

        # Save progress was attempted for the stopped session.
        deadline = time.monotonic() + 3.0
        while time.monotonic() < deadline and not self.controller.progress:
            time.sleep(0.05)
        self.assertTrue(self.controller.progress, "progress persistence request expected on stop")

        # Close safely: the native process exits and is reaped.
        app.request_close()
        self.wait(lambda: app.closed, timeout=10.0, message="real native app closed")
        self.assertTrue(app.closed_cleanly)
        self.assertTrue(self.backend.wait_shutdown(10.0))
        self.assertIsNotNone(self.backend.repl._proc)
        self.assertIsNotNone(self.backend.repl._proc.poll())
        self.assert_secret_hygiene()


if __name__ == "__main__":
    unittest.main()
