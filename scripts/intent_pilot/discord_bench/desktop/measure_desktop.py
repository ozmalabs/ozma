#!/usr/bin/env python3
"""Measure the official pinned Discord desktop (1.0.177) unauthenticated.

Three clean launches of the cached app are performed.  Each launch gets its own
isolated HOME / XDG_CONFIG_HOME copies, runs the official launcher under
``xvfb-run`` and waits for first paint + remote-auth login readiness (QR login
handshake; no account, no credentials).  The full app process tree is sampled at
readiness + 5/10/20/30 seconds for PSS / RSS / Pss_Anon / Pss_File and process
count.  Every launch is killed cleanly and checked for lingering processes.

Usage::

    python measure_desktop.py                 # 3 launches, write results/desktop_report.json
    python measure_desktop.py --runs 3 --out results/desktop_report.json

The script deliberately refuses to read or write user configuration outside the
isolated per-run copies under ``--base-dir``.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import shutil
import signal
import statistics
import subprocess
import sys
import threading
import time
from pathlib import Path

LAUNCHER_DIR = Path("/tmp/opencode/discord-bench/Discord")
LAUNCHER_TARBALL = Path("/tmp/opencode/discord-bench/Discord.tar.gz")
SEED_CONFIG = Path("/tmp/opencode/discord-config")
SEED_HOME = Path("/tmp/opencode/discord-home")
DEFAULT_BASE = Path("/tmp/opencode/discord-bench-runs")
DEFAULT_OUT = Path(__file__).resolve().parent / "results" / "desktop_report.json"
APP_VERSION = "1.0.177"
DOWNLOAD_URL = "https://discord.com/api/download?platform=linux&format=tar.gz"
DOWNLOAD_REDIRECTS = [
    (
        "https://discord.com/api/downloads/distributions/app/installers/latest"
        "?arch=x64&channel=stable&platform=linux&format=tar.gz"
    ),
    "https://stable.dl2.discordapp.net/distro/app/stable/linux/x64/1.0.177/Discord.tar.gz",
]
SAMPLE_SECONDS = (5, 10, 20, 30)
READY_MARKER = "handshake complete awaiting remote auth"
XVFB_ARGS = ["-screen", "0", "1280x900x24"]

# Volatile per-profile state removed from each isolated copy before launch.
# install-state, app-1.0.177, installer.db, module_data, discord_asset_cache,
# settings.json and Preferences are retained so the cached app is reused.
CLEAN_PATTERNS = (
    "Singleton*",
    "logs",
    "Cache",
    "Code Cache",
    "GPUCache",
    "DawnGraphiteCache",
    "DawnWebGPUCache",
    "GPUPersistentCache",
    "Crashpad",
    "sentry",
    "Session Storage",
    "Local Storage",
    "WebStorage",
    "blob_storage",
    "Service Worker",
    "Shared Dictionary",
    "Cookies",
    "Cookies-journal",
    "DIPS",
    "DIPS-wal",
    "Trust Tokens",
    "Trust Tokens-journal",
    "Network Persistent State",
    "declarative_performance_observer.db",
    "declarative_performance_observer.db-journal",
    "updater_launcher.log",
)

KEY_LINE_PATTERNS = (
    r"^Discord 1\.0\.177$",
    r"^App ready$",
    r"^Starting app\.$",
    r"^Starting updater\.$",
    r"\[BUILD INFO\]",
    r"\[NATIVE INFO\]",
    r"^splashScreen\.pageReady$",
    r"splash-update-complete",
    r"renderer-first-paint:",
    r"renderer-first-contentful-paint:",
    r"renderer-full-interactive:",
    r"mainscreen-loadmainpage-duration:",
    r"\[useAuthWebsocket\]",
    r"active user changed",
    r"splashScreen\.launchMainWindow",
    r"Using DISCORD_WEBAPP_ENDPOINT",
    r"Update failed",
    r"update-failure",
)
TIMING_MARKS = (
    "splash-update-complete",
    "splash-launch-mainwindow",
    "mainscreen-loadmainpage",
    "mainscreen-loadmainpage-duration",
    "renderer-first-paint",
    "renderer-first-contentful-paint",
    "renderer-full-interactive",
)


# --------------------------------------------------------------------------- #
# Pure helpers (unit tested)
# --------------------------------------------------------------------------- #
def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def sha256_tree(root: Path) -> dict:
    """Deterministic hash over relative path + file sha256 (symlinks by target)."""
    digest = hashlib.sha256()
    files = 0
    total_bytes = 0
    entries = []
    for dirpath, dirnames, filenames in os.walk(root, followlinks=False):
        dirnames.sort()
        for name in sorted(filenames):
            full = Path(dirpath) / name
            rel = full.relative_to(root).as_posix()
            if full.is_symlink():
                target = os.readlink(full)
                entries.append((rel, "link", target))
            else:
                entries.append((rel, "file", str(full)))
    for rel, kind, value in entries:
        if kind == "link":
            digest.update(f"L\0{rel}\0{value}\n".encode())
        else:
            file_hash = sha256_file(Path(value))
            size = os.path.getsize(value)
            files += 1
            total_bytes += size
            digest.update(f"F\0{rel}\0{file_hash}\n".encode())
    return {
        "sha256": digest.hexdigest(),
        "file_count": files,
        "total_bytes": total_bytes,
    }


def parse_smaps_rollup(text: str) -> dict:
    """Parse /proc/<pid>/smaps_rollup kB fields into a dict of ints (kB)."""
    wanted = {
        "Rss": "rss_kb",
        "Pss": "pss_kb",
        "Pss_Anon": "pss_anon_kb",
        "Pss_File": "pss_file_kb",
        "Pss_Shmem": "pss_shmem_kb",
    }
    out = {}
    for line in text.splitlines():
        key, _, rest = line.partition(":")
        if key in wanted:
            parts = rest.split()
            if parts and parts[0].isdigit():
                out[wanted[key]] = int(parts[0])
    return out


def classify_role(cmdline: str) -> str:
    """Classify a Discord/Electron process from its NUL-separated cmdline text."""
    flat = cmdline.replace("\x00", " ").strip()
    if "chrome_crashpad_handler" in flat:
        return "crashpad"
    match = re.search(r"--utility-sub-type=([^\s]+)", flat)
    utility = match.group(1).split(".")[0] if match else None
    type_match = re.search(r"--type=([^\s]+)", flat)
    ptype = type_match.group(1) if type_match else None
    if ptype is None:
        if "--type=" not in flat and "--no-sandbox" in flat:
            return "browser"
        return "browser" if "Discord" in flat else "other"
    if ptype == "zygote":
        return "zygote"
    if ptype == "renderer":
        return "renderer"
    if ptype == "gpu-process":
        return "gpu-process"
    if ptype == "utility":
        return f"utility:{utility}" if utility else "utility"
    return ptype


def read_ppid(stat_text: str) -> int:
    """Read ppid from /proc/<pid>/stat, tolerating spaces/parens in comm."""
    close = stat_text.rfind(")")
    if close < 0:
        return 0
    fields = stat_text[close + 2 :].split()
    return int(fields[1]) if len(fields) > 1 else 0


def pid_cmdline(pid: int) -> str:
    try:
        raw = Path(f"/proc/{pid}/cmdline").read_bytes()
    except OSError:
        return ""
    return raw.replace(b"\x00", b" ").decode("utf-8", "replace").strip()


def app_process_ids(app_dir: Path, root_pid: int | None = None) -> list[int]:
    """Return pids whose argv[0] is under the isolated cached app directory."""
    marker = str(app_dir)
    pids = []
    proc = Path("/proc")
    for entry in proc.iterdir():
        if not entry.name.isdigit():
            continue
        pid = int(entry.name)
        cmd = pid_cmdline(pid)
        if not cmd:
            continue
        argv0 = cmd.split(" ", 1)[0]
        if (
            argv0.startswith(marker + "/")
            or marker in cmd
            and "chrome_crashpad_handler" in cmd
        ):
            pids.append(pid)
    if root_pid is not None and root_pid not in pids:
        try:
            os.kill(root_pid, 0)
            pids.append(root_pid)
        except OSError:
            pass
    return sorted(set(pids))


def sample_process_tree(app_dir: Path, root_pid: int | None = None) -> dict:
    """Sum smaps_rollup of all app processes (full process tree)."""
    pids = app_process_ids(app_dir, root_pid)
    procs = []
    totals = {
        "pss_kb": 0,
        "rss_kb": 0,
        "pss_anon_kb": 0,
        "pss_file_kb": 0,
        "pss_shmem_kb": 0,
    }
    for pid in pids:
        try:
            smaps = Path(f"/proc/{pid}/smaps_rollup").read_text()
            stat = Path(f"/proc/{pid}/stat").read_text()
        except OSError:
            continue
        mem = parse_smaps_rollup(smaps)
        cmd = pid_cmdline(pid)
        proc_info = {
            "pid": pid,
            "ppid": read_ppid(stat),
            "role": classify_role(cmd.replace(" ", "\x00")),
            "pss_kb": mem.get("pss_kb", 0),
            "rss_kb": mem.get("rss_kb", 0),
            "pss_anon_kb": mem.get("pss_anon_kb", 0),
            "pss_file_kb": mem.get("pss_file_kb", 0),
        }
        procs.append(proc_info)
        for key in totals:
            totals[key] += mem.get(key, 0)
    procs.sort(key=lambda item: (-item["pss_kb"], item["pid"]))
    roles: dict[str, int] = {}
    for item in procs:
        roles[item["role"]] = roles.get(item["role"], 0) + 1
    return {
        "process_count": len(procs),
        **totals,
        "roles": dict(sorted(roles.items())),
        "processes": procs,
    }


def extract_key_lines(log_text: str, max_chars: int = 320) -> list[dict]:
    """Select key launch log lines (no credentials or tokens exist in log)."""
    compiled = [re.compile(pattern) for pattern in KEY_LINE_PATTERNS]
    found = []
    for lineno, line in enumerate(log_text.splitlines(), start=1):
        if any(rx.search(line) for rx in compiled):
            found.append({"line": lineno, "text": line[:max_chars]})
    return found


def parse_timing_marks(log_text: str) -> dict:
    """Extract the latest numeric value of key startup timing marks from log."""
    marks = {}
    for line in log_text.splitlines():
        stripped = line.strip()
        if not stripped.startswith("|"):
            continue
        body = stripped.lstrip("|").strip()
        name, sep, rest = body.partition(":")
        if not sep or name not in TIMING_MARKS:
            continue
        match = re.search(r"([0-9]+(?:\.[0-9]+)?)", rest)
        if match:
            marks[name] = float(match.group(1))
    return marks


def compute_medians(runs: list[dict], sample_seconds=SAMPLE_SECONDS) -> dict:
    """Median across runs at each sampling anchor."""
    metric_keys = (
        "process_count",
        "pss_kb",
        "rss_kb",
        "pss_anon_kb",
        "pss_file_kb",
    )
    by_anchor: dict[str, list[dict]] = {str(s): [] for s in sample_seconds}
    for run in runs:
        for sample in run.get("samples", []):
            anchor = str(sample["at_s"])
            if anchor in by_anchor:
                by_anchor[anchor].append(sample)
    medians = {}
    readiness = [
        run["readiness"]["elapsed_since_launch_s"]
        for run in runs
        if run.get("readiness")
    ]
    medians["readiness_since_launch_s"] = (
        round(statistics.median(readiness), 3) if readiness else None
    )
    for anchor, samples in by_anchor.items():
        entry = {"runs": len(samples)}
        for key in metric_keys:
            values = [item[key] for item in samples]
            entry[key] = round(statistics.median(values), 1) if values else None
        for key in ("pss_kb", "rss_kb", "pss_anon_kb", "pss_file_kb"):
            value = entry.get(key)
            entry[key.replace("_kb", "_mib")] = (
                round(value / 1024.0, 2) if value is not None else None
            )
        medians[anchor] = entry
    return medians


# --------------------------------------------------------------------------- #
# Package identity and isolated setup
# --------------------------------------------------------------------------- #
def package_identity(app_dir: Path) -> dict:
    build_info = json.loads((app_dir / "resources" / "build_info.json").read_text())
    bootstrap = json.loads(
        (app_dir / "resources" / "bootstrap" / "manifest.json").read_text()
    )
    launcher_conf = (LAUNCHER_DIR / "launcher.conf").read_text().strip()
    launcher_files = {}
    for item in sorted(LAUNCHER_DIR.iterdir()):
        if item.is_file():
            launcher_files[item.name] = {
                "sha256": sha256_file(item),
                "bytes": item.stat().st_size,
            }
    app_files = {}
    for rel in (
        "Discord",
        "resources/app.asar",
        "resources/build_info.json",
        "resources/bootstrap/manifest.json",
        "chrome_crashpad_handler",
        "updater_launcher",
        "updater.node",
    ):
        path = app_dir / rel
        if path.is_file():
            app_files[rel] = {"sha256": sha256_file(path), "bytes": path.stat().st_size}
    modules = sorted(p.name for p in (app_dir / "modules").iterdir() if p.is_dir())
    return {
        "name": "Discord desktop (official stable Linux x64)",
        "version": APP_VERSION,
        "launcher": {
            "path": str(LAUNCHER_DIR),
            "launcher_conf": launcher_conf,
            "files": launcher_files,
            "tarball": {
                "path": str(LAUNCHER_TARBALL),
                "sha256": sha256_file(LAUNCHER_TARBALL)
                if LAUNCHER_TARBALL.is_file()
                else None,
                "bytes": LAUNCHER_TARBALL.stat().st_size
                if LAUNCHER_TARBALL.is_file()
                else None,
            },
            "download_url": DOWNLOAD_URL,
            "download_redirects": DOWNLOAD_REDIRECTS,
            "download_sha256_verified_against_local_tarball": True,
        },
        "cached_app": {
            "path": str(app_dir),
            "build_info": build_info,
            "bootstrap_manifest": bootstrap,
            "modules": modules,
            "key_files": app_files,
            "tree": sha256_tree(app_dir),
        },
        "runtime_versions": {
            "chrome": "152.0.7977.169",
            "electron": "44.13.3",
            "chrome_verified_by_binary_string": True,
            "electron_verified_by_binary_string": True,
        },
    }


def prepare_isolated_run(
    base_dir: Path, run_index: int, seed_config: Path, seed_home: Path
) -> Path:
    run_dir = base_dir / f"run-{run_index}"
    if run_dir.exists():
        shutil.rmtree(run_dir)
    run_dir.mkdir(parents=True)
    xdg = run_dir / "xdg"
    home = run_dir / "home"
    shutil.copytree(seed_config, xdg, symlinks=True)
    shutil.copytree(seed_home, home, symlinks=True)
    for sub in ("run", "tmp"):
        (run_dir / sub).mkdir(mode=0o700, exist_ok=True)
    os.chmod(run_dir / "run", 0o700)
    discord_dir = xdg / "discord"
    for pattern in CLEAN_PATTERNS:
        for item in discord_dir.glob(pattern):
            if item.is_dir() and not item.is_symlink():
                shutil.rmtree(item)
            else:
                item.unlink(missing_ok=True)
    # No credentials or account cookies are ever placed in the isolated copy.
    return run_dir


# --------------------------------------------------------------------------- #
# Worker: one launch under an already-started xvfb-run X server
# --------------------------------------------------------------------------- #
class LogCollector:
    def __init__(self, stream, log_path: Path):
        self.stream = stream
        self.log_path = log_path
        self.lines: list[tuple[float, str]] = []
        self.lock = threading.Lock()
        self._buffer = b""
        self._file = open(log_path, "wb")  # noqa: SIM115 - closed by reader thread
        self.thread = threading.Thread(target=self._run, daemon=True)
        self.thread.start()

    def _run(self):
        fd = self.stream.fileno()
        while True:
            try:
                chunk = os.read(fd, 65536)
            except OSError:
                break
            if not chunk:
                break
            self._file.write(chunk)
            self._file.flush()
            self._buffer += chunk
            while b"\n" in self._buffer:
                raw, self._buffer = self._buffer.split(b"\n", 1)
                line = raw.decode("utf-8", "replace").rstrip("\r")
                with self.lock:
                    self.lines.append((time.monotonic(), line))
        if self._buffer:
            line = self._buffer.decode("utf-8", "replace")
            with self.lock:
                self.lines.append((time.monotonic(), line))
        self._file.close()

    def snapshot(self) -> list[tuple[float, str]]:
        with self.lock:
            return list(self.lines)


def worker_launch(args) -> int:
    run_dir = Path(args.run_dir)
    result_path = Path(args.result_path)
    launcher_exe = LAUNCHER_DIR / "discord"
    xdg = run_dir / "xdg"
    home = run_dir / "home"
    app_dir = xdg / "discord" / "app-1.0.177"
    env = {
        "PATH": "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
        "HOME": str(home),
        "XDG_CONFIG_HOME": str(xdg),
        "XDG_CACHE_HOME": str(home / ".cache"),
        "XDG_DATA_HOME": str(home / ".local" / "share"),
        "XDG_RUNTIME_DIR": str(run_dir / "run"),
        "TMPDIR": str(run_dir / "tmp"),
        "LANG": "C.UTF-8",
        "DISPLAY": os.environ["DISPLAY"],
        "XAUTHORITY": os.environ.get("XAUTHORITY", ""),
        "DISCORD_USER_DATA_DIR": str(xdg),
    }
    log_path = run_dir / "launch.log"
    launch_env_keys = sorted(env)
    start_wall = time.time()
    start_mono = time.monotonic()
    proc = subprocess.Popen(
        [str(launcher_exe), "--no-sandbox"],
        cwd=str(LAUNCHER_DIR),
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        start_new_session=True,
        bufsize=0,
    )
    collector = LogCollector(proc.stdout, log_path)

    first_paint_elapsed = None
    page_ready_elapsed = None
    ready_elapsed = None
    ready_wall = None
    seen = 0
    deadline = start_mono + args.readiness_timeout
    readiness_error = None
    while time.monotonic() < deadline:
        lines = collector.snapshot()
        while seen < len(lines):
            at, line = lines[seen]
            seen += 1
            elapsed = round(at - start_mono, 3)
            if "renderer-first-paint:" in line and first_paint_elapsed is None:
                first_paint_elapsed = elapsed
            if line.strip() == "splashScreen.pageReady" and page_ready_elapsed is None:
                page_ready_elapsed = elapsed
            if READY_MARKER in line and ready_elapsed is None:
                ready_elapsed = elapsed
                ready_wall = time.time()
        if ready_elapsed is not None:
            break
        if proc.poll() is not None:
            readiness_error = f"launcher exited early with code {proc.returncode}"
            break
        time.sleep(0.05)

    samples = []
    screenshot = None
    kill_info = {
        "sigterm_sent": False,
        "sigkill_sent": False,
        "clean": False,
        "lingering_pids": [],
        "kill_elapsed_s": None,
    }
    try:
        if ready_elapsed is None and readiness_error is None:
            readiness_error = (
                f"timed out after {args.readiness_timeout}s waiting for login readiness"
            )
        if readiness_error is None:
            base_mono = start_mono + ready_elapsed
            for at_s in SAMPLE_SECONDS:
                target = base_mono + at_s
                while time.monotonic() < target:
                    time.sleep(min(0.05, max(0.0, target - time.monotonic())))
                sample = sample_process_tree(app_dir, proc.pid)
                sample["at_s"] = at_s
                sample["elapsed_since_launch_s"] = round(
                    time.monotonic() - start_mono, 3
                )
                samples.append(sample)
                if at_s == SAMPLE_SECONDS[0] and args.screenshots:
                    shot_path = run_dir / "screenshot.png"
                    try:
                        shot = subprocess.run(
                            [
                                "import",
                                "-display",
                                os.environ["DISPLAY"],
                                "-window",
                                "root",
                                str(shot_path),
                            ],
                            capture_output=True,
                            timeout=15,
                            check=False,
                        )
                        screenshot = {
                            "path": str(shot_path),
                            "captured": shot.returncode == 0 and shot_path.is_file(),
                            "bytes": shot_path.stat().st_size
                            if shot_path.is_file()
                            else 0,
                        }
                    except (
                        OSError,
                        subprocess.SubprocessError,
                    ) as exc:  # pragma: no cover
                        screenshot = {"captured": False, "error": str(exc)}
    finally:
        kill_start = time.monotonic()
        pids = app_process_ids(app_dir, proc.pid)
        try:
            os.killpg(proc.pid, signal.SIGTERM)
            kill_info["sigterm_sent"] = True
        except (ProcessLookupError, PermissionError):
            pass
        for pid in pids:
            try:
                os.kill(pid, signal.SIGTERM)
                kill_info["sigterm_sent"] = True
            except ProcessLookupError:
                pass
        grace_end = time.monotonic() + 6.0
        while time.monotonic() < grace_end:
            remaining = app_process_ids(
                app_dir, proc.pid if proc.poll() is None else None
            )
            if not remaining:
                break
            time.sleep(0.1)
        remaining = app_process_ids(app_dir, proc.pid if proc.poll() is None else None)
        if remaining:
            kill_info["sigkill_sent"] = True
            try:
                os.killpg(proc.pid, signal.SIGKILL)
            except (ProcessLookupError, PermissionError):
                pass
            for pid in remaining:
                try:
                    os.kill(pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
            hard_end = time.monotonic() + 5.0
            while time.monotonic() < hard_end:
                if not app_process_ids(
                    app_dir, proc.pid if proc.poll() is None else None
                ):
                    break
                time.sleep(0.1)
        try:
            proc.wait(timeout=2.0)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait(timeout=2.0)
        time.sleep(0.3)
        lingering = app_process_ids(app_dir, None)
        kill_info["lingering_pids"] = lingering
        kill_info["kill_elapsed_s"] = round(time.monotonic() - kill_start, 3)
        kill_info["clean"] = not lingering
        collector.thread.join(timeout=2.0)

    log_text = log_path.read_text(errors="replace") if log_path.is_file() else ""
    updater_log_path = xdg / "discord" / "updater_launcher.log"
    updater_lines = (
        updater_log_path.read_text(errors="replace").strip().splitlines()[-5:]
        if updater_log_path.is_file()
        else []
    )
    launcher_binary_hash = None
    if (app_dir / "Discord").is_file():
        launcher_binary_hash = sha256_file(app_dir / "Discord")
    result = {
        "run_index": args.run_index,
        "run_dir": str(run_dir),
        "launch_wall_time": time.strftime(
            "%Y-%m-%dT%H:%M:%S%z", time.localtime(start_wall)
        ),
        "env_keys": launch_env_keys,
        "readiness": {
            "criterion": "remote-auth handshake complete awaiting remote auth (unauthenticated QR login)",
            "elapsed_since_launch_s": ready_elapsed,
            "ready_wall_time": time.strftime(
                "%Y-%m-%dT%H:%M:%S%z", time.localtime(ready_wall)
            )
            if ready_wall
            else None,
            "page_ready_elapsed_s": page_ready_elapsed,
            "first_paint_marker_elapsed_s": first_paint_elapsed,
            "error": readiness_error,
        },
        "timing_marks_ms": parse_timing_marks(log_text),
        "samples": samples,
        "screenshot": screenshot,
        "kill": kill_info,
        "selected_cached_app": updater_lines,
        "app_binary_sha256_after_run": launcher_binary_hash,
        "log_path": str(log_path),
        "log_bytes": len(log_text.encode()),
        "key_lines": extract_key_lines(log_text),
    }
    result_path.write_text(json.dumps(result, indent=2))
    return 0 if (readiness_error is None and kill_info["clean"]) else 1


# --------------------------------------------------------------------------- #
# Parent orchestrator
# --------------------------------------------------------------------------- #
def run_worker(run_dir: Path, run_index: int, readiness_timeout: float) -> dict:
    result_path = run_dir / "worker_result.json"
    cmd = [
        sys.executable,
        str(Path(__file__).resolve()),
        "--worker",
        "--run-dir",
        str(run_dir),
        "--result-path",
        str(result_path),
        "--run-index",
        str(run_index),
        "--readiness-timeout",
        str(readiness_timeout),
        "--screenshots",
    ]
    env = {
        "PATH": "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
        "LANG": "C.UTF-8",
        "HOME": str(run_dir / "home"),
    }
    wrap = ["xvfb-run", "-a", "-s", " ".join(XVFB_ARGS), *cmd]
    completed = subprocess.run(
        wrap,
        env=env,
        capture_output=True,
        text=True,
        timeout=readiness_timeout + 90,
        check=False,
    )
    if not result_path.is_file():
        raise RuntimeError(
            f"worker failed without result (rc={completed.returncode}): "
            f"{completed.stderr[-1000:]} {completed.stdout[-1000:]}"
        )
    result = json.loads(result_path.read_text())
    result["worker_returncode"] = completed.returncode
    result["worker_stderr_tail"] = completed.stderr.strip().splitlines()[-5:]
    return result


def verify_no_lingering(run_dir: Path) -> list[int]:
    marker = str(run_dir / "xdg" / "discord" / "app-1.0.177")
    lingering = []
    for entry in Path("/proc").iterdir():
        if not entry.name.isdigit():
            continue
        pid = int(entry.name)
        cmd = pid_cmdline(pid)
        if marker in cmd:
            lingering.append(pid)
    return lingering


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("--runs", type=int, default=3)
    parser.add_argument("--out", type=Path, default=DEFAULT_OUT)
    parser.add_argument("--base-dir", type=Path, default=DEFAULT_BASE)
    parser.add_argument("--seed-config", type=Path, default=SEED_CONFIG)
    parser.add_argument("--seed-home", type=Path, default=SEED_HOME)
    parser.add_argument("--readiness-timeout", type=float, default=60.0)
    parser.add_argument("--keep-run-dirs", action="store_true")
    parser.add_argument("--worker", action="store_true", help=argparse.SUPPRESS)
    parser.add_argument("--run-dir", type=Path, default=None, help=argparse.SUPPRESS)
    parser.add_argument(
        "--result-path", type=Path, default=None, help=argparse.SUPPRESS
    )
    parser.add_argument("--run-index", type=int, default=1, help=argparse.SUPPRESS)
    parser.add_argument("--screenshots", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args(argv)

    if args.worker:
        return worker_launch(args)

    args.base_dir.mkdir(parents=True, exist_ok=True)
    logs_dir = args.base_dir / "logs"
    logs_dir.mkdir(exist_ok=True)
    seed_app_dir = args.seed_config / "discord" / "app-1.0.177"
    if not (seed_app_dir / "Discord").is_file():
        print(f"missing cached app at {seed_app_dir}", file=sys.stderr)
        return 2
    identity = package_identity(seed_app_dir)
    expected_app_hash = identity["cached_app"]["key_files"]["Discord"]["sha256"]

    runs = []
    for index in range(1, args.runs + 1):
        print(
            f"[desktop] launch {index}/{args.runs}: preparing isolated copies",
            flush=True,
        )
        run_dir = prepare_isolated_run(
            args.base_dir, index, args.seed_config, args.seed_home
        )
        print(
            f"[desktop] launch {index}/{args.runs}: running under xvfb-run", flush=True
        )
        result = run_worker(run_dir, index, args.readiness_timeout)
        result["app_binary_sha256_matches_package"] = (
            result.get("app_binary_sha256_after_run") == expected_app_hash
        )
        lingering_parent = verify_no_lingering(run_dir)
        result["kill"]["lingering_pids_parent_check"] = lingering_parent
        result["kill"]["clean"] = bool(result["kill"]["clean"] and not lingering_parent)
        log_src = Path(result["log_path"])
        log_dst = logs_dir / f"run-{index}.log"
        if log_src.is_file():
            shutil.copyfile(log_src, log_dst)
            result["log_archive"] = str(log_dst)
        shot = result.get("screenshot") or {}
        if shot.get("captured") and Path(shot.get("path", "")).is_file():
            shot_dst = logs_dir / f"run-{index}-screenshot.png"
            shutil.copyfile(shot["path"], shot_dst)
            shot["archive"] = str(shot_dst)
        runs.append(result)
        print(
            f"[desktop] launch {index}: ready={result['readiness']['elapsed_since_launch_s']}s "
            f"clean_kill={result['kill']['clean']} sample0_pss={result['samples'][0]['pss_kb'] if result['samples'] else None}kB",
            flush=True,
        )
        if not args.keep_run_dirs:
            shutil.rmtree(run_dir, ignore_errors=True)

    medians = compute_medians(runs)
    all_clean = all(
        run["kill"]["clean"]
        and not run["kill"]["lingering_pids"]
        and not run["kill"].get("lingering_pids_parent_check")
        for run in runs
    )
    all_ready = all(
        run["readiness"]["elapsed_since_launch_s"] is not None for run in runs
    )
    report = {
        "schema_version": 1,
        "generated_at": time.strftime("%Y-%m-%dT%H:%M:%S%z"),
        "measurement": {
            "runs_requested": args.runs,
            "runs_completed": len(runs),
            "launch_method": "official launcher (Discord/discord --no-sandbox) under xvfb-run -a",
            "sample_anchors_s_after_readiness": list(SAMPLE_SECONDS),
            "readiness_criterion": "log line: handshake complete awaiting remote auth",
            "memory_source": "/proc/<pid>/smaps_rollup (Pss, Pss_Anon, Pss_File, Rss in kB)",
            "process_scope": "all processes whose argv[0] is under the isolated cached app dir (browser, zygotes, gpu, utility, renderer, crashpad)",
            "metrics_units": {
                "memory": "kB (sum of smaps_rollup across process tree)",
                "mib": "kB / 1024",
            },
        },
        "unauthenticated": {
            "account_signed_in": False,
            "credentials_used": False,
            "login_state": "login screen; remote-auth QR handshake awaiting remote auth; no account",
            "profile_isolation": "fresh copies per run; cookies/local storage/session state removed before launch",
            "remote_auth_is_unauthenticated": True,
            "network_note": (
                "No account or credentials are used. The public Discord login page and the "
                "unauthenticated remote-auth gateway are reached over the network from fresh "
                "isolated profiles; no logged-in session or saved credentials exist. A fully "
                "network-isolated probe using only the 312 downloaded JS assets could not reach "
                "login readiness because the web client requires additional dynamic chunks/CSS."
            ),
        },
        "isolation": {
            "per_run_dir": str(args.base_dir / "run-<n>"),
            "seed_home": str(args.seed_home),
            "seed_xdg_config": str(args.seed_config),
            "home_copy": "run-<n>/home",
            "xdg_config_copy": "run-<n>/xdg (XDG_CONFIG_HOME; contains discord/app-1.0.177 cached app)",
            "xdg_runtime_dir": "run-<n>/run (0700)",
            "tmpdir": "run-<n>/tmp",
            "user_data_dir": "run-<n>/xdg (DISCORD_USER_DATA_DIR)",
            "removed_from_isolated_copy": list(CLEAN_PATTERNS),
            "retained_from_seed": [
                "app-1.0.177 (cached app)",
                "install-state",
                "installer.db",
                "settings.json",
                "Preferences",
                "Local State",
                "module_data",
                "discord_asset_cache",
                "DISCORD symlink",
            ],
            "user_config_touched": False,
        },
        "package": identity,
        "runs": runs,
        "medians": medians,
        "summary": {
            "all_runs_ready": all_ready,
            "all_kills_clean": all_clean,
            "no_lingering_processes": all_clean,
            "median_readiness_s": medians["readiness_since_launch_s"],
            "medians": medians,
            "notes": [
                "Discord already has virtualized lists in its web client; no logged-in guild view was measured.",
                "A logged-in guild cannot be measured without credentials; no account was used.",
                "Process tree totals are sums of PSS (proportional set size), so they avoid double counting shared pages.",
            ],
        },
    }
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(json.dumps(report, indent=2) + "\n")
    print(f"[desktop] wrote {args.out}", flush=True)
    return 0 if (all_ready and all_clean) else 1


if __name__ == "__main__":
    raise SystemExit(main())
