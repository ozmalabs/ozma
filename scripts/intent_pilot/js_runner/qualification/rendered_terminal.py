#!/usr/bin/env python3
"""Rendered terminal equality check for the packaged ozma-rc1 build.

Runs the real pinned Copilot terminal in a disposable PTY inside
``unshare -Urn`` with a private HOME and one reused, sanitized empty work
directory.  Compares pyte-rendered text, cursor and cell styling after an
initial settle and after resize across dispatch enabled, --disable and
--low-memory, with no --stats diagnostics.  Also reports compact normalized
raw-stream counts and byte-difference counts without emitting any terminal
content.

The report contains only hashes, counts, booleans and sanitized labels; no
captured terminal text, raw bytes, paths or credentials are included.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import shutil
import sys
import tempfile
import time
from pathlib import Path

try:
    import pexpect
except ImportError as exc:  # pragma: no cover
    raise SystemExit(f"rendered_terminal requires pexpect: {exc}")

ROOT = Path(__file__).resolve().parent
JS_RUNNER = ROOT.parent
DEFAULT_BUILD = Path("/tmp/opencode/ozma-rc1/build")
DEFAULT_OUTPUT = ROOT / "results/rendered_terminal.json"
TEMP_BASE = Path("/tmp/opencode") if Path("/tmp/opencode").is_dir() else None
UNSHARE = "/usr/bin/unshare"
PROMPT = b"Confirm with number keys"
MODES = {
    "enabled": [],
    "disabled": ["--disable"],
    "low-memory": ["--low-memory"],
}
ALLOWED_ENV_KEYS = (
    "HOME",
    "TMPDIR",
    "XDG_CONFIG_HOME",
    "XDG_CACHE_HOME",
    "XDG_DATA_HOME",
    "XDG_STATE_HOME",
    "PATH",
    "LANG",
    "TERM",
    "COPILOT_AUTO_UPDATE",
    "COPILOT_OFFLINE",
    "HTTP_PROXY",
    "HTTPS_PROXY",
)
CREDENTIAL_ENV_KEYS = {
    "GITHUB_TOKEN",
    "GH_TOKEN",
    "COPILOT_GITHUB_TOKEN",
    "COPILOT_API_KEY",
    "OPENAI_API_KEY",
    "ANTHROPIC_API_KEY",
    "AZURE_OPENAI_API_KEY",
    "AWS_ACCESS_KEY_ID",
    "AWS_SECRET_ACCESS_KEY",
    "GOOGLE_API_KEY",
    "SSH_AUTH_SOCK",
    "GIT_ASKPASS",
    "SSH_ASKPASS",
}
UUID_RE = re.compile(
    rb"[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-"
    rb"[0-9a-fA-F]{4}-[0-9a-fA-F]{12}"
)
ANSI_TOKEN_RE = re.compile(
    rb"(\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|"
    rb"\x1b\[[0-?]*[ -/]*[@-~]|"
    rb"\x1b[@-_])"
)


class Collector:
    def __init__(self):
        self.buf = bytearray()

    def write(self, data):
        if isinstance(data, str):
            data = data.encode("utf-8", "replace")
        self.buf.extend(data)
        return len(data)

    def flush(self):
        return None


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def make_env(scratch: Path, mode: str):
    home = scratch / "homes" / mode
    if home.exists():
        shutil.rmtree(home)
    home.mkdir(parents=True)
    for sub in (".config", ".cache", ".local/share", ".local/state"):
        (home / sub).mkdir(parents=True, exist_ok=True)
    env = {
        "HOME": str(home),
        "TMPDIR": str(home),
        "XDG_CONFIG_HOME": str(home / ".config"),
        "XDG_CACHE_HOME": str(home / ".cache"),
        "XDG_DATA_HOME": str(home / ".local/share"),
        "XDG_STATE_HOME": str(home / ".local/state"),
        "PATH": "/usr/bin:/bin",
        "LANG": "C.UTF-8",
        "TERM": "xterm-256color",
        "COPILOT_AUTO_UPDATE": "false",
        "COPILOT_OFFLINE": "true",
        "HTTP_PROXY": "http://127.0.0.1:1",
        "HTTPS_PROXY": "http://127.0.0.1:1",
    }
    isolation = {
        "private_home_isolated": home.resolve().is_relative_to(scratch.resolve()),
        "private_tmpdir_isolated": Path(env["TMPDIR"])
        .resolve()
        .is_relative_to(scratch.resolve()),
        "credentials_absent": not (CREDENTIAL_ENV_KEYS & set(env)),
        "ambient_env_replaced": sorted(env.keys()) == sorted(ALLOWED_ENV_KEYS),
    }
    return home, env, isolation


def sanitize_work(work: Path):
    work.mkdir(parents=True, exist_ok=True)
    for child in list(work.iterdir()):
        if child.is_dir() and not child.is_symlink():
            shutil.rmtree(child)
        else:
            child.unlink()


def work_is_empty(work: Path) -> bool:
    try:
        return not any(work.iterdir())
    except OSError:
        return False


def pump_quiet(child, collector, quiet: float, max_wait: float, deadline: float):
    last_output = time.monotonic()
    last_length = len(collector.buf)
    started = time.monotonic()
    while time.monotonic() < deadline:
        if time.monotonic() - last_output >= quiet:
            return "settled"
        if time.monotonic() - started >= max_wait:
            return "max_wait"
        try:
            child.read_nonblocking(65536, timeout=0.05)
        except pexpect.TIMEOUT:
            pass
        except pexpect.EOF:
            return "eof"
        if len(collector.buf) != last_length:
            last_length = len(collector.buf)
            last_output = time.monotonic()
    return "deadline"


def pump_until_prompt(child, collector, timeout: float):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if PROMPT in collector.buf:
            return True
        try:
            child.read_nonblocking(65536, timeout=0.05)
        except pexpect.TIMEOUT:
            pass
        except pexpect.EOF:
            break
    return PROMPT in collector.buf


def run_mode(
    build: Path,
    entry: Path,
    mode: str,
    flags: list[str],
    work: Path,
    scratch: Path,
    *,
    initial_size,
    resize_size,
    quiet: float,
    prompt_timeout: float,
):
    sanitize_work(work)
    work_empty_before = work_is_empty(work)
    home, env, isolation = make_env(scratch, mode)
    command = [
        UNSHARE,
        "-Urn",
        "--",
        str(build / "ozma-run"),
        "--host",
        str(build / "ozma-js"),
        "--preload",
        str(build / "dispatch/preload.cjs"),
        "--addon",
        str(build / "libozma_dispatch.so"),
        *flags,
        str(entry),
    ]
    collector = Collector()
    child = None
    initial_raw = b""
    resize_raw = b""
    total_raw = b""
    run = {
        "mode": mode,
        "flags": flags,
        "isolation": isolation,
        "work_empty_before": work_empty_before,
        "stats_flag_absent": "--stats" not in command,
        "unshare_urn": command[:2] == [UNSHARE, "-Urn"],
    }
    try:
        child = pexpect.spawn(
            command[0],
            command[1:],
            env=env,
            cwd=str(work),
            dimensions=(initial_size[0], initial_size[1]),
            timeout=0.1,
            maxread=65536,
            encoding=None,
        )
        child.logfile_read = collector
        run["prompt_seen"] = pump_until_prompt(
            child, collector, timeout=prompt_timeout
        )
        run["initial_settle"] = pump_quiet(
            child,
            collector,
            quiet=quiet,
            max_wait=prompt_timeout,
            deadline=time.monotonic() + prompt_timeout,
        )
        initial_raw = bytes(collector.buf)
        before_resize_len = len(collector.buf)
        child.setwinsize(resize_size[0], resize_size[1])
        run["resize_settle"] = pump_quiet(
            child,
            collector,
            quiet=quiet,
            max_wait=prompt_timeout,
            deadline=time.monotonic() + prompt_timeout,
        )
        resize_raw = bytes(collector.buf)
        run["resize_output_bytes"] = len(resize_raw) - before_resize_len
        run["resize_prompt_redrawn"] = resize_raw.count(PROMPT) > initial_raw.count(
            PROMPT
        )
        interrupts = None
        for count in (1, 2):
            child.sendcontrol("c")
            try:
                index = child.expect([pexpect.EOF, pexpect.TIMEOUT], timeout=1)
            except Exception:
                break
            if index == 0:
                interrupts = count
                break
        run["interrupts_to_exit"] = interrupts
        try:
            while True:
                child.read_nonblocking(65536, timeout=0.05)
        except Exception:
            pass
        child.close(force=True)
        run["exit_status"] = child.exitstatus
        run["signal"] = child.signalstatus
    except Exception as exc:
        run["exception"] = type(exc).__name__
    finally:
        if child is not None:
            try:
                child.close(force=True)
            except Exception:
                pass
        total_raw = bytes(collector.buf)
        run["work_empty_after"] = work_is_empty(work)
        sanitize_work(work)
        shutil.rmtree(home, ignore_errors=True)
    run["_raw"] = {
        "initial_settled": initial_raw,
        "after_resize": resize_raw,
        "full_session": total_raw,
    }
    run["_redactions"] = [
        (str(home), b"<home>"),
        (str(work), b"<work>"),
        (str(scratch), b"<scratch>"),
        (str(build), b"<build>"),
    ]
    return run


def normalize_attrs(attrs):
    return {
        key: getattr(attrs, key, None)
        for key in (
            "fg",
            "bg",
            "bold",
            "italics",
            "underscore",
            "strikethrough",
            "reverse",
            "blink",
        )
    }


def style_tuple(char):
    return (
        char.fg,
        char.bg,
        char.bold,
        char.italics,
        char.underscore,
        char.strikethrough,
        char.reverse,
        char.blink,
    )


def snapshot(pyte, screen):
    display = screen.display
    text_blob = "\n".join(display).encode("utf-8")
    styles = []
    for y in range(screen.lines):
        row = screen.buffer[y]
        for x in range(screen.columns):
            styles.append(style_tuple(row[x]))
    style_blob = json.dumps(styles, separators=(",", ":")).encode("utf-8")
    cursor = {
        "x": screen.cursor.x,
        "y": screen.cursor.y,
        "hidden": screen.cursor.hidden,
        "attrs": normalize_attrs(screen.cursor.attrs),
    }
    cursor_blob = json.dumps(cursor, sort_keys=True, separators=(",", ":")).encode(
        "utf-8"
    )
    default_style = (
        "default",
        "default",
        False,
        False,
        False,
        False,
        False,
        False,
    )
    return {
        "_display": display,
        "_styles": styles,
        "_cursor": cursor,
        "_modes": sorted(screen.mode),
        "_margins": list(screen.margins) if screen.margins is not None else None,
        "hash": {
            "text_sha256": sha256_bytes(text_blob),
            "styles_sha256": sha256_bytes(style_blob),
            "cursor_sha256": sha256_bytes(cursor_blob),
        },
        "text_lines": len(display),
        "styled_cells": sum(1 for item in styles if item != default_style),
        "cursor": {
            "x": cursor["x"],
            "y": cursor["y"],
            "hidden": cursor["hidden"],
        },
        "modes": sorted(screen.mode),
        "margins": list(screen.margins) if screen.margins is not None else None,
    }


def render_states(pyte, raw, initial_size, resize_size):
    screen = pyte.Screen(initial_size[1], initial_size[0])
    stream = pyte.Stream(screen)
    initial_bytes = raw["initial_settled"]
    resize_bytes = raw["after_resize"]
    stream.feed(initial_bytes.decode("utf-8", "replace"))
    initial = snapshot(pyte, screen)
    screen.resize(resize_size[0], resize_size[1])
    stream.feed(resize_bytes[len(initial_bytes) :].decode("utf-8", "replace"))
    resized = snapshot(pyte, screen)
    return {"initial_settled": initial, "after_resize": resized}


def normalized_stream(raw: bytes, redactions):
    data = raw
    for value, token in sorted(
        redactions, key=lambda item: len(item[0]), reverse=True
    ):
        data = data.replace(value.encode("utf-8"), token)
    return UUID_RE.sub(b"<UUID>", data)


def count_normalized(raw: bytes, normalized: bytes):
    counts = {
        "raw_bytes": len(raw),
        "normalized_bytes": len(normalized),
        "raw_sha256": sha256_bytes(raw),
        "normalized_sha256": sha256_bytes(normalized),
        "tokens_total": 0,
        "text_bytes": 0,
        "text_chars": 0,
        "csi_sequences": 0,
        "osc_sequences": 0,
        "esc_sequences": 0,
        "control_bytes": 0,
        "carriage_returns": 0,
        "line_feeds": 0,
        "lines_total": len(normalized.split(b"\n")),
        "lines_nonempty": sum(1 for line in normalized.split(b"\n") if line),
    }

    def account_text(segment: bytes):
        counts["text_bytes"] += len(segment)
        counts["text_chars"] += len(segment.decode("utf-8", "replace"))
        for byte in segment:
            if byte == 13:
                counts["carriage_returns"] += 1
            elif byte == 10:
                counts["line_feeds"] += 1
            elif byte < 32 or byte == 127:
                counts["control_bytes"] += 1

    position = 0
    for match in ANSI_TOKEN_RE.finditer(normalized):
        account_text(normalized[position : match.start()])
        token = match.group(0)
        counts["tokens_total"] += 1
        if token.startswith(b"\x1b]"):
            counts["osc_sequences"] += 1
        elif token.startswith(b"\x1b["):
            counts["csi_sequences"] += 1
        else:
            counts["esc_sequences"] += 1
        position = match.end()
    account_text(normalized[position:])
    return counts


def byte_diff_count(left: bytes, right: bytes):
    common = min(len(left), len(right))
    mismatches = sum(1 for a, b in zip(left[:common], right[:common]) if a != b)
    return mismatches + abs(len(left) - len(right))


def stream_diff(base_raw, base_norm, other_raw, other_norm, base_counts, other_counts):
    count_diffs = {}
    for key in (
        "tokens_total",
        "text_bytes",
        "text_chars",
        "csi_sequences",
        "osc_sequences",
        "esc_sequences",
        "control_bytes",
        "carriage_returns",
        "line_feeds",
        "lines_total",
        "lines_nonempty",
    ):
        if base_counts[key] != other_counts[key]:
            count_diffs[key] = [base_counts[key], other_counts[key]]
    return {
        "raw_equal": base_raw == other_raw,
        "normalized_equal": base_norm == other_norm,
        "raw_byte_differences": byte_diff_count(base_raw, other_raw),
        "normalized_byte_differences": byte_diff_count(base_norm, other_norm),
        "raw_length_delta": len(other_raw) - len(base_raw),
        "normalized_length_delta": len(other_norm) - len(base_norm),
        "normalized_count_differences": count_diffs,
    }


def compare_snapshots(base, other):
    base_display = base["_display"]
    other_display = other["_display"]
    max_lines = max(len(base_display), len(other_display))
    differing_text_lines = 0
    differing_text_chars = 0
    for index in range(max_lines):
        left = base_display[index] if index < len(base_display) else ""
        right = other_display[index] if index < len(other_display) else ""
        if left != right:
            differing_text_lines += 1
            width = max(len(left), len(right))
            differing_text_chars += sum(
                1
                for column in range(width)
                if (left[column] if column < len(left) else None)
                != (right[column] if column < len(right) else None)
            )
    base_styles = base["_styles"]
    other_styles = other["_styles"]
    differing_styled_cells = sum(
        1
        for left, right in zip(base_styles, other_styles)
        if left != right
    ) + abs(len(base_styles) - len(other_styles))
    cursor_fields = []
    for key in ("x", "y", "hidden"):
        if base["_cursor"][key] != other["_cursor"][key]:
            cursor_fields.append(key)
    for key in sorted(base["_cursor"]["attrs"]):
        if base["_cursor"]["attrs"][key] != other["_cursor"]["attrs"].get(key):
            cursor_fields.append(f"attrs.{key}")
    result = {
        "text_equal": base_display == other_display,
        "cursor_equal": base["_cursor"] == other["_cursor"],
        "styles_equal": base_styles == other_styles,
        "modes_equal": base["_modes"] == other["_modes"],
        "margins_equal": base["_margins"] == other["_margins"],
        "differing_text_lines": differing_text_lines,
        "differing_text_chars": differing_text_chars,
        "differing_styled_cells": differing_styled_cells,
        "cursor_differing_fields": cursor_fields,
    }
    return result


def public_snapshot(snap):
    return {
        "text_sha256": snap["hash"]["text_sha256"],
        "styles_sha256": snap["hash"]["styles_sha256"],
        "cursor_sha256": snap["hash"]["cursor_sha256"],
        "text_lines": snap["text_lines"],
        "styled_cells": snap["styled_cells"],
        "cursor": snap["cursor"],
        "modes": snap["modes"],
        "margins": snap["margins"],
    }


def sanitize(value):
    if isinstance(value, dict):
        return {key: sanitize(item) for key, item in value.items()}
    if isinstance(value, list):
        return [sanitize(item) for item in value]
    if isinstance(value, str):
        text = re.sub(r"/tmp/[^\s\"'\]\),;]+", "<tmp>", value)
        text = re.sub(r"/applications/[^\s\"'\]\),;]+", "<workspace>", text)
        text = re.sub(r"/home/[^\s\"'\]\),;]+", "<home>", text)
        return text
    return value


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--build", type=Path, default=DEFAULT_BUILD)
    parser.add_argument("--entry", type=Path, default=None)
    parser.add_argument("--pyte-path", type=Path, default=None)
    parser.add_argument("--output", type=Path, default=DEFAULT_OUTPUT)
    parser.add_argument("--initial-rows", type=int, default=40)
    parser.add_argument("--initial-cols", type=int, default=120)
    parser.add_argument("--resize-rows", type=int, default=32)
    parser.add_argument("--resize-cols", type=int, default=100)
    parser.add_argument("--quiet-seconds", type=float, default=0.5)
    parser.add_argument("--prompt-timeout", type=float, default=30.0)
    args = parser.parse_args(argv)

    if args.pyte_path is not None:
        sys.path.insert(0, str(args.pyte_path.resolve()))
    try:
        import pyte
        import importlib.metadata
    except ImportError as exc:
        raise SystemExit(f"rendered_terminal requires pyte: {exc}")
    try:
        pyte_version = importlib.metadata.version("pyte")
    except importlib.metadata.PackageNotFoundError:
        pyte_version = "unknown"

    build = args.build.resolve(strict=True)
    entry = (
        args.entry.resolve(strict=True)
        if args.entry is not None
        else (build / "node_modules/@github/copilot/index.js").resolve(strict=True)
    )
    artifacts = {
        "ozma_run_present": (build / "ozma-run").is_file(),
        "ozma_js_present": (build / "ozma-js").is_file(),
        "preload_present": (build / "dispatch/preload.cjs").is_file(),
        "addon_present": (build / "libozma_dispatch.so").is_file(),
        "entry_present": entry.is_file(),
        "unshare_present": Path(UNSHARE).is_file(),
    }
    if not all(artifacts.values()):
        report = {
            "schema": "ozma-js-rendered-terminal/v1",
            "overall_pass": False,
            "artifacts": artifacts,
            "issues": ["required artifact missing"],
        }
        args.output = args.output.resolve()
        args.output.parent.mkdir(parents=True, exist_ok=True)
        args.output.write_text(json.dumps(sanitize(report), indent=2) + "\n")
        print(json.dumps(sanitize(report), indent=2))
        return 1

    scratch = Path(
        tempfile.mkdtemp(
            prefix="ozma-rc1-render-",
            dir=str(TEMP_BASE) if TEMP_BASE is not None else None,
        )
    )
    work = scratch / "work"
    sanitize_work(work)
    runs = {}
    try:
        for mode, flags in MODES.items():
            runs[mode] = run_mode(
                build,
                entry,
                mode,
                flags,
                work,
                scratch,
                initial_size=(args.initial_rows, args.initial_cols),
                resize_size=(args.resize_rows, args.resize_cols),
                quiet=args.quiet_seconds,
                prompt_timeout=args.prompt_timeout,
            )
    finally:
        shutil.rmtree(scratch, ignore_errors=True)

    issues = []
    for mode, run in runs.items():
        if not run.get("prompt_seen"):
            issues.append(f"{mode}: initial prompt not seen")
        if not run.get("resize_prompt_redrawn"):
            issues.append(f"{mode}: resize prompt not redrawn")
        if run.get("interrupts_to_exit") != 2:
            issues.append(
                f"{mode}: interrupts_to_exit={run.get('interrupts_to_exit')}"
            )
        if run.get("exit_status") != 0:
            issues.append(f"{mode}: exit_status={run.get('exit_status')}")
        if run.get("signal") is not None:
            issues.append(f"{mode}: signal={run.get('signal')}")
        if not run.get("work_empty_before") or not run.get("work_empty_after"):
            issues.append(f"{mode}: work path not empty before/after")
        if not all(run.get("isolation", {}).values()):
            issues.append(f"{mode}: isolation failure")
        if not run.get("stats_flag_absent"):
            issues.append(f"{mode}: --stats was requested")
        if not run.get("unshare_urn"):
            issues.append(f"{mode}: not run under unshare -Urn")
        if run.get("exception"):
            issues.append(f"{mode}: exception={run.get('exception')}")

    injected_ok = all("_raw" in run for run in runs.values())
    rendered_internal = {}
    public_modes = {}
    stream_internal = {}
    stream_public = {}
    if injected_ok:
        for mode, run in runs.items():
            rendered_internal[mode] = render_states(
                pyte,
                run["_raw"],
                (args.initial_rows, args.initial_cols),
                (args.resize_rows, args.resize_cols),
            )
            phase_streams = {}
            phase_public = {}
            for phase in ("initial_settled", "after_resize", "full_session"):
                raw = run["_raw"][phase]
                norm = normalized_stream(raw, run["_redactions"])
                counts = count_normalized(raw, norm)
                counts["diagnostic_stats_marker_present"] = b"OZMA_JS_STATS" in raw
                phase_streams[phase] = {"raw": raw, "normalized": norm, "counts": counts}
                phase_public[phase] = counts
                if counts["diagnostic_stats_marker_present"]:
                    issues.append(f"{mode}: OZMA_JS_STATS marker present without --stats")
            stream_internal[mode] = phase_streams
            stream_public[mode] = phase_public
        base_mode = "enabled"
        rendered_public = {}
        phase_comparisons = {}
        for mode in MODES:
            mode_public = {}
            for phase in ("initial_settled", "after_resize"):
                snap = rendered_internal[mode][phase]
                mode_public[phase] = public_snapshot(snap)
            rendered_public[mode] = mode_public
        for phase in ("initial_settled", "after_resize"):
            phase_comparisons[phase] = {}
            for mode in ("disabled", "low-memory"):
                comparison = compare_snapshots(
                    rendered_internal[base_mode][phase],
                    rendered_internal[mode][phase],
                )
                phase_comparisons[phase][mode] = comparison
                if not all(
                    comparison[key]
                    for key in (
                        "text_equal",
                        "cursor_equal",
                        "styles_equal",
                        "modes_equal",
                        "margins_equal",
                    )
                ):
                    issues.append(f"{mode}/{phase}: rendered terminal differs")
        stream_comparisons = {}
        for phase in ("initial_settled", "after_resize", "full_session"):
            stream_comparisons[phase] = {}
            for mode in ("disabled", "low-memory"):
                stream_comparisons[phase][mode] = stream_diff(
                    stream_internal[base_mode][phase]["raw"],
                    stream_internal[base_mode][phase]["normalized"],
                    stream_internal[mode][phase]["raw"],
                    stream_internal[mode][phase]["normalized"],
                    stream_internal[base_mode][phase]["counts"],
                    stream_internal[mode][phase]["counts"],
                )
    else:
        rendered_public = {}
        phase_comparisons = {}
        stream_public = {}
        stream_comparisons = {}

    rendered_equal = injected_ok and all(
        all(
            comparison[key]
            for key in (
                "text_equal",
                "cursor_equal",
                "styles_equal",
                "modes_equal",
                "margins_equal",
            )
        )
        for comparisons in phase_comparisons.values()
        for comparison in comparisons.values()
    )
    raw_equal = injected_ok and all(
        comparison["raw_equal"]
        for comparisons in stream_comparisons.values()
        for comparison in comparisons.values()
    )
    normalized_equal = injected_ok and all(
        comparison["normalized_equal"]
        for comparisons in stream_comparisons.values()
        for comparison in comparisons.values()
    )
    overall_pass = not issues and rendered_equal

    mode_public = {}
    for mode, run in runs.items():
        mode_public[mode] = {
            "flags": run["flags"],
            "prompt_seen": run.get("prompt_seen"),
            "initial_settle": run.get("initial_settle"),
            "resize_settle": run.get("resize_settle"),
            "resize_output_bytes": run.get("resize_output_bytes"),
            "resize_prompt_redrawn": run.get("resize_prompt_redrawn"),
            "interrupts_to_exit": run.get("interrupts_to_exit"),
            "exit_status": run.get("exit_status"),
            "signal": run.get("signal"),
            "stats_flag_absent": run.get("stats_flag_absent"),
            "unshare_urn": run.get("unshare_urn"),
            "work_empty_before": run.get("work_empty_before"),
            "work_empty_after": run.get("work_empty_after"),
            "isolation": run.get("isolation"),
        }
    report = {
        "schema": "ozma-js-rendered-terminal/v1",
        "overall_pass": overall_pass,
        "pyte_version": pyte_version,
        "artifacts": artifacts,
        "isolation": {
            "unshare_command": "unshare -Urn",
            "private_home_per_mode": True,
            "work_path_reused_cleaned_per_mode": True,
            "synthetic_empty_work_path": True,
            "credentials_absent": all(
                run.get("isolation", {}).get("credentials_absent")
                for run in runs.values()
            ),
            "diagnostics_stats_flag": False,
        },
        "terminal_sizes": {
            "initial": [args.initial_rows, args.initial_cols],
            "resize": [args.resize_rows, args.resize_cols],
            "settle_quiet_seconds": args.quiet_seconds,
        },
        "modes": mode_public,
        "rendered": {
            "definition": "pyte Screen text + cursor x/y/hidden/attrs + per-cell styling + modes/margins after initial settle and after resize",
            "states": rendered_public,
            "comparisons_vs_enabled": phase_comparisons,
            "rendered_equal_across_modes": rendered_equal,
        },
        "raw_streams": {
            "normalization": "private paths replaced with placeholders, UUIDs normalized, ANSI CSI/OSC/ESC tokenized; counts only, no content",
            "counts": stream_public,
            "comparisons_vs_enabled": stream_comparisons,
            "raw_equal_across_modes": raw_equal,
            "normalized_equal_across_modes": normalized_equal,
        },
        "issues": issues,
    }
    sanitized = sanitize(report)
    args.output = args.output.resolve()
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(sanitized, indent=2) + "\n")
    print(json.dumps(sanitized, indent=2))
    return 0 if overall_pass else 1


if __name__ == "__main__":
    sys.exit(main())
