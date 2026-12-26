# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Full-stack desktop verification against the packaged local media service.

Uses ``../scripts/ozma_media_service.py setup/scan/start`` with a disposable
service root and an ephemeral loopback port, a locally generated synthetic MP4
with two audio tracks and a subtitle track, the real release
``ozma-media-native`` binary, real headless mpv, the login helper (getpass
mocked for automation), and the real Tk app under Xvfb. The service is always
stopped in ``finally``. No live providers or external URLs are used.
"""
from __future__ import annotations

import contextlib
from dataclasses import replace
import io
import json
import os
from pathlib import Path
import shutil
import site
import socket
import subprocess
import sys
import tempfile
import time
import tkinter as tk
import unittest
from unittest import mock
from urllib.request import Request, urlopen

from tests.support import DESKTOP_ROOT, REPO_ROOT, wait_until

sys.path.insert(0, str(DESKTOP_ROOT))

from ozma_media_desktop import cli  # noqa: E402
from ozma_media_desktop.app import MediaDesktopApp  # noqa: E402
from ozma_media_desktop.declarations import load_declarations  # noqa: E402
from ozma_media_desktop.native_process import (  # noqa: E402
    NativeBackend,
    NativeConfig,
    resolve_native_bin,
)
from ozma_media_desktop.widget_ir import export_document  # noqa: E402

SERVICE_SCRIPT = REPO_ROOT / "scripts" / "ozma_media_service.py"
RELEASE_NATIVE = REPO_ROOT / "ozma-media-native" / "target" / "release" / "ozma-media-native"
TOOLS_AVAILABLE = bool(shutil.which("ffmpeg") and shutil.which("ffprobe") and shutil.which("mpv"))


def _tk_available() -> bool:
    try:
        root = tk.Tk()
    except tk.TclError:
        return False
    root.destroy()
    return True


def _free_loopback_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


def _probe_service_python(python: str, empty_home: Path) -> bool:
    try:
        result = subprocess.run(
            [python, "-c", "import httpx, fastapi, uvicorn, tkinter"],
            env={
                "HOME": str(empty_home),
                "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
                "LANG": "C.UTF-8",
            },
            capture_output=True,
            text=True,
            timeout=30,
        )
    except (OSError, subprocess.TimeoutExpired):
        return False
    return result.returncode == 0


def _service_python(workdir: Path) -> str:
    """Find an interpreter whose packages survive the service's isolated HOME.

    A project/deployment venv works directly. If the active interpreter only
    sees packages through the per-user site directory (which the service
    replaces with an isolated HOME), build a disposable venv in ``workdir``
    and point it at that site directory with a ``.pth`` file. No network or
    repository changes are involved.
    """
    probe_home = workdir / "probe-home"
    probe_home.mkdir(parents=True, exist_ok=True)
    explicit = os.environ.get("OZMA_DESKTOP_SERVICE_PYTHON")
    candidates = [explicit] if explicit else []
    candidates += [sys.executable, shutil.which("python3") or ""]
    for candidate in candidates:
        if candidate and _probe_service_python(candidate, probe_home):
            return candidate
    venv_dir = workdir / "service-venv"
    subprocess.run(
        [sys.executable, "-m", "venv", "--system-site-packages", str(venv_dir)],
        check=True,
        capture_output=True,
        text=True,
        timeout=60,
    )
    venv_python = str(venv_dir / "bin" / "python")
    user_site = site.getusersitepackages()
    if user_site and Path(user_site).is_dir():
        site_dir = subprocess.run(
            [venv_python, "-c", "import site; print(site.getsitepackages()[0])"],
            check=True,
            capture_output=True,
            text=True,
            timeout=30,
        ).stdout.strip()
        (Path(site_dir) / "user-site.pth").write_text(user_site + "\n", encoding="utf-8")
    if not _probe_service_python(venv_python, probe_home):
        raise RuntimeError("no Python interpreter with httpx/fastapi/uvicorn is available for the service")
    return venv_python


def _generate_multitrack_clip(media_dir: Path) -> Path:
    media_dir.mkdir(parents=True, exist_ok=True)
    subtitles = media_dir.parent / "demo.srt"
    subtitles.write_text(
        "1\n00:00:00,500 --> 00:00:02,500\nHello Ozma\n\n"
        "2\n00:00:03,000 --> 00:00:05,500\nSecond subtitle line\n",
        encoding="utf-8",
    )
    clip = media_dir / "Demo Clip.mp4"
    result = subprocess.run(
        [
            "ffmpeg", "-hide_banner", "-loglevel", "error", "-y",
            "-f", "lavfi", "-i", "testsrc2=size=320x180:rate=25",
            "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000",
            "-f", "lavfi", "-i", "sine=frequency=880:sample_rate=48000",
            "-i", str(subtitles),
            "-map", "0:v:0", "-map", "1:a:0", "-map", "2:a:0", "-map", "3:s:0",
            "-t", "24",
            "-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p",
            "-color_primaries", "bt709", "-color_trc", "bt709",
            "-colorspace", "bt709", "-color_range", "tv",
            "-c:a", "aac", "-c:s", "mov_text",
            "-metadata:s:a:0", "language=eng",
            "-metadata:s:a:1", "language=jpn",
            "-metadata:s:s:0", "language=eng",
            "-movflags", "+faststart",
            str(clip),
        ],
        capture_output=True,
        text=True,
        timeout=60,
    )
    if result.returncode != 0 or not clip.is_file():
        raise RuntimeError(f"ffmpeg failed to create synthetic multi-track clip: {result.stderr[-300:]}")
    return clip


@unittest.skipUnless(TOOLS_AVAILABLE, "ffmpeg, ffprobe and mpv are required for the packaged-service test")
@unittest.skipUnless(RELEASE_NATIVE.is_file() and os.access(RELEASE_NATIVE, os.X_OK),
                     f"release native binary not found at {RELEASE_NATIVE}; run make media-client")
@unittest.skipUnless(SERVICE_SCRIPT.is_file(), "packaged media service script is missing")
@unittest.skipUnless(_tk_available(), "Tk display is unavailable (run under xvfb-run)")
class PackagedServiceTest(unittest.TestCase):
    def _run_service(self, python: str, args: list[str], root: Path, timeout: float = 120.0) -> dict:
        completed = subprocess.run(
            [python, str(SERVICE_SCRIPT), *args, "--root", str(root)],
            cwd=REPO_ROOT,
            capture_output=True,
            text=True,
            timeout=timeout,
        )
        try:
            payload = json.loads(completed.stdout.strip() or completed.stderr.strip() or "{}")
        except ValueError:
            payload = {"ok": False, "error": f"non-JSON service output (exit {completed.returncode})"}
        if completed.returncode != 0 or not payload.get("ok"):
            raise AssertionError(
                f"service {args[0]} failed (exit {completed.returncode}): "
                f"{(completed.stdout + completed.stderr)[-800:]}"
            )
        return payload

    def test_release_native_tk_login_and_packaged_service_direct_and_hls(self):
        self.assertEqual(resolve_native_bin(str(RELEASE_NATIVE)), str(RELEASE_NATIVE))
        service_root = Path(tempfile.mkdtemp(prefix="ozma-desktop-svc-root-"))
        workdir = Path(tempfile.mkdtemp(prefix="ozma-desktop-svc-work-"))
        app = None
        backend = None
        root_tk = None
        self.addCleanup(shutil.rmtree, service_root, True)
        self.addCleanup(shutil.rmtree, workdir, True)
        stop_results: list[dict] = []
        try:
            python = _service_python(workdir)
            port = _free_loopback_port()
            origin = f"http://127.0.0.1:{port}"
            setup = self._run_service(python, ["setup", "--port", str(port)], service_root)
            self.assertTrue(Path(setup["env_file"]).is_file())
            clip = _generate_multitrack_clip(service_root / "media")
            subprocess.run([
                "ffmpeg", "-loglevel", "error", "-i", str(clip), "-t", "18", "-map", "0",
                "-c", "copy", str(clip.with_name("Other Title.mp4")),
            ], check=True, timeout=30)
            scan = self._run_service(python, ["scan"], service_root)
            self.assertGreaterEqual(scan["scanned"], 1)
            self.assertGreaterEqual(scan["offers_published"], 1)
            start = self._run_service(python, ["start"], service_root)
            self.assertTrue(start.get("running"))
            health = self._run_service(python, ["health"], service_root)
            self.assertTrue(health.get("ok"))
            self.assertEqual(health.get("origin"), origin)

            # Read only the disposable service's private env file for login
            # credentials; never print them.
            env_entries: dict[str, str] = {}
            for line in Path(setup["env_file"]).read_text(encoding="utf-8").splitlines():
                if line and not line.startswith("#") and "=" in line:
                    key, value = line.split("=", 1)
                    env_entries[key] = value
            username = env_entries["OZMA_MEDIA_SERVICE_LOGIN_USERNAME"]
            password = env_entries["OZMA_MEDIA_SERVICE_LOGIN_PASSWORD"]

            # Exercise the real CLI login helper (password via getpass) against
            # the packaged service; it must create a new 0600 token file
            # without printing secrets and without overwriting.
            token_path = workdir / "media.token"
            login_stdout = io.StringIO()
            login_stderr = io.StringIO()
            with mock.patch("getpass.getpass", return_value=password) as fake_getpass, \
                 contextlib.redirect_stdout(login_stdout), contextlib.redirect_stderr(login_stderr):
                login_code = cli.main([
                    "--login",
                    "--base-url", origin,
                    "--username", username,
                    "--token-out", str(token_path),
                ])
            self.assertEqual(login_code, 0, login_stderr.getvalue())
            fake_getpass.assert_called_once_with("Ozma media password: ")
            self.assertEqual(os.stat(token_path).st_mode & 0o777, 0o600)
            token_value = token_path.read_text(encoding="utf-8").strip()
            self.assertTrue(token_value)
            login_output = login_stdout.getvalue() + login_stderr.getvalue()
            self.assertNotIn(token_value, login_output)
            self.assertNotIn(password, login_output)
            # A second login cannot overwrite the existing token file.
            with mock.patch("getpass.getpass", return_value=password) as second_prompt, \
                 contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
                second_code = cli.main([
                    "--login", "--base-url", origin, "--username", username,
                    "--token-out", str(token_path),
                ])
            self.assertEqual(second_code, 1)
            second_prompt.assert_not_called()
            self.assertEqual(token_path.read_text(encoding="utf-8").strip(), token_value)

            config = NativeConfig(
                native_bin=str(RELEASE_NATIVE),
                base_url=origin,
                token_file=str(token_path),
                state_dir=str(workdir / "desktop-state"),
                destination="local",
                headless=True,
            )
            config.validate()
            declarations = load_declarations()
            document = export_document(declarations)
            backend = NativeBackend(config)
            root_tk = tk.Tk()
            app = MediaDesktopApp(
                root_tk,
                declarations,
                document["widgets"],
                backend,
                controller_label=config.base_url,
            )
            backend.start()

            def pump():
                if app.closed:
                    return
                try:
                    root_tk.update()
                except tk.TclError:
                    pass

            def wait(predicate, timeout=20.0, message="condition"):
                wait_until(predicate, timeout=timeout, pump=pump, message=message)
                if os.environ.get("OZMA_DESKTOP_TRACE") == "1":
                    print(f"{message}: {app.status.state} {app.status.position_ms} ms", flush=True)

            wait(lambda: app.connected and app.status.state == "idle", message="release native REPL idle")

            app.continue_button.invoke()
            wait(lambda: not app.catalog_busy, message="empty Continue Watching")
            self.assertIn("No unfinished", app.activity_var.get())

            # Browse the synthetic library, select the exact edition.
            app._do_browse()
            wait(lambda: not app.catalog_busy and app.results_list.size() == 2, message="packaged browse result")
            self.assertIn("Demo Clip", " ".join(app.results_list.get(0, tk.END)))
            app.search_var.set("No matching title")
            app.search_button.invoke()
            wait(lambda: not app.catalog_busy, message="packaged empty search")
            self.assertEqual(app.results_list.size(), 0)
            app.search_var.set("Demo")
            app.search_button.invoke()
            wait(lambda: not app.catalog_busy and app.results_list.size() == 1, message="packaged search")
            self.assertFalse(app.error_var.get(), app.error_var.get())
            app._select_result_index(0)
            app._do_select()
            wait(lambda: not app.catalog_busy and app.selected_offer is not None, message="packaged exact edition")
            offer = app.selected_offer
            assert offer is not None
            work_id = offer["work_id"]
            edition_id = offer["edition_id"]
            self.assertEqual(app.work_var.get(), work_id)
            self.assertEqual(app.edition_var.get(), edition_id)

            # The graphical audio/subtitle pickers are populated asynchronously
            # from the real native CLI tracks <offer_id> --json against the
            # packaged service (two audio tracks, one burn-in-supported subtitle).
            wait(
                lambda: not app.tracks_busy and app.tracks is not None
                and app.tracks.offer_id == offer["offer_id"],
                timeout=30.0,
                message="packaged tracks picker populated from real native tracks --json",
            )
            self.assertEqual([t.stream_index for t in app.audio_tracks], [1, 2])
            self.assertEqual([t.stream_index for t in app.subtitle_tracks], [3])
            self.assertTrue(app.subtitle_tracks[0].hls_burn_in_supported)
            self.assertIsNone(app.subtitle_tracks[0].hls_burn_in_reason)
            audio_labels = dict(app._audio_label_to_index)
            audio_2_label = next(label for label, index in audio_labels.items() if index == 2)
            audio_labels_by_index = {index: label for label, index in audio_labels.items()}
            self.assertIn("eng", audio_labels_by_index[1])
            self.assertIn("jpn", audio_2_label)
            subtitle_3_label = next(
                label for label, index in app._subtitle_label_to_index.items() if index == 3
            )
            self.assertIn("burn-in supported", subtitle_3_label)
            self.assertIn("1 burn-in supported", app.tracks_status_var.get())

            # Direct playback through the release native CLI, real headless mpv
            # and the packaged service.
            app._activate_task("media.play")
            wait(
                lambda: app.status.state == "playing" and app.pending_task_id is None and app.command_busy is None,
                timeout=25.0,
                message="direct playback observed playing",
            )
            self.assertEqual(app.status.encoder_id, "direct")
            self.assertEqual(app.status.hls_session_id, "")
            self.assertGreater(app.status.mpv_pid, 0)
            direct_start = app.status.position_ms
            wait(lambda: app.status.position_ms > direct_start + 100, timeout=10.0,
                 message="direct playback position advances")
            app._activate_task("media.pause")
            wait(lambda: app.status.state == "paused" and app.pending_task_id is None, message="direct paused")
            app.seek_var.set("bad time")
            app.seek_apply_button.invoke()
            self.assertTrue(app.error_var.get())
            self.assertIsNone(app.command_busy)
            app.seek_var.set("00:08")
            app.seek_apply_button.invoke()
            wait(lambda: app.status.state == "paused" and app.pending_task_id is None
                 and abs(app.status.position_ms - 8000) < 500, message="corrected paused seek")
            self.assertFalse(app.error_var.get(), app.error_var.get())
            app.task_buttons["media.resume"].invoke()
            wait(lambda: app.status.state == "playing" and app.status.position_ms > 8200
                 and app.pending_task_id is None, message="direct resume advances after seek")
            app._activate_task("media.stop")
            wait(lambda: app.status.state == "closed" and app.pending_task_id is None and app.command_busy is None,
                 timeout=20.0, message="direct stopped")

            # A real catalog outage must leave the window usable and allow retry.
            app.search_var.set("Other Title")
            app.search_button.invoke()
            wait(lambda: not app.catalog_busy and app.results_list.size() == 1, message="Other Title only")
            app._on_result_activate()
            wait(lambda: not app.catalog_busy and app.selected_offer and app.tracks,
                 message="Other Title resolved")
            other = (app.work_var.get(), app.edition_var.get())
            self.assertNotEqual(other[0], work_id)
            self.assertNotEqual(other[1], edition_id)
            self._run_service(python, ["stop"], service_root)
            app.continue_button.invoke()
            wait(lambda: not app.catalog_busy, message="catalog outage")
            self.assertIn("continue-watching failed", app.error_var.get())
            self.assertIn("Other Title", app.results_list.get(0))
            self.assertEqual((app.work_var.get(), app.edition_var.get()), other)
            self.assertTrue(app.task_buttons["media.play"].instate(["!disabled"]))
            self.assertTrue(app.continue_button.instate(["!disabled"]))
            self.assertEqual(app.results_list.size(), 1)
            self.assertEqual(app.status.state, "closed")
            self._run_service(python, ["start"], service_root)
            self._run_service(python, ["health"], service_root)
            app.continue_button.invoke()
            wait(lambda: not app.catalog_busy, message="retry after service restart")
            self.assertFalse(app.error_var.get(), app.error_var.get())
            self.assertIn("Resume at", app.results_list.get(0))
            self.assertIn("Demo Clip", app.results_list.get(0))
            self.assertFalse(app.results_list.curselection())
            self.assertEqual((app.work_var.get(), app.edition_var.get()), ("", ""))
            self.assertIsNone(app.selected_offer)
            self.assertIsNone(app.tracks)
            self.assertTrue(app.task_buttons["media.play"].instate(["disabled"]))
            with mock.patch.object(backend, "submit_control") as send:
                app.task_buttons["media.play"].invoke()
                app._activate_task("media.play")
                send.assert_not_called()
            app._on_result_activate()
            wait(lambda: not app.catalog_busy and app.selected_offer and app.tracks,
                 message="retry cleared old target; explicit Demo Clip selection")
            self.assertEqual((app.work_var.get(), app.edition_var.get()), (work_id, edition_id))
            self.assertEqual(app.status.state, "closed")

            # Reopen with an empty local state directory to prove controller resume.
            app.request_close()
            wait(lambda: app.closed, message="first desktop shutdown")
            self.assertTrue(app.closed_cleanly and backend.wait_shutdown(10.0))
            backend = NativeBackend(replace(config, state_dir=str(workdir / "fresh-state")))
            root_tk = tk.Tk()
            app = MediaDesktopApp(root_tk, declarations, document["widgets"], backend,
                                  controller_label=config.base_url)
            backend.start()
            wait(lambda: app.connected and app.status.state == "idle", message="restarted owner")
            app.continue_button.invoke()
            wait(lambda: not app.catalog_busy, message="saved Continue Watching list")
            self.assertFalse(app.error_var.get(), app.error_var.get())
            self.assertEqual(app.results_list.size(), 1)
            self.assertIn("Demo Clip · Resume at", app.results_list.get(0))
            saved = app.catalog_items[0]["position_ms"]
            if os.environ.get("OZMA_DESKTOP_TRACE") == "1":
                print(f"Continue Watching saved {saved} ms", flush=True)
            self.assertGreaterEqual(saved, 8000)
            app._on_result_activate()
            wait(lambda: not app.catalog_busy and app.selected_offer and app.tracks and not app.tracks_busy,
                 message="Continue Watching exact selection")
            self.assertEqual(app.work_var.get(), work_id)
            self.assertEqual(app.edition_var.get(), edition_id)
            self.assertEqual(app.status.state, "idle")
            app.task_buttons["media.play"].invoke()
            wait(lambda: app.status.state == "playing" and app.pending_task_id is None,
                 message="resumed direct playback")
            self.assertLess(abs(app.status.position_ms - saved), 2000)
            wait(lambda: app.status.position_ms > saved + 500, message="resumed position advances")
            app.task_buttons["media.stop"].invoke()
            wait(lambda: app.status.state == "closed" and app.pending_task_id is None,
                 message="resumed direct stopped")

            # HLS playback with declared audio/subtitle stream indices passed
            # to the native CLI as --hls --audio 2 --subtitle 3. The packaged
            # service selects track index 2 and burns subtitle stream index 3.
            app.hls_var.set(True)
            app.start_over_var.set(True)
            pump()
            self.assertFalse(app._widget_disabled(app.audio_entry))
            self.assertFalse(app._widget_disabled(app.subtitle_entry))
            # Choose through the real graphical picker labels populated above.
            app.audio_var.set(audio_2_label)
            app.subtitle_var.set(subtitle_3_label)
            self.assertEqual(app.selected_audio_index, 2)
            self.assertEqual(app.selected_subtitle_index, 3)
            app._activate_task("media.play")
            self.assertIn("[HLS audio=2 subtitle=3]", app.activity_var.get())
            wait(
                lambda: app.status.state == "playing"
                and app.pending_task_id is None
                and app.command_busy is None
                and bool(app.status.hls_session_id),
                timeout=90.0,
                message="HLS playback observed playing",
            )
            hls_session = app.status.hls_session_id
            self.assertTrue(hls_session)
            self.assertEqual(app.status.encoder_id, hls_session)
            self.assertNotEqual(app.status.encoder_id, "direct")
            self.assertEqual(app.status.destination_id, "local")
            self.assertGreater(app.status.mpv_pid, 0)
            hls_start = app.status.position_ms
            self.assertLess(hls_start, 3000, "Start from beginning overrides saved progress")
            wait(lambda: app.status.position_ms > hls_start + 100, timeout=15.0,
                 message="HLS playback position advances")
            app._activate_task("media.pause")
            wait(lambda: app.status.state == "paused" and app.pending_task_id is None, message="HLS paused")
            app._activate_task("media.stop")
            wait(lambda: app.status.state == "closed" and app.pending_task_id is None and app.command_busy is None,
                 timeout=20.0, message="HLS stopped")

            # Progress was persisted through the packaged controller.
            progress_url = (
                f"{origin}/api/v1/media/progress?work_id={work_id}&edition_id={edition_id}"
            )
            request = Request(progress_url, headers={"Authorization": f"Bearer {token_value}"})
            with urlopen(request, timeout=10) as response:
                progress_body = json.loads(response.read().decode("utf-8"))
            self.assertIn("progress", progress_body)

            # No secret leaks into Tk state or desktop state files.
            for text in (
                app.playback_state_var.get(),
                app.detail_var.get(),
                app.activity_var.get(),
                app.error_var.get(),
                app.offer_var.get(),
            ):
                self.assertNotIn(token_value, text)
                self.assertNotIn(password, text)
            for path in workdir.rglob("*"):
                if path.is_file() and path != token_path:
                    content = path.read_text(encoding="utf-8", errors="ignore")
                    self.assertNotIn(token_value, content)
                    self.assertNotIn(password, content)

            app.request_close()
            wait(lambda: app.closed, timeout=12.0, message="packaged app closed")
            self.assertTrue(app.closed_cleanly)
            self.assertTrue(backend.wait_shutdown(10.0))
            self.assertIsNotNone(backend.repl._proc.poll())
        finally:
            if app is not None and not app.closed:
                try:
                    app.request_close()
                except tk.TclError:
                    pass
                deadline = time.monotonic() + 8.0
                while time.monotonic() < deadline and not app.closed:
                    try:
                        root_tk.update()
                    except (tk.TclError, AttributeError):
                        break
                    time.sleep(0.01)
            if backend is not None:
                backend.wait_shutdown(8.0)
            if root_tk is not None and app is not None and not app.closed:
                try:
                    root_tk.destroy()
                except tk.TclError:
                    pass
            service_python = locals().get("python") or sys.executable
            try:
                stop_results.append(self._run_service(service_python, ["stop"], service_root, timeout=30.0))
            except Exception as exc:  # noqa: BLE001
                stop_results.append({"ok": False, "error": str(exc)})
        self.assertTrue(stop_results and stop_results[-1].get("ok"), stop_results)


if __name__ == "__main__":
    unittest.main()
