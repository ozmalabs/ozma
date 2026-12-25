# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Tk end-to-end tests under Xvfb using a temporary fake native CLI.

Run with ``xvfb-run -a python3 -m unittest tests.test_gui_xvfb -v``.
No network or live provider is used; the fake CLI is launched as a temporary
script and all state lives in a temporary directory.
"""
from __future__ import annotations

import os
from pathlib import Path
import shutil
import sys
import tempfile
import time
import tkinter as tk
import unittest

from tests.support import (
    DESKTOP_ROOT,
    TEST_TOKEN,
    events_named,
    make_fake_native,
    make_token_file,
    read_log,
    wait_until,
)

sys.path.insert(0, str(DESKTOP_ROOT))

from ozma_media_desktop.app import MediaDesktopApp  # noqa: E402
from ozma_media_desktop.declarations import load_declarations  # noqa: E402
from ozma_media_desktop.native_process import NativeBackend, NativeConfig  # noqa: E402
from ozma_media_desktop.widget_ir import export_document  # noqa: E402


def _tk_available() -> bool:
    try:
        root = tk.Tk()
    except tk.TclError:
        return False
    root.destroy()
    return True


@unittest.skipUnless(_tk_available(), "Tk display is unavailable (run under xvfb-run)")
class DesktopGuiTest(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="ozma-desktop-gui-"))
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.fake = make_fake_native(self.tmp)
        self.token = make_token_file(self.tmp, TEST_TOKEN, 0o600)
        self.log = self.tmp / "native.log"
        self._saved_env: dict[str, str | None] = {}

        def set_env(key: str, value: str | None) -> None:
            if key not in self._saved_env:
                self._saved_env[key] = os.environ.get(key)
            if value is None:
                os.environ.pop(key, None)
            else:
                os.environ[key] = value

        self.set_env = set_env
        self.addCleanup(self._restore_env)
        self.control_file = self.tmp / "fake-control.json"
        set_env("FAKE_NATIVE_LOG", str(self.log))
        set_env("FAKE_NATIVE_CONTROL_FILE", str(self.control_file))
        set_env("OZMA_MEDIA_TOKEN", "stale-env-token-that-must-be-stripped")
        set_env("FAKE_NATIVE_CATALOG_DELAY", None)
        set_env("FAKE_NATIVE_INVOKE_DELAY", None)
        set_env("FAKE_NATIVE_CRASH_ON", None)
        set_env("FAKE_NATIVE_FAIL_PLAY", None)
        set_env("FAKE_NATIVE_FAIL_SEARCH", None)
        set_env("FAKE_NATIVE_SELECT_MISMATCH", None)
        set_env("FAKE_NATIVE_BROWSE_EMPTY", None)
        set_env("FAKE_NATIVE_TRACKS_DELAY", None)
        set_env("FAKE_NATIVE_TRACKS_DELAY_OFFER", None)
        set_env("FAKE_NATIVE_FAIL_TRACKS", None)

        self.declarations = load_declarations()
        self.document = export_document(self.declarations)
        config = NativeConfig(
            native_bin=str(self.fake),
            base_url="http://127.0.0.1:7382",
            token_file=str(self.token),
            state_dir=str(self.tmp / "state"),
            destination="desktop-test",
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

    def _cleanup_gui(self):
        if not self.app.closed:
            try:
                self.app.request_close()
            except tk.TclError:
                pass
            deadline = time.monotonic() + 10.0
            while time.monotonic() < deadline and not self.app.closed:
                try:
                    self.root.update()
                except tk.TclError:
                    break
                time.sleep(0.01)
        self.backend.wait_shutdown(5.0)
        if not self.app.closed:
            try:
                self.root.destroy()
            except tk.TclError:
                pass

    def _restore_env(self):
        for key, value in self._saved_env.items():
            if value is None:
                os.environ.pop(key, None)
            else:
                os.environ[key] = value

    def pump(self):
        if self.app.closed:
            return
        try:
            self.root.update()
        except tk.TclError:
            pass

    def pump_for(self, seconds: float):
        deadline = time.monotonic() + seconds
        while time.monotonic() < deadline and not self.app.closed:
            self.pump()
            time.sleep(0.01)

    def wait(self, predicate, timeout: float = 10.0, message: str = "condition"):
        wait_until(predicate, timeout=timeout, pump=self.pump, message=message)

    def start_ready(self):
        self.pump()
        self.wait(
            lambda: self.app.connected and self.app.status.state == "idle",
            message="connected idle playback owner",
        )
        # Make the window take keyboard focus under Xvfb (no window manager).
        try:
            self.root.focus_force()
            self.app.search_entry.focus_force()
        except tk.TclError:
            pass
        self.pump()

    def press(self, widget, sequence: str):
        widget.focus_force()
        self.pump()
        widget.event_generate(sequence)
        self.pump()

    def type_into(self, entry, value: str):
        entry.focus_force()
        self.pump()
        entry.delete(0, tk.END)
        entry.insert(0, value)
        self.pump()

    def logs(self):
        return read_log(self.log)

    def assert_secret_hygiene(self):
        self.pump()
        token_text = TEST_TOKEN
        for entry in self.logs():
            serialized = str(entry)
            self.assertNotIn(token_text, serialized)
            self.assertNotIn("stale-env-token-that-must-be-stripped", serialized)
            if entry.get("event") == "invoke":
                self.assertFalse(entry.get("has_token_env"))
                argv = entry.get("argv", [])
                self.assertIn("--token-file", argv)
                self.assertNotIn("--token", argv)
                self.assertNotIn(token_text, " ".join(argv))
        # Only the token file itself may contain the secret in the temp tree.
        for path in self.tmp.rglob("*"):
            if path.is_file() and path != self.token:
                self.assertNotIn(token_text, path.read_text(encoding="utf-8", errors="ignore"))
        widget_texts = [
            self.app.playback_state_var.get(),
            self.app.detail_var.get(),
            self.app.activity_var.get(),
            self.app.error_var.get(),
            self.app.offer_var.get(),
        ]
        try:
            widget_texts.append(self.root.title())
        except tk.TclError:
            pass
        for widget_text in widget_texts:
            self.assertNotIn(token_text, widget_text)

    # -- tests -------------------------------------------------------------
    def test_empty_replacement_clears_play_but_keeps_active_transport_and_manual_entry(self):
        self.start_ready()
        app = self.app
        app.browse_button.invoke()
        self.wait(lambda: not app.catalog_busy and app.results_list.size() == 3)
        app._select_result_index(0)
        app.select_button.invoke()
        self.wait(lambda: not app.catalog_busy and app.tracks)
        app.task_buttons["media.play"].invoke()
        self.wait(lambda: app.status.state == "playing" and not app.pending_task_id)
        app.search_var.set("nothing matching")
        app.search_button.invoke()
        self.wait(lambda: not app.catalog_busy and app.results_list.size() == 0)
        self.assertEqual((app.work_var.get(), app.edition_var.get()), ("", ""))
        self.assertIsNone(app.selected_offer)
        self.assertIsNone(app.tracks)
        self.assertTrue(app.task_buttons["media.play"].instate(["disabled"]))
        app.task_buttons["media.pause"].invoke()
        self.wait(lambda: app.status.state == "paused" and not app.pending_task_id)
        for task in ("media.resume", "media.seek", "media.stop"):
            self.assertTrue(app.task_buttons[task].instate(["!disabled"]))
        app.task_buttons["media.stop"].invoke()
        self.wait(lambda: app.status.state == "closed" and not app.pending_task_id)
        self.type_into(app.work_entry, "movie:tmdb:123")
        self.type_into(app.edition_entry, "ozma-local:extended")
        app.task_buttons["media.play"].invoke()
        self.wait(lambda: app.status.state == "playing" and not app.pending_task_id)
        self.assertEqual(app.status.edition_id, "ozma-local:extended")

    def test_delayed_resolution_cannot_restore_old_edition_or_play_failed_lookup(self):
        self.set_env("FAKE_NATIVE_SELECT_DELAY", "0.3")
        self.start_ready()
        app = self.app
        app.browse_button.invoke()
        self.wait(lambda: not app.catalog_busy and app.results_list.size() == 3)
        app._select_result_index(0)
        app.select_button.invoke()
        app._select_result_index(1)
        self.assertTrue(app.task_buttons["media.play"].instate(["disabled"]))
        app._activate_task("media.play")
        self.assertIsNone(app.command_busy)
        self.wait(lambda: not app.catalog_busy)
        self.assertIn("Stale", app.error_var.get())
        self.assertEqual(app.edition_var.get(), "ozma-local:extended")
        self.assertIsNone(app.selected_offer)
        self.assertIsNone(app.tracks)
        self.set_env("FAKE_NATIVE_SELECT_MISMATCH", "1")
        app.select_button.invoke()
        self.wait(lambda: not app.catalog_busy)
        self.assertIn("mismatch", app.error_var.get())
        self.assertTrue(app.task_buttons["media.play"].instate(["disabled"]))
        self.set_env("FAKE_NATIVE_SELECT_MISMATCH", None)
        app.select_button.invoke()
        self.wait(lambda: not app.catalog_busy and app.selected_offer)
        self.assertEqual(app.selected_offer["edition_id"], "ozma-local:extended")
        self.assertTrue(app.task_buttons["media.play"].instate(["!disabled"]))
        self.assertEqual(app.status.state, "idle")
        app.edition_var.set("ozma-local:missing")
        app.select_button.invoke()
        self.wait(lambda: not app.catalog_busy)
        self.assertIn("select failed", app.error_var.get())
        self.assertIsNone(app.selected_offer)
        self.assertTrue(app.task_buttons["media.play"].instate(["disabled"]))
        app._activate_task("media.play")
        self.assertIsNone(app.command_busy)
        app.edition_var.set("ozma-local:clip1")
        self.assertTrue(app.task_buttons["media.play"].instate(["!disabled"]))

    def test_continue_watching_rejects_invalid_rows_without_losing_results(self):
        self.start_ready()
        app = self.app
        item = dict(work_id="movie:tmdb:123", edition_id="ozma-local:clip1",
                    title="Synthetic", position_ms=62000, duration_ms=180000)

        def deliver(row):
            app._on_catalog_result(dict(action="continue-watching", ok=True, data={"items": [row]}))

        deliver(item.copy())
        self.assertIn("Resume at 01:02 / 03:00", app.results_list.get(0))
        for bad in [None, dict(item, edition_id=""), dict(item, position_ms=True),
                    dict(item, position_ms=180000)]:
            deliver(bad)
            self.assertIn("Invalid Continue Watching", app.error_var.get())
            self.assertIn("Resume at 01:02", app.results_list.get(0))
        deliver(item.copy())
        self.assertFalse(app.error_var.get())
        self.assertEqual(app.status.state, "idle")
        self.assertFalse(app.work_var.get())

    def test_track_pickers_fit_minimum_window(self):
        self.start_ready()
        self.root.geometry("900x660")
        self.pump()
        for picker in (self.app.audio_picker, self.app.subtitle_picker):
            self.assertTrue(picker.winfo_ismapped())
            self.assertGreater(picker.winfo_width(), 100)
            self.assertLessEqual(picker.winfo_x() + picker.winfo_width(), picker.master.winfo_width())

    def test_keyboard_navigation_exact_edition_transport_and_close(self):
        self.start_ready()
        app = self.app

        # Tab / Shift+Tab cycle through every enabled interactive control in
        # deterministic order, skipping controls disabled in the idle state.
        app.search_entry.focus_force()
        self.pump()
        focusable = [w for w in app.focus_order if not app._widget_disabled(w)]
        self.assertNotIn(app.audio_entry, focusable, "stream-index entries require HLS")
        traversed = []
        for _ in range(len(focusable)):
            current = self.root.focus_get()
            self.assertIn(current, focusable)
            traversed.append(current)
            current.event_generate("<Tab>")
            self.pump()
        self.assertEqual(traversed, focusable)
        self.assertIs(self.root.focus_get(), app.search_entry, "Tab wraps to the first control")
        app.search_entry.event_generate("<Shift-Tab>")
        self.pump()
        self.assertIs(self.root.focus_get(), focusable[-1], "Shift+Tab wraps to the last enabled control")
        app.search_entry.focus_force()
        self.pump()

        # Keyboard search from the search entry.
        self.type_into(app.search_entry, "Synthetic")
        app.search_entry.event_generate("<Return>")
        self.pump()
        self.wait(lambda: not app.catalog_busy and app.results_list.size() == 2, message="search results")
        self.assertIs(self.root.focus_get(), app.results_list)

        # Down chooses the first result, Down again chooses the exact extended edition.
        self.press(app.results_list, "<Down>")
        self.assertEqual((app.work_var.get(), app.edition_var.get()), ("movie:tmdb:123", "ozma-local:clip1"))
        self.press(app.results_list, "<Down>")
        self.assertEqual((app.work_var.get(), app.edition_var.get()), ("movie:tmdb:123", "ozma-local:extended"))

        # Enter in the list selects the exact edition via one-shot --json select.
        self.press(app.results_list, "<Return>")
        self.wait(lambda: not app.catalog_busy and app.selected_offer is not None, message="exact edition selected")
        offer = app.selected_offer
        self.assertEqual(offer["work_id"], "movie:tmdb:123")
        self.assertEqual(offer["edition_id"], "ozma-local:extended")
        self.assertEqual(offer["offer_id"], "offer:extended")
        self.assertIn("edition ozma-local:extended", app.offer_var.get())
        self.assertIs(self.root.focus_get(), app.task_buttons["media.play"])

        # Play through the generated control with its declared Alt+1 shortcut.
        self.press(self.root.focus_get(), "<Alt-Key-1>")
        self.wait(
            lambda: app.status.state == "playing" and app.command_busy is None and app.pending_task_id is None,
            message="observed playing",
        )
        self.assertEqual(app.playback_state_var.get(), "Playback status: Playing")
        self.assertIn("observed owner confirmation", app.activity_var.get())
        first_position = app.status.position_ms
        self.wait(lambda: app.status.position_ms > first_position, message="observed position advancing")
        self.assertIn("Observed position:", app.position_var.get())
        self.assertIn("Intent reducer observed state: playing", app.detail_var.get())

        # Pause, resume through declared shortcuts.
        self.press(self.root.focus_get(), "<Alt-Key-2>")
        self.wait(
            lambda: app.status.state == "paused" and app.pending_task_id is None,
            message="observed paused",
        )
        self.assertEqual(app.playback_state_var.get(), "Playback status: Paused")
        self.assertIn("Intent reducer observed state: paused", app.detail_var.get())
        self.press(self.root.focus_get(), "<Alt-Key-3>")
        self.wait(
            lambda: app.status.state == "playing" and app.pending_task_id is None,
            message="observed resumed playing",
        )
        self.press(self.root.focus_get(), "<Alt-Key-2>")
        self.wait(lambda: app.status.state == "paused" and app.pending_task_id is None, message="paused before seek")

        # Alt+4 moves focus to the seek field; Enter dispatches media.seek.
        self.press(self.root.focus_get(), "<Alt-Key-4>")
        self.assertIs(self.root.focus_get(), app.seek_entry)
        self.type_into(app.seek_entry, "0:05")
        app.seek_entry.event_generate("<Return>")
        self.pump()
        self.wait(
            lambda: app.status.position_ms == 5000 and app.pending_task_id is None and app.command_busy is None,
            message="observed seek to 5s",
        )
        self.assertEqual(app.playback_state_var.get(), "Playback status: Paused")

        # Alt+Right / Alt+Left seek relative while paused; owner clamps at bounds.
        self.press(self.root.focus_get(), "<Alt-Right>")
        self.wait(
            lambda: app.status.position_ms == 8000 and app.pending_task_id is None,
            message="observed relative seek forward clamped",
        )
        self.press(self.root.focus_get(), "<Alt-Left>")
        self.wait(
            lambda: app.status.position_ms == 0 and app.pending_task_id is None,
            message="observed relative seek backward to zero",
        )

        # Stop is enabled while paused and directly reachable via Alt+5.
        self.assertFalse(app.task_buttons["media.stop"].instate(["disabled"]))
        self.press(self.root.focus_get(), "<Alt-Key-5>")
        self.wait(
            lambda: app.status.state == "closed" and app.pending_task_id is None and app.command_busy is None,
            message="observed stopped/closed",
        )
        self.assertEqual(app.playback_state_var.get(), "Playback status: Stopped (closed)")

        # Verify the native CLI received exact-edition arguments.
        self.assertIsNotNone(app.selected_offer)
        play_events = events_named(self.log, "play")
        self.assertEqual(len(play_events), 1)
        self.assertEqual(play_events[0]["work_id"], "movie:tmdb:123")
        self.assertEqual(play_events[0]["edition_id"], "ozma-local:extended")
        self.assertFalse(play_events[0]["no_resume"])
        selects = events_named(self.log, "select")
        self.assertEqual(selects[-1]["edition_id"], "ozma-local:extended")
        seeks = events_named(self.log, "seek")
        self.assertEqual([e["requested_ms"] for e in seeks], [5000, 8000, 0])
        for event_name in ("play", "pause", "resume", "seek", "stop"):
            self.assertTrue(events_named(self.log, event_name), f"missing {event_name} in fake CLI log")

        # Ctrl+Q closes safely; the native process is reaped.
        self.press(self.root.focus_get(), "<Control-Key-q>")
        self.wait(lambda: app.closed, timeout=8.0, message="window closed")
        self.assertTrue(app.closed_cleanly)
        self.assertTrue(events_named(self.log, "quit"))
        self.assertIsNotNone(self.backend.repl._proc)
        self.assertIsNotNone(self.backend.repl._proc.poll())
        self.pump_for(0.05)
        self.assert_secret_hygiene()

    def test_stop_button_focused_and_activatable_with_keyboard(self):
        # Verify Space activates a focused generated transport button.
        self.start_ready()
        app = self.app
        self.type_into(app.work_entry, "movie:tmdb:123")
        self.type_into(app.edition_entry, "ozma-local:clip1")
        app.task_buttons["media.play"].focus_force()
        self.pump()
        self.root.focus_get().event_generate("<space>")
        self.pump()
        self.wait(lambda: app.status.state == "playing" and app.pending_task_id is None, message="space play")
        app.task_buttons["media.stop"].focus_force()
        self.pump()
        self.assertEqual(self.root.focus_get(), app.task_buttons["media.stop"])
        self.root.focus_get().event_generate("<space>")
        self.pump()
        self.wait(lambda: app.status.state == "closed" and app.pending_task_id is None, message="space stop")
        app.request_close()
        self.wait(lambda: app.closed, message="closed")
        self.assert_secret_hygiene()

    def test_nonblocking_catalog_and_playback_independence(self):
        self.set_env("FAKE_NATIVE_CATALOG_DELAY", "1.5")
        self.start_ready()
        app = self.app
        ticks = {"count": 0, "after_id": None}

        def tick():
            if app.closed:
                return
            ticks["count"] += 1
            ticks["after_id"] = self.root.after(20, tick)

        ticks["after_id"] = self.root.after(20, tick)
        self.pump_for(0.1)
        baseline_ticks = ticks["count"]
        app._do_browse()
        self.wait(lambda: app.catalog_busy, message="catalog request in flight")
        started = time.monotonic()
        self.pump_for(0.25)
        self.assertGreater(ticks["count"], baseline_ticks + 3, "Tk main loop must keep ticking during catalog I/O")

        # Playback commands are handled by the REPL owner without waiting for
        # the slow one-shot catalog process.
        app.work_var.set("movie:tmdb:123")
        app.edition_var.set("ozma-local:clip1")
        self.pump()
        app._activate_task("media.play")
        self.wait(
            lambda: app.status.state == "playing" and app.pending_task_id is None,
            timeout=3.0,
            message="playback starts while catalog request is pending",
        )
        elapsed = time.monotonic() - started
        self.assertLess(elapsed, 1.4, "playback should not wait for delayed catalog")
        self.assertTrue(app.catalog_busy, "slow catalog should still be pending")

        self.wait(
            lambda: not app.catalog_busy and app.results_list.size() == 3,
            timeout=5.0,
            message="browse results arrive later",
        )
        self.assertEqual(app.status.state, "playing")
        if ticks["after_id"] is not None:
            try:
                self.root.after_cancel(ticks["after_id"])
            except tk.TclError:
                pass
        app.request_close()
        self.wait(lambda: app.closed, message="closed")
        self.assert_secret_hygiene()

    def test_hls_option_passes_audio_and_subtitle_indices(self):
        self.start_ready()
        app = self.app
        self.type_into(app.work_entry, "movie:tmdb:123")
        self.type_into(app.edition_entry, "ozma-local:clip1")
        app._do_select()
        self.wait(
            lambda: not app.catalog_busy and app.selected_offer is not None and app.tracks is not None and not app.tracks_busy,
            message="exact edition and tracks loaded",
        )
        self.assertTrue(app.audio_entry.instate(["disabled"]))
        self.assertTrue(app.subtitle_entry.instate(["disabled"]))

        # Enable HLS via Space on the focused checkbutton.
        app.hls_check.focus_force()
        self.pump()
        self.root.focus_get().event_generate("<space>")
        self.pump()
        self.assertTrue(app.hls_var.get())
        self.assertFalse(app.audio_entry.instate(["disabled"]))
        self.assertFalse(app.subtitle_entry.instate(["disabled"]))
        self.assertIn(app.audio_entry, app.focus_order)
        self.assertIn(app.subtitle_entry, app.focus_order)

        # Invalid indices fail before any owner command is sent.
        self.type_into(app.audio_entry, "abc")
        app._activate_task("media.play")
        self.pump()
        self.assertIn("Audio stream index", app.error_var.get())
        self.assertIsNone(app.command_busy)
        self.assertEqual(events_named(self.log, "play"), [])
        self.type_into(app.audio_entry, "2")
        self.type_into(app.subtitle_entry, "-1")
        app._activate_task("media.play")
        self.pump()
        self.assertIn("Subtitle stream index", app.error_var.get())
        self.assertEqual(events_named(self.log, "play"), [])

        # Valid indices are forwarded as --hls --audio 2 --subtitle 3.
        self.type_into(app.subtitle_entry, "3")
        app._activate_task("media.play")
        self.assertIn("[HLS audio=2 subtitle=3]", app.activity_var.get())
        self.wait(
            lambda: app.status.state == "playing" and app.pending_task_id is None and app.command_busy is None,
            message="HLS playback observed playing",
        )
        self.assertEqual(app.status.hls_session_id, "fake-hls-1")
        play_events = events_named(self.log, "play")
        self.assertEqual(len(play_events), 1)
        self.assertTrue(play_events[0]["hls"])
        self.assertEqual(play_events[0]["audio"], 2)
        self.assertEqual(play_events[0]["subtitle"], 3)
        self.assertEqual(play_events[0]["edition_id"], "ozma-local:clip1")

        # Stop, turn HLS off, and confirm retained index text is not sent.
        app._activate_task("media.stop")
        self.wait(
            lambda: app.status.state == "closed" and app.pending_task_id is None and app.command_busy is None,
            message="HLS stopped",
        )
        app.hls_check.focus_force()
        self.pump()
        self.root.focus_get().event_generate("<space>")
        self.pump()
        self.assertFalse(app.hls_var.get())
        self.assertTrue(app.audio_entry.instate(["disabled"]))
        app._activate_task("media.play")
        self.wait(
            lambda: app.status.state == "playing" and app.pending_task_id is None and app.command_busy is None,
            message="direct playback after HLS",
        )
        play_events = events_named(self.log, "play")
        self.assertEqual(len(play_events), 2)
        self.assertFalse(play_events[1]["hls"])
        self.assertIsNone(play_events[1]["audio"])
        self.assertIsNone(play_events[1]["subtitle"])
        app._activate_task("media.stop")
        self.wait(lambda: app.status.state == "closed", message="direct stop")
        app.request_close()
        self.wait(lambda: app.closed, message="closed")
        self.assert_secret_hygiene()

    def test_disconnect_is_handled_safely_and_close_still_works(self):
        self.control_file.write_text('{"crash_on": "pause"}', encoding="utf-8")
        self.start_ready()
        app = self.app
        app.work_var.set("movie:tmdb:123")
        app.edition_var.set("ozma-local:clip1")
        app._activate_task("media.play")
        self.wait(
            lambda: app.status.state == "playing" and app.pending_task_id is None,
            message="playing before crash",
        )
        app._activate_task("media.pause")
        self.wait(lambda: not app.connected and not app.closing, message="disconnect observed")
        self.assertIn("disconnected", app.error_var.get().lower())
        self.assertEqual(app.playback_state_var.get(), "Playback status: Disconnected")
        self.assertFalse(app.status.connected)
        for task_id, button in app.task_buttons.items():
            self.assertTrue(button.instate(["disabled"]), f"{task_id} should be disabled when disconnected")
        self.assertTrue(app.search_button.instate(["disabled"]))
        self.assertTrue(app.select_button.instate(["disabled"]))
        # Attempting a control while disconnected does not crash or spawn anything.
        invocations_before = len(events_named(self.log, "invoke"))
        app._activate_task("media.stop")
        self.assertIn("not connected", app.error_var.get())
        self.pump_for(0.1)
        self.assertEqual(len(events_named(self.log, "invoke")), invocations_before)
        app.request_close()
        self.wait(lambda: app.closed, timeout=5.0, message="close after disconnect")
        self.assertTrue(app.closed_cleanly)
        self.assertTrue(self.backend.wait_shutdown(5.0))
        self.assertEqual(self.backend.repl._proc.poll(), 3)
        self.assert_secret_hygiene()

    def test_close_while_playing_sends_stop_and_quit(self):
        self.start_ready()
        app = self.app
        app.work_var.set("movie:tmdb:123")
        app.edition_var.set("ozma-local:extended")
        app._activate_task("media.play")
        self.wait(
            lambda: app.status.state == "playing" and app.pending_task_id is None,
            message="playing before close",
        )
        app.request_close()
        self.assertTrue(app.closing)
        self.wait(lambda: app.closed, timeout=8.0, message="graceful close while playing")
        self.assertTrue(app.closed_cleanly)
        names = [entry["event"] for entry in self.logs() if entry["event"] in ("play", "stop", "quit", "teardown")]
        self.assertIn("play", names)
        self.assertIn("stop", names)
        self.assertIn("quit", names)
        self.assertLess(names.index("play"), names.index("stop"))
        self.assertLess(names.index("stop"), names.index("quit"))
        self.assertIsNotNone(self.backend.repl._proc.poll())
        self.assert_secret_hygiene()

    def test_close_cancels_inflight_catalog_request(self):
        self.set_env("FAKE_NATIVE_CATALOG_DELAY", "30")
        self.start_ready()
        app = self.app
        app._do_browse()
        self.wait(lambda: app.catalog_busy, message="slow catalog started")
        self.wait(
            lambda: any(
                e.get("event") == "invoke" and "browse" in e.get("argv", []) for e in self.logs()
            ),
            message="catalog process spawned",
        )
        started = time.monotonic()
        app.request_close()
        self.wait(lambda: app.closed, timeout=5.0, message="close cancels in-flight catalog")
        self.assertLess(time.monotonic() - started, 4.5)
        self.assertTrue(app.closed_cleanly)
        self.assertTrue(self.backend.wait_shutdown(5.0))

    def test_select_mismatch_rejected_and_catalog_errors_visible(self):
        self.start_ready()
        app = self.app
        app.work_var.set("movie:tmdb:123")
        app.edition_var.set("ozma-local:clip1")
        self.pump()
        self.set_env("FAKE_NATIVE_SELECT_MISMATCH", "1")
        app._do_select()
        self.wait(lambda: not app.catalog_busy and app.error_var.get(), message="mismatch result")
        self.assertIsNone(app.selected_offer)
        self.assertIn("Exact edition mismatch", app.error_var.get())
        self.assertIn("rejected", app.offer_var.get())
        self.set_env("FAKE_NATIVE_SELECT_MISMATCH", None)

        # Successful search populates results, then a failing search keeps them.
        self.type_into(app.search_entry, "Synthetic")
        app._do_search()
        self.wait(lambda: not app.catalog_busy and app.results_list.size() == 2, message="search results")
        self.set_env("FAKE_NATIVE_FAIL_SEARCH", "1")
        self.type_into(app.search_entry, "Feature")
        app._do_search()
        self.wait(lambda: not app.catalog_busy and "search failed" in app.error_var.get(), message="search error")
        self.assertEqual(app.results_list.size(), 2, "previous results remain after a failed search")
        self.assertIn("previous results are unchanged", app.activity_var.get())
        self.assertIn("503", app.error_var.get())
        app.request_close()
        self.wait(lambda: app.closed, message="closed")
        self.assert_secret_hygiene()


    def test_track_picker_populated_async_burn_in_and_keyboard_navigation(self):
        self.set_env("FAKE_NATIVE_TRACKS_DELAY", "0.4")
        self.start_ready()
        app = self.app
        self.type_into(app.work_entry, "movie:tmdb:123")
        self.type_into(app.edition_entry, "ozma-local:clip1")
        app._do_select()
        self.wait(
            lambda: not app.catalog_busy and app.selected_offer is not None,
            message="exact edition selected before tracks finish",
        )
        # Tracks load asynchronously; the UI stays responsive and shows loading.
        self.assertTrue(app.tracks_busy)
        self.assertIn("loading", app.tracks_status_var.get().lower())
        self.wait(
            lambda: app.tracks is not None and not app.tracks_busy,
            timeout=5.0,
            message="tracks populated from native tracks --json",
        )
        self.assertEqual(app.tracks.offer_id, "offer:clip1")
        self.assertEqual([t.stream_index for t in app.audio_tracks], [1, 2])
        self.assertEqual([t.stream_index for t in app.subtitle_tracks], [3, 4])
        audio_values = list(app.audio_picker.cget("values"))
        subtitle_values = list(app.subtitle_picker.cget("values"))
        self.assertTrue(any("1 · eng" in value and "default" in value for value in audio_values))
        self.assertTrue(any("2 · jpn" in value and "5.1" in value for value in audio_values))
        self.assertTrue(any(value.startswith("3 · eng") and "burn-in supported" in value for value in subtitle_values))
        unsupported = [value for value in subtitle_values if value.startswith("4 · fra")]
        self.assertEqual(len(unsupported), 1)
        self.assertIn("burn-in unsupported", unsupported[0])
        self.assertIn("HLS subtitle burn-in requires verified SDR video.", unsupported[0])
        self.assertTrue(app.subtitle_tracks[0].hls_burn_in_supported)
        self.assertFalse(app.subtitle_tracks[1].hls_burn_in_supported)
        self.assertIn("1 burn-in supported", app.tracks_status_var.get())
        self.assertIn("HLS subtitle burn-in requires verified SDR video.", app.tracks_status_var.get())
        tracks_invokes = [
            entry.get("argv", [])
            for entry in self.logs()
            if entry.get("event") == "invoke" and "tracks" in entry.get("argv", [])
        ]
        self.assertTrue(tracks_invokes)
        argv = tracks_invokes[-1]
        self.assertEqual(argv[argv.index("tracks") + 1], "offer:clip1")
        self.assertIn("--json", argv)
        self.assertEqual([e["offer_id"] for e in events_named(self.log, "tracks")], ["offer:clip1"])

        # Keyboard/remote friendly Ctrl-like Alt shortcuts and arrow navigation.
        self.press(self.root, "<Alt-Key-h>")
        self.assertTrue(app.hls_var.get())
        self.press(self.root, "<Alt-Key-a>")
        self.assertIs(self.root.focus_get(), app.audio_picker)
        self.press(app.audio_picker, "<Down>")
        self.assertEqual(app.selected_audio_index, 1)
        self.press(app.audio_picker, "<Down>")
        self.assertEqual(app.selected_audio_index, 2)
        self.assertIn("2 · jpn", app.audio_var.get())
        self.press(self.root, "<Alt-Key-s>")
        self.assertIs(self.root.focus_get(), app.subtitle_picker)
        # End skips the unsupported stream 4 and lands on supported stream 3.
        self.press(app.subtitle_picker, "<End>")
        self.assertEqual(app.selected_subtitle_index, 3)
        self.assertIn("3 · eng", app.subtitle_var.get())
        self.press(app.subtitle_picker, "<Home>")
        self.assertIsNone(app.selected_subtitle_index)
        self.assertEqual(app.subtitle_var.get(), "Off (no burned-in subtitles)")
        self.press(app.subtitle_picker, "<Down>")
        self.assertEqual(app.selected_subtitle_index, 3)

        # Unsupported burn-in is visible but rejected, never silently selected.
        app.subtitle_var.set(unsupported[0])
        app.subtitle_picker.event_generate("<<ComboboxSelected>>")
        self.pump()
        self.assertIn("does not support HLS burn-in", app.error_var.get())
        self.assertEqual(app.subtitle_var.get(), "")
        app.subtitle_var.set("4")
        app._activate_task("media.play")
        self.pump()
        self.assertIn("does not support HLS burn-in", app.error_var.get())
        self.assertEqual(events_named(self.log, "play"), [])

        # Supported picker selections are forwarded to the native owner.
        app.subtitle_var.set("3 · eng · main · text · subrip · burn-in supported")
        app._activate_task("media.play")
        self.wait(
            lambda: app.status.state == "playing" and app.pending_task_id is None and app.command_busy is None,
            message="picker HLS playback observed playing",
        )
        plays = events_named(self.log, "play")
        self.assertEqual(len(plays), 1)
        self.assertTrue(plays[0]["hls"])
        self.assertEqual(plays[0]["audio"], 2)
        self.assertEqual(plays[0]["subtitle"], 3)
        app.request_close()
        self.wait(lambda: app.closed, message="closed")
        self.assert_secret_hygiene()

    def test_refresh_respects_explicit_default_and_off_during_lookup(self):
        self.start_ready()
        app = self.app
        app.work_var.set("movie:tmdb:123")
        app.edition_var.set("ozma-local:clip1")
        app.select_button.invoke()
        self.wait(lambda: app.tracks and not app.tracks_busy)
        app.hls_check.invoke()
        self.set_env("FAKE_NATIVE_TRACKS_DELAY", "0.5")
        for reset_audio, reset_subtitle in ((False, False), (True, False), (False, True), (True, True)):
            with self.subTest(audio_default=reset_audio, subtitle_off=reset_subtitle):
                self.press(app.audio_picker, "<End>")
                self.press(app.subtitle_picker, "<End>")
                self.assertEqual((app.selected_audio_index, app.selected_subtitle_index), (2, 3))
                app.tracks_refresh_button.invoke()
                if reset_audio:
                    self.press(app.audio_picker, "<Home>")
                    self.assertIn("Default audio", app.audio_var.get())
                if reset_subtitle:
                    self.press(app.subtitle_picker, "<Home>")
                    self.assertIn("Off", app.subtitle_var.get())
                self.assertTrue(app.tracks_busy)
                self.wait(lambda: app.tracks and not app.tracks_busy)
                self.assertEqual((app.selected_audio_index, app.selected_subtitle_index),
                                 (None if reset_audio else 2, None if reset_subtitle else 3))
                if reset_audio:
                    self.assertIn("Default audio", app.audio_var.get())
                if reset_subtitle:
                    self.assertIn("Off", app.subtitle_var.get())
                self.assertEqual(app.status.state, "idle")

    def test_stale_tracks_are_ignored_and_new_offer_has_no_stale_index(self):
        self.set_env("FAKE_NATIVE_TRACKS_DELAY", "1.2")
        self.set_env("FAKE_NATIVE_TRACKS_DELAY_OFFER", "offer:clip1")
        self.start_ready()
        app = self.app
        self.type_into(app.work_entry, "movie:tmdb:123")
        self.type_into(app.edition_entry, "ozma-local:clip1")
        app._do_select()
        self.wait(
            lambda: not app.catalog_busy and app.selected_offer is not None and app.tracks_busy,
            message="clip1 selected with slow tracks in flight",
        )
        # Change exact edition while the first tracks query is still running.
        self.type_into(app.edition_entry, "ozma-local:extended")
        self.assertIsNone(app.selected_offer)
        app._do_select()
        self.wait(
            lambda: not app.catalog_busy and app.selected_offer is not None and app.tracks is not None and not app.tracks_busy,
            message="extended offer tracks loaded",
        )
        self.assertEqual(app.selected_offer["offer_id"], "offer:extended")
        self.assertEqual(app.tracks.offer_id, "offer:extended")
        self.assertEqual([t.stream_index for t in app.audio_tracks], [1])
        self.assertEqual([t.stream_index for t in app.subtitle_tracks], [7])
        self.assertEqual(app.audio_var.get(), "")
        self.assertEqual(app.subtitle_var.get(), "")
        # Wait for the delayed stale offer:clip1 tracks result to arrive/be ignored.
        self.pump_for(1.5)
        self.wait(
            lambda: any(e.get("event") == "tracks" and e.get("offer_id") == "offer:clip1" for e in self.logs()),
            timeout=4.0,
            message="delayed stale tracks query completed",
        )
        self.pump_for(0.3)
        self.assertEqual(app.selected_offer["offer_id"], "offer:extended")
        self.assertEqual(app.tracks.offer_id, "offer:extended")
        self.assertEqual(app.audio_var.get(), "")
        self.assertEqual(app.subtitle_var.get(), "")
        self.assertIn("offer:extended", app.tracks_status_var.get())

        # Even manually entered old/new-invalid indices are rejected, not sent.
        app.hls_var.set(True)
        self.pump()
        app.audio_var.set("2")
        app._activate_task("media.play")
        self.pump()
        self.assertIn("Audio stream index 2 is not available", app.error_var.get())
        self.assertEqual(events_named(self.log, "play"), [])
        app.audio_var.set("1 · eng · stereo · aac · default")
        app.subtitle_var.set("3")
        app._activate_task("media.play")
        self.pump()
        self.assertIn("Subtitle stream index 3 is not available", app.error_var.get())
        self.assertEqual(events_named(self.log, "play"), [])
        app.subtitle_var.set("7")
        app._activate_task("media.play")
        self.pump()
        self.assertIn("does not support HLS burn-in", app.error_var.get())
        self.assertEqual(events_named(self.log, "play"), [])
        app.request_close()
        self.wait(lambda: app.closed, message="closed")
        self.assert_secret_hygiene()

    def test_reconnect_after_owner_exit_no_automatic_replay_and_explicit_refresh(self):
        self.control_file.write_text('{"crash_on": "pause"}', encoding="utf-8")
        self.start_ready()
        app = self.app
        self.type_into(app.work_entry, "movie:tmdb:123")
        self.type_into(app.edition_entry, "ozma-local:clip1")
        app._do_select()
        self.wait(
            lambda: not app.catalog_busy and app.selected_offer is not None and app.tracks is not None and not app.tracks_busy,
            message="offer and tracks ready",
        )
        app._activate_task("media.play")
        self.wait(
            lambda: app.status.state == "playing" and app.pending_task_id is None and app.command_busy is None,
            message="playing before owner exit",
        )
        old_proc = self.backend.repl._proc
        self.assertIsNotNone(old_proc)
        self.assertTrue(app.reconnect_button.instate(["disabled"]))
        app._activate_task("media.pause")
        self.wait(lambda: not app.connected and app.owner_disconnected, message="owner exit observed")
        self.assertEqual(app.playback_state_var.get(), "Playback status: Disconnected")
        self.assertFalse(app.reconnect_button.instate(["disabled"]))
        self.assertIn("Reconnect", app.error_var.get())
        self.assertEqual(len(events_named(self.log, "play")), 1)
        self.assertIn(app.reconnect_button, app.focus_order)
        self.assertIn(app.refresh_button, app.focus_order)
        self.assertIn(app.audio_picker, app.focus_order)

        # Explicit keyboard reconnect starts a fresh owner; nothing replays.
        self.press(self.root, "<Alt-Key-c>")
        self.wait(
            lambda: app.connected and not app.reconnecting and app.status.state == "idle",
            message="reconnected fresh idle owner",
        )
        self.assertEqual(len(events_named(self.log, "play")), 1)
        self.assertEqual(app.playback_state_var.get(), "Playback status: Idle (no playback session)")
        self.assertTrue(app.reconnect_button.instate(["disabled"]))
        self.assertFalse(app.refresh_button.instate(["disabled"]))
        new_proc = self.backend.repl._proc
        self.assertIsNotNone(new_proc)
        self.assertIsNot(old_proc, new_proc)
        self.assertIsNotNone(old_proc.poll())
        self.assertIsNone(new_proc.poll())
        self.assertIn("Nothing was replayed automatically", app.activity_var.get())

        # Explicit refresh fetches fresh status/tracks but still never replays.
        tracks_before = len(events_named(self.log, "tracks"))
        app._manual_refresh()
        self.assertIn("Explicit refresh requested", app.activity_var.get())
        self.wait(
            lambda: app.tracks is not None and not app.tracks_busy and len(events_named(self.log, "tracks")) > tracks_before,
            message="explicit refresh fetched tracks",
        )
        self.assertEqual(len(events_named(self.log, "play")), 1)
        self.assertEqual(app.selected_offer["offer_id"], "offer:clip1")
        # Explicit tracks refresh via button also works without replay.
        tracks_before = len(events_named(self.log, "tracks"))
        app.tracks_refresh_button.invoke()
        self.wait(
            lambda: app.tracks is not None and not app.tracks_busy and len(events_named(self.log, "tracks")) > tracks_before,
            message="explicit tracks refresh fetched tracks",
        )
        self.assertEqual(len(events_named(self.log, "play")), 1)

        # Keyboard picker navigation works after reconnect (no playback command).
        self.press(self.root, "<Alt-Key-h>")
        self.press(self.root, "<Alt-Key-a>")
        self.assertIs(self.root.focus_get(), app.audio_picker)
        self.press(app.audio_picker, "<Down>")
        self.assertEqual(app.selected_audio_index, 1)
        self.assertEqual(len(events_named(self.log, "play")), 1)
        app.request_close()
        self.wait(lambda: app.closed, timeout=8.0, message="closed after reconnect")
        self.assertTrue(app.closed_cleanly)
        self.assertTrue(self.backend.wait_shutdown(5.0))
        self.assertIsNotNone(self.backend.repl._proc.poll())
        self.assert_secret_hygiene()


if __name__ == "__main__":
    unittest.main()
