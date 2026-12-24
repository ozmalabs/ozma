#!/usr/bin/env python3
"""Minimal J12 confirmation runner: same-snapshot tree totals + breakdown.

Writes only under j12/confirmation/. Reuses ../sustained/sustained.py read-only
in process (bytecode writes disabled) with in-memory hooks so baseline and
checkpoint tree totals and corresponding process breakdowns come from the same
per-process smaps_rollup snapshot.  Runs new independent sequential
hgp50_mss8 then default 650-turn x 1000-line arms in separate unshare -Urn
namespaces, then validates both new reports with the existing strict
../timeline Rust CLI without changing audit gates or historical results.
"""

from __future__ import annotations

import sys

sys.dont_write_bytecode = True
import os

os.environ["PYTHONDONTWRITEBYTECODE"] = "1"

import argparse  # noqa: E402
import copy  # noqa: E402
import hashlib  # noqa: E402
import importlib.util  # noqa: E402
import json  # noqa: E402
import shutil  # noqa: E402
import subprocess  # noqa: E402
import tempfile  # noqa: E402
import time  # noqa: E402
from contextlib import contextmanager  # noqa: E402
from datetime import datetime, timezone  # noqa: E402
from pathlib import Path  # noqa: E402

import pexpect  # noqa: E402
import psutil  # noqa: E402

HERE = Path(__file__).resolve().parent
J12 = HERE.parent
JS_RUNNER = J12.parent
SUSTAINED_PATH = J12 / "sustained" / "sustained.py"
PTY_PATH = JS_RUNNER / "session" / "newer" / "pty_engine24.py"
TIMELINE_BIN = J12 / "timeline" / "target" / "release" / "ozma-j12-timeline"
PLAN_SCHEMA = "ozma-j12-confirmation-plan-v1"
LABEL = "independent_static_confirmation_same_snapshot_hgp50_mss8_then_default"
ARMS = {
    "hgp50_mss8": ["--heap-growing-percent=50", "--max-semi-space-size=8"],
    "default": [],
}
ARM_ORDER = ["hgp50_mss8", "default"]
OUTPUT_NAMES = {
    "hgp50_mss8": "confirmation_hgp50_mss8.json",
    "default": "confirmation_default.json",
}
PARTIAL_NAMES = {
    "hgp50_mss8": "confirmation_hgp50_mss8.partial.json",
    "default": "confirmation_default.partial.json",
}
FORBIDDEN_GC = (
    "expose-gc",
    "gc-global",
    "stress-compaction",
    "full-gc",
    "gc-interval",
)
V8_FLAG_NAMES = (
    "--heap-growing-percent",
    "--max-semi-space-size",
    "--optimize-for-size",
    "--min-semi-space-size",
    "--semi-space-growth-factor",
    "--max-old-space-size",
)


def utc_now() -> str:
    return (
        datetime.now(timezone.utc)
        .isoformat(timespec="milliseconds")
        .replace("+00:00", "Z")
    )


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: Path) -> str:
    return sha256_bytes(path.read_bytes())


def write_json(path: Path, data: dict) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_name(path.name + ".tmp")
    tmp.write_text(json.dumps(data, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    tmp.replace(path)


def reexec_in_netns() -> None:
    if "--in-netns" in sys.argv:
        return
    unshare = shutil.which("unshare")
    if not unshare:
        raise SystemExit("unshare is required to enforce loopback-only isolation")
    os.execv(
        unshare,
        [
            unshare,
            "-Urn",
            sys.executable,
            "-B",
            str(Path(__file__).resolve()),
            *sys.argv[1:],
            "--in-netns",
        ],
    )


def load_plan(path: Path) -> tuple[dict, str]:
    raw = path.read_bytes()
    plan = json.loads(raw.decode("utf-8"))
    if plan.get("schema") != PLAN_SCHEMA:
        raise SystemExit("unexpected confirmation plan schema")
    if plan.get("label") != LABEL:
        raise SystemExit("unexpected confirmation label")
    if plan.get("order") != ARM_ORDER:
        raise SystemExit("unexpected confirmation arm order")
    if plan.get("arms") != [
        {"arm": "hgp50_mss8", "node_options": ARMS["hgp50_mss8"], "output": "results/confirmation_hgp50_mss8.json"},
        {"arm": "default", "node_options": [], "output": "results/confirmation_default.json"},
    ]:
        raise SystemExit("unexpected confirmation arms")
    if not plan.get("predeclared_both_included") or not plan.get("no_reroll"):
        raise SystemExit("plan must predeclare both arms with no reroll")
    return plan, sha256_bytes(raw)


def verify_frozen(plan_sha: str, raw: bytes, results_dir: Path) -> dict:
    freeze_path = results_dir / "plan_freeze.json"
    copied = results_dir / "plan.json"
    pins_manifest = results_dir / "pins_before.json"
    if not freeze_path.is_file() or not copied.is_file():
        raise SystemExit("confirmation plan not frozen: run --mode freeze first")
    freeze = json.loads(freeze_path.read_text())
    if freeze.get("plan_sha256") != plan_sha:
        raise SystemExit("confirmation plan hash differs from frozen hash")
    if sha256_file(copied) != plan_sha or sha256_bytes(raw) != plan_sha:
        raise SystemExit("frozen confirmation plan copy hash mismatch")
    if not pins_manifest.is_file():
        raise SystemExit("pins manifest missing")
    if freeze.get("pins_manifest_sha256") != sha256_file(pins_manifest):
        raise SystemExit("pins manifest hash differs from frozen hash")
    return freeze


def freeze_plan(plan_path: Path, results_dir: Path) -> dict:
    plan, plan_sha = load_plan(plan_path)
    results_dir.mkdir(parents=True, exist_ok=True)
    freeze_path = results_dir / "plan_freeze.json"
    copied = results_dir / "plan.json"
    pins_manifest = results_dir / "pins_before.json"
    if not pins_manifest.is_file():
        raise SystemExit("pins manifest missing before freeze")
    if freeze_path.exists():
        existing = json.loads(freeze_path.read_text())
        if existing.get("plan_sha256") != plan_sha:
            raise SystemExit("confirmation plan already frozen with different hash")
        return existing
    copied.write_bytes(plan_path.read_bytes())
    freeze = {
        "schema": PLAN_SCHEMA,
        "label": LABEL,
        "plan_sha256": plan_sha,
        "plan_bytes": len(plan_path.read_bytes()),
        "frozen_utc": plan.get("frozen_utc"),
        "frozen_before_any_confirmation_arm": True,
        "copy": "results/plan.json",
        "pins_manifest": "results/pins_before.json",
        "pins_manifest_sha256": sha256_file(pins_manifest),
        "order": ARM_ORDER,
        "predeclared_both_included": True,
        "no_reroll": True,
    }
    write_json(freeze_path, freeze)
    return freeze


def verify_pins(manifest_path: Path) -> dict:
    manifest = json.loads(manifest_path.read_text())
    expected = manifest["files"]
    missing = []
    mismatched = []
    for rel, digest in expected.items():
        path = JS_RUNNER / rel
        if not path.is_file():
            missing.append(rel)
        elif sha256_file(path) != digest:
            mismatched.append(rel)
    return {
        "ok": not missing and not mismatched,
        "files_checked": len(expected),
        "missing": missing,
        "mismatched": mismatched,
        "scope": "pinned harness, read-only helper, timeline Rust gate/source/binary, historical timeline audits and prior long_static reports; runner writes only under j12/confirmation/results.",
    }


def load_sustained():
    spec = importlib.util.spec_from_file_location(
        "sustained_readonly_confirmation", SUSTAINED_PATH
    )
    if spec is None or spec.loader is None:
        raise SystemExit("cannot load ../sustained/sustained.py")
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


def configure_sustained(sustained, arm: str) -> None:
    if arm not in ARMS:
        raise SystemExit(f"unknown arm: {arm}")
    sustained.ARMS = (arm,)
    sustained.NODE_OPTIONS = {arm: list(ARMS[arm])}
    sustained.ARM_OUTPUT_NAMES = {arm: OUTPUT_NAMES[arm]}
    sustained.ARM_PARTIAL_NAMES = {arm: PARTIAL_NAMES[arm]}


class SnapshotMemoryMonitor:
    """Derive both tree totals and breakdown from one per-process reading."""

    def __init__(self, options: list[str]):
        self.options = list(options)
        self.generation = 0
        self.pending: dict | None = None
        self.whole_events: list[dict] = []
        self.breakdown_events: list[dict] = []
        self.original_totals_calls = 0
        self.original_breakdown_calls = 0

    def _read_snapshot(self, root: psutil.Process):
        try:
            procs = [root, *root.children(recursive=True)]
        except psutil.Error:
            procs = [root]
        entries = []
        child_entries = []
        for proc in procs:
            try:
                text = Path(f"/proc/{proc.pid}/smaps_rollup").read_text()
            except OSError:
                continue
            values = {}
            for line in text.splitlines()[1:]:
                if ":" not in line:
                    continue
                key, rest = line.split(":", 1)
                parts = rest.split()
                if parts and parts[0].isdigit():
                    values[key] = int(parts[0])
            if not values:
                continue
            try:
                exe_name = Path(proc.exe()).name
            except (psutil.Error, OSError):
                exe_name = "unknown"
            relation = "root" if proc.pid == root.pid else "descendant"
            entries.append(
                {
                    "pid": proc.pid,
                    "relation": relation,
                    "exe_basename": exe_name or "unknown",
                    "pss_kib": values.get("Pss", 0),
                    "pss_anon_kib": values.get("Pss_Anon", 0),
                    "pss_file_kib": values.get("Pss_File", 0),
                    "rss_kib": values.get("Rss", 0),
                }
            )
            try:
                cmd = proc.cmdline()
            except (psutil.Error, OSError):
                cmd = []
            script = None
            for arg in cmd[1:]:
                if arg.startswith("-"):
                    continue
                name = Path(arg).name
                if name.endswith((".js", ".cjs", ".mjs")):
                    script = name
                    break
            present = [opt for opt in self.options if opt in cmd]
            child_entries.append(
                {
                    "relation": relation,
                    "exe_basename": exe_name or "unknown",
                    "script_basename": script,
                    "node_options_present": present,
                    "all_expected_options_present": present == list(self.options),
                }
            )
        entries.sort(key=lambda item: (item["relation"] != "root", item["pid"]))
        child_entries.sort(
            key=lambda item: (item["relation"] != "root", item["script_basename"] or "")
        )
        return entries, child_entries

    @staticmethod
    def _totals(entries: list[dict]) -> dict:
        return {
            "processes": len(entries),
            "pss_kib": sum(e["pss_kib"] for e in entries),
            "pss_anon_kib": sum(e["pss_anon_kib"] for e in entries),
            "pss_file_kib": sum(e["pss_file_kib"] for e in entries),
            "rss_kib": sum(e["rss_kib"] for e in entries),
        }

    @staticmethod
    def _child_has(child_entries: list[dict], script: str) -> bool:
        return any(
            e["script_basename"] == script and e["all_expected_options_present"]
            for e in child_entries
        )

    def whole_tree_memory(self, proc: psutil.Process) -> dict:
        captured_mono = time.monotonic()
        captured_wall = utc_now()
        entries, child_entries = self._read_snapshot(proc)
        totals = self._totals(entries)
        self.generation += 1
        event = {
            "generation": self.generation,
            "captured_at_utc": captured_wall,
            "captured_monotonic_s": round(captured_mono, 6),
            "pid": proc.pid,
            "totals": dict(totals),
            "entry_count": len(entries),
            "breakdown_consumed": False,
            "child_loader_ok": self._child_has(child_entries, "npm-loader.js"),
            "child_app_ok": self._child_has(child_entries, "index.js"),
        }
        self.whole_events.append(event)
        self.pending = {
            "generation": self.generation,
            "entries": entries,
            "totals": dict(totals),
            "child_entries": child_entries,
            "captured_mono": captured_mono,
            "captured_wall": captured_wall,
            "proc_pid": proc.pid,
            "consumed": False,
        }
        return dict(totals)

    def process_breakdown(self, proc: psutil.Process) -> list[dict]:
        requested_mono = time.monotonic()
        requested_wall = utc_now()
        pending = self.pending
        if pending is None:
            raise RuntimeError("process_breakdown_without_fresh_snapshot")
        if pending["consumed"]:
            raise RuntimeError("stale_process_breakdown_snapshot_reuse")
        if pending["proc_pid"] != proc.pid:
            raise RuntimeError("process_breakdown_pid_mismatch")
        pending["consumed"] = True
        entries = [dict(e) for e in pending["entries"]]
        sums = self._totals(entries)
        totals = dict(pending["totals"])
        match = sums == totals
        if not match:
            raise RuntimeError("process_breakdown_totals_mismatch")
        age = max(0.0, requested_mono - pending["captured_mono"])
        event = {
            "generation": pending["generation"],
            "captured_at_utc": pending["captured_wall"],
            "captured_monotonic_s": round(pending["captured_mono"], 6),
            "breakdown_requested_at_utc": requested_wall,
            "breakdown_requested_monotonic_s": round(requested_mono, 6),
            "age_s": round(age, 6),
            "pid": proc.pid,
            "processes": len(entries),
            "totals": totals,
            "sums_from_breakdown": sums,
            "totals_match_breakdown": match,
            "breakdown": entries,
            "child_entries": copy.deepcopy(pending["child_entries"]),
            "stale_reuse": False,
        }
        self.breakdown_events.append(event)
        for whole in reversed(self.whole_events):
            if whole["generation"] == pending["generation"]:
                whole["breakdown_consumed"] = True
                whole["breakdown_consumed_at_utc"] = requested_wall
                break
        return entries

    def summarize(self, report: dict, expected_options: list[str]) -> dict:
        events = self.whole_events
        bds = self.breakdown_events
        rows = report.get("rows") or []
        checkpoints = report.get("checkpoints") or []
        expected_generations = [1] + [cp["turn"] + 2 for cp in checkpoints]
        observed_generations = [b["generation"] for b in bds]
        consumed_generations = {
            e["generation"] for e in events if e.get("breakdown_consumed")
        }
        baseline_totals = (bds[0]["totals"] if bds else None)
        baseline_breakdown = (bds[0]["breakdown"] if bds else None)
        baseline_ok = bool(
            bds
            and report.get("baseline_memory") == baseline_totals
            and report.get("baseline_process_breakdown") == baseline_breakdown
            and bds[0]["totals_match_breakdown"]
        )
        checkpoint_matches = True
        row_matches = True
        for index, cp in enumerate(checkpoints):
            if index + 1 >= len(bds):
                checkpoint_matches = False
                row_matches = False
                break
            bd = bds[index + 1]
            totals = bd["totals"]
            for key in ("pss_kib", "pss_anon_kib", "pss_file_kib", "rss_kib", "processes"):
                if cp.get(key) != totals.get(key):
                    checkpoint_matches = False
            if len(bd["breakdown"]) != cp.get("processes"):
                checkpoint_matches = False
            turn = cp.get("turn")
            if isinstance(turn, int) and 0 <= turn < len(rows):
                row = rows[turn]
                fields = report.get("row_fields") or []
                idx = {name: fields.index(name) for name in fields}
                if (
                    row[idx["pss_kib"]] != totals["pss_kib"]
                    or row[idx["pss_anon_kib"]] != totals["pss_anon_kib"]
                    or row[idx["pss_file_kib"]] != totals["pss_file_kib"]
                    or row[idx["rss_kib"]] != totals["rss_kib"]
                    or row[idx["processes"]] != totals["processes"]
                ):
                    row_matches = False
            else:
                row_matches = False
        no_stale = (
            len(consumed_generations) == len(bds)
            and all(b.get("stale_reuse") is False for b in bds)
            and all(b.get("totals_match_breakdown") is True for b in bds)
            and observed_generations == expected_generations
        )
        timestamps_ok = all(
            b["age_s"] >= 0.0
            and b["captured_at_utc"] <= b["breakdown_requested_at_utc"]
            for b in bds
        )
        capture_order_ok = all(
            events[i]["captured_monotonic_s"]
            <= events[i + 1]["captured_monotonic_s"]
            for i in range(len(events) - 1)
        )
        child_events = [
            b for b in bds
        ]
        all_loader = bool(child_events) and all(
            any(
                e["script_basename"] == "npm-loader.js"
                and e["all_expected_options_present"]
                for e in b["child_entries"]
            )
            for b in child_events
        )
        all_app = bool(child_events) and all(
            any(
                e["script_basename"] == "index.js"
                and e["all_expected_options_present"]
                for e in b["child_entries"]
            )
            for b in child_events
        )
        baseline_child = child_events[0]["child_entries"] if child_events else []
        inheritance = {
            "expected_node_options": list(expected_options),
            "breakdown_sample_count": len(child_events),
            "whole_snapshot_count": len(events),
            "samples_with_loader": sum(
                1
                for b in child_events
                if any(
                    e["script_basename"] == "npm-loader.js"
                    and e["all_expected_options_present"]
                    for e in b["child_entries"]
                )
            ),
            "samples_with_app_child": sum(
                1
                for b in child_events
                if any(
                    e["script_basename"] == "index.js"
                    and e["all_expected_options_present"]
                    for e in b["child_entries"]
                )
            ),
            "all_samples_loader_has_options": all_loader,
            "all_samples_app_child_has_options": all_app,
            "child_inherited_options": bool(all_loader and all_app),
            "baseline_entries": [
                {
                    "script_basename": e["script_basename"],
                    "exe_basename": e["exe_basename"],
                    "node_options_present": e["node_options_present"],
                    "all_expected_options_present": e["all_expected_options_present"],
                }
                for e in baseline_child
            ],
        }
        all_ok = (
            baseline_ok
            and checkpoint_matches
            and row_matches
            and no_stale
            and timestamps_ok
            and capture_order_ok
            and inheritance["child_inherited_options"]
        )
        summary = {
            "method": "single per-process smaps_rollup snapshot per tree reading; totals and breakdown derived from same entries; hook consumes each pending snapshot at most once",
            "whole_tree_calls": len(events),
            "process_breakdown_calls": len(bds),
            "expected_generations": expected_generations,
            "observed_breakdown_generations": observed_generations,
            "baseline_totals_match_baseline_breakdown": baseline_ok,
            "all_checkpoint_totals_match_breakdown": checkpoint_matches,
            "all_checkpoint_totals_match_rows": row_matches,
            "all_totals_match_breakdown_sums": all(
                b["totals_match_breakdown"] for b in bds
            ),
            "no_stale_snapshot_reuse": no_stale,
            "timestamps_ordered": timestamps_ok,
            "capture_monotonic_ordered": capture_order_ok,
            "max_breakdown_age_s": max((b["age_s"] for b in bds), default=0.0),
            "child_flag_inheritance": inheritance,
            "all_ok": all_ok,
        }
        return summary, inheritance, events, bds


@contextmanager
def disposable_probe():
    base = "/tmp/opencode" if Path("/tmp/opencode").is_dir() else None
    root = Path(tempfile.mkdtemp(prefix="ozma-j12-confirmation-probe-", dir=base))
    try:
        home = root / "home"
        work = root / "work"
        home.mkdir()
        work.mkdir()
        yield root, home, work
    finally:
        shutil.rmtree(root, ignore_errors=True)


def run_engine_script(engine: Path, options: list[str], script: str, extra_env=None):
    with disposable_probe() as (root, home, work):
        script_path = work / "probe.js"
        script_path.write_text(script, encoding="utf-8")
        env = {
            "HOME": str(home),
            "TMPDIR": str(root),
            "PATH": "/usr/bin:/bin",
            "LANG": "C.UTF-8",
        }
        if extra_env:
            env.update(extra_env)
        proc = subprocess.run(
            [str(engine), *options, str(script_path)],
            env=env,
            cwd=str(work),
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            timeout=20,
            text=True,
        )
        return proc.returncode, proc.stdout, proc.stderr


def flags_support(engine: Path) -> dict:
    with disposable_probe() as (root, home, _work):
        env = {
            "HOME": str(home),
            "TMPDIR": str(root),
            "PATH": "/usr/bin:/bin",
            "LANG": "C.UTF-8",
        }
        proc = subprocess.run(
            [str(engine), "--v8-options"],
            env=env,
            cwd=str(root),
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            timeout=20,
            text=True,
        )
        matched = {}
        for line in proc.stdout.splitlines():
            stripped = line.strip()
            for name in V8_FLAG_NAMES:
                if (stripped.startswith(name) or f" {name}" in stripped) and name not in matched:
                    matched[name] = stripped
        return {
            "command": "ozma-js --v8-options",
            "exit_status": proc.returncode,
            "supported": {name: (name in matched) for name in V8_FLAG_NAMES},
            "matched_option_lines": matched,
        }


def cmdline_entries(proc: psutil.Process, options: list[str]) -> list[dict]:
    try:
        procs = [proc, *proc.children(recursive=True)]
    except psutil.Error:
        procs = [proc]
    entries = []
    for pr in procs:
        try:
            cmd = pr.cmdline()
            exe = Path(pr.exe()).name
        except (psutil.Error, OSError):
            continue
        script = None
        for arg in cmd[1:]:
            if arg.startswith("-"):
                continue
            name = Path(arg).name
            if name.endswith((".js", ".cjs", ".mjs")):
                script = name
                break
        present = [opt for opt in options if opt in cmd]
        entries.append(
            {
                "relation": "root" if pr.pid == proc.pid else "descendant",
                "exe_basename": exe,
                "script_basename": script,
                "node_options_present": present,
                "all_expected_options_present": present == list(options),
            }
        )
    return entries


def child_inheritance_check(engine: Path, loader: Path, options: list[str]) -> dict:
    child = None
    entries = None
    close_info = {"method": None, "exit_status": None, "signal": None, "forced": False}
    try:
        with disposable_probe() as (root, home, work):
            env = {
                "HOME": str(home),
                "TMPDIR": str(root),
                "PATH": "/usr/bin:/bin",
                "LANG": "C.UTF-8",
                "TERM": "xterm-256color",
                "COPILOT_AUTO_UPDATE": "false",
                "COPILOT_OFFLINE": "true",
                "HTTP_PROXY": "http://127.0.0.1:1",
                "HTTPS_PROXY": "http://127.0.0.1:1",
                "ALL_PROXY": "http://127.0.0.1:1",
                "NO_PROXY": "127.0.0.1,localhost",
                "COPILOT_PROVIDER_BASE_URL": "http://127.0.0.1:1",
                "COPILOT_PROVIDER_TYPE": "anthropic",
                "COPILOT_MODEL": "claude-sonnet-4.6",
                "COPILOT_PROVIDER_MAX_PROMPT_TOKENS": "1000000",
                "COPILOT_PROVIDER_MAX_OUTPUT_TOKENS": "32000",
            }
            child = pexpect.spawn(
                str(engine),
                [
                    *options,
                    str(loader),
                    "--disable-builtin-mcps",
                    "--no-auto-update",
                    "--model",
                    "claude-sonnet-4.6",
                ],
                env=env,
                cwd=str(work),
                dimensions=(40, 120),
                maxread=65536,
                timeout=30,
            )
            proc = psutil.Process(child.pid)
            idx = child.expect(
                ["Confirm folder trust", pexpect.EOF, pexpect.TIMEOUT], timeout=30
            )
            if idx != 0:
                raise RuntimeError("trust_prompt_missing")
            child.send("\r")
            child.expect(pexpect.TIMEOUT, timeout=0.5)
            entries = cmdline_entries(proc, options)
            try:
                child.send("\x03")
                time.sleep(0.1)
                child.send("\x03")
                child.expect([pexpect.EOF, pexpect.TIMEOUT], timeout=3)
                if child.isalive():
                    child.close(force=True)
                    close_info["method"] = "ctrl_c_twice_forced"
                    close_info["forced"] = True
                else:
                    child.close()
                    close_info["method"] = "ctrl_c_twice"
            except Exception:
                child.close(force=True)
                close_info["method"] = "forced"
                close_info["forced"] = True
            close_info["exit_status"] = child.exitstatus
            close_info["signal"] = child.signalstatus
        loader_ok = any(
            e["script_basename"] == "npm-loader.js"
            and e["all_expected_options_present"]
            for e in (entries or [])
        )
        app_ok = any(
            e["script_basename"] == "index.js"
            and e["all_expected_options_present"]
            for e in (entries or [])
        )
        return {
            "options": list(options),
            "entries": entries,
            "loader_has_options": loader_ok,
            "app_child_has_options": app_ok,
            "child_inherited_options": bool(loader_ok and app_ok),
            "close_after_trust_screen": close_info,
        }
    finally:
        if child is not None and child.isalive():
            try:
                child.close(force=True)
            except Exception:
                pass


def preflight_mode(results_dir: Path, engine: Path, package_root: Path) -> int:
    reexec_in_netns()
    plan_path = HERE / "plan.json"
    plan, plan_sha = load_plan(plan_path)
    freeze = verify_frozen(plan_sha, plan_path.read_bytes(), results_dir)
    pins_before = verify_pins(results_dir / "pins_before.json")
    if not pins_before["ok"]:
        raise SystemExit(f"pins changed before preflight: {pins_before}")
    sustained = load_sustained()
    network = sustained.pty_engine24.enforce_network_policy()
    pins = sustained.verify_pins(engine, package_root)
    loader = package_root / "npm-loader.js"
    options = ARMS["hgp50_mss8"]
    support = flags_support(engine)
    probe_script = (
        'console.log(JSON.stringify({execArgv: process.execArgv, node: process.version}));'
    )
    rc, out, err = run_engine_script(engine, options, probe_script)
    try:
        parsed = json.loads(out.strip())
    except ValueError:
        parsed = None
    acceptance = {
        "node_options": options,
        "exit_status": rc,
        "exec_argv_matches": bool(parsed and parsed.get("execArgv") == options),
        "runtime_version": parsed.get("node") if parsed else None,
        "stderr_empty": err == "",
    }
    allowlist = {}
    for opt in options:
        rc_opt, _out, err_opt = run_engine_script(
            engine, [], probe_script, {"NODE_OPTIONS": opt}
        )
        allowlist[opt] = {
            "allowed": rc_opt == 0,
            "exit_status": rc_opt,
            "disallowed_message": "not allowed in NODE_OPTIONS" in err_opt,
        }
    bad_rc, _bad_out, bad_err = run_engine_script(
        engine, ["--not-a-real-flag"], probe_script
    )
    invalid_rejected = bad_rc != 0 and "bad option" in bad_err
    inheritance = child_inheritance_check(engine, loader, options)
    after = sustained.verify_after(engine, package_root, pins)
    pins_after = verify_pins(results_dir / "pins_before.json")
    report = {
        "schema": "ozma-j12-confirmation-preflight-v1",
        "phase": "preflight",
        "label": LABEL,
        "plan_sha256": plan_sha,
        "frozen": freeze,
        "arms": plan["arms"],
        "order": plan["order"],
        "engine": pins["engine"],
        "package": pins["package"],
        "pty_engine24": pins["pty_engine24"],
        "flags_support": support,
        "runtime_acceptance": acceptance,
        "node_options_allowlist": allowlist,
        "invalid_flag_rejected": {
            "option": "--not-a-real-flag",
            "exit_status": bad_rc,
            "bad_option_message": "bad option" in bad_err,
            "rejected": invalid_rejected,
        },
        "child_inheritance": inheritance,
        "no_forced_full_gc": not any(
            bad in opt.lower() for opt in options for bad in FORBIDDEN_GC
        ),
        "integrity_after": after,
        "pins_unchanged_before": pins_before,
        "pins_unchanged_after": pins_after,
        "network": network,
        "constraints": plan["constraints"],
    }
    write_json(results_dir / "preflight.json", report)
    ok = (
        acceptance["exec_argv_matches"]
        and inheritance["child_inherited_options"]
        and invalid_rejected
        and after["package_unchanged"]
        and after["pty_engine24_unchanged"]
        and pins_before["ok"]
        and pins_after["ok"]
    )
    print(
        f"confirmation preflight: flags_supported={sum(1 for v in support['supported'].values() if v)}/{len(support['supported'])} "
        f"candidate_accept={acceptance['exec_argv_matches']} child_inherited={inheritance['child_inherited_options']} "
        f"package_unchanged={after['package_unchanged']} pins_untouched={pins_before['ok'] and pins_after['ok']}",
        flush=True,
    )
    return 0 if ok else 1


def arm_mode(results_dir: Path, arm: str, engine: Path | None, package_root: Path | None) -> int:
    reexec_in_netns()
    if arm not in ARMS:
        raise SystemExit(f"unknown arm: {arm}")
    plan_path = HERE / "plan.json"
    plan, plan_sha = load_plan(plan_path)
    freeze = verify_frozen(plan_sha, plan_path.read_bytes(), results_dir)
    pins_before = verify_pins(results_dir / "pins_before.json")
    if not pins_before["ok"]:
        raise SystemExit(f"pins changed before arm {arm}: {pins_before}")
    sustained = load_sustained()
    configure_sustained(sustained, arm)
    workload = plan["workload"]
    if (
        sustained.TURNS != workload["turns"]
        or sustained.LINES != workload["lines_per_response"]
        or sustained.MAX_PROMPT_TOKENS != workload["max_prompt_tokens_env"]
        or sustained.MAX_OUTPUT_TOKENS != workload["max_output_tokens_env"]
    ):
        raise SystemExit("sustained.py workload constants differ from plan")
    network = sustained.pty_engine24.enforce_network_policy()
    engine = (engine or sustained.DEFAULT_ENGINE24).resolve(strict=True)
    package_root = (package_root or sustained.DEFAULT_PACKAGE).resolve(strict=True)
    pins = sustained.verify_pins(engine, package_root)
    if pins["pty_engine24"]["sha256_before"] != sustained.PTY_ENGINE24_EXPECTED_SHA256:
        raise SystemExit("read-only pty_engine24.py hash changed")
    loader = package_root / "npm-loader.js"
    output_path = results_dir / OUTPUT_NAMES[arm]
    partial_path = results_dir / PARTIAL_NAMES[arm]
    options = ARMS[arm]

    monitor = SnapshotMemoryMonitor(options)
    original_totals = sustained.pty_engine24.whole_tree_memory
    original_breakdown = sustained.process_breakdown

    def hooked_totals(proc):
        monitor.original_totals_calls += 1
        return monitor.whole_tree_memory(proc)

    def hooked_breakdown(proc):
        monitor.original_breakdown_calls += 1
        return monitor.process_breakdown(proc)

    sustained.pty_engine24.whole_tree_memory = hooked_totals
    sustained.process_breakdown = hooked_breakdown
    try:
        report = sustained.run_arm(
            arm,
            workload["turns"],
            workload["lines_per_response"],
            workload["settle_s"],
            workload["arm_limit_s"],
            workload["checkpoint_every"],
            results_dir,
            output_path,
            engine,
            loader,
            network,
            pins,
        )
    finally:
        sustained.pty_engine24.whole_tree_memory = original_totals
        sustained.process_breakdown = original_breakdown

    after = sustained.verify_after(engine, package_root, pins)
    pins_after = verify_pins(results_dir / "pins_before.json")
    hook_summary, inheritance, whole_events, breakdown_events = monitor.summarize(
        report, options
    )
    report["confirmation_label"] = LABEL
    report["confirmation_plan_sha256"] = plan_sha
    report["confirmation_arm_order"] = plan["order"]
    report["confirmation_frozen"] = freeze
    report["integrity_after"] = after
    report["confirmation_memory_hook"] = hook_summary
    report["app_child_flag_inheritance"] = inheritance
    report["original_pins_unchanged_before"] = pins_before
    report["original_pins_unchanged_after"] = pins_after
    report["original_pins_preserved"] = bool(
        pins_before["ok"] and pins_after["ok"]
    )
    report["sustained_py_reused_read_only"] = True
    report["historical_results_not_rewritten"] = True
    report["no_forced_full_gc"] = not any(
        bad in opt.lower() for opt in options for bad in FORBIDDEN_GC
    )
    checks = []
    if not report.get("completed"):
        checks.append("arm not completed")
    if report.get("close", {}).get("method") != "/exit":
        checks.append("close method was not /exit")
    if report.get("close", {}).get("clean") is not True:
        checks.append("clean exit not observed")
    if report.get("missing_markers"):
        checks.append("markers missing")
    counts = report.get("counts_distinct", {})
    if not all(
        counts.get(key)
        for key in ("request_count_ok", "response_count_ok", "output_marker_count_ok")
    ):
        checks.append("counts not exact")
    if report.get("workspace", {}).get("trusted_folder_persisted") is not False:
        checks.append("trusted folder persisted")
    if report.get("workspace", {}).get("workdir_unchanged") is not True:
        checks.append("workdir changed")
    if report.get("workspace", {}).get("disposable_cleaned") is not True:
        checks.append("disposable root not cleaned")
    if not after.get("package_unchanged"):
        checks.append("official package changed")
    if not after.get("pty_engine24_unchanged"):
        checks.append("read-only helper changed")
    if not pins_before["ok"] or not pins_after["ok"]:
        checks.append("original pins changed")
    if not hook_summary["all_ok"]:
        checks.append("same-snapshot memory hook checks failed")
    if not inheritance["child_inherited_options"]:
        checks.append("app child flag inheritance not verified")
    if report["no_forced_full_gc"] is not True:
        checks.append("forbidden forced-GC option")
    report["completion_checks"] = {"ok": not checks, "errors": checks}
    sanitized = sustained.sanitize_report(report)
    sustained.write_json(output_path, sanitized)
    if not report.get("completed"):
        partial = dict(sanitized)
        partial["status"] = "timed_out" if report.get("timed_out") else "incomplete"
        partial["preserved_partial"] = True
        partial["rows_preserved"] = len(report.get("rows", []))
        partial["checkpoints_preserved"] = len(report.get("checkpoints", []))
        sustained.write_json(partial_path, partial)
    sidecar = {
        "schema": "ozma-j12-confirmation-memory-hook-v1",
        "label": LABEL,
        "arm": arm,
        "node_options": options,
        "plan_sha256": plan_sha,
        "summary": hook_summary,
        "child_flag_inheritance": inheritance,
        "whole_tree_events": whole_events,
        "breakdown_events": breakdown_events,
    }
    sustained.write_json(
        results_dir / f"memory_hook_{arm}.json", sustained.sanitize_report(sidecar)
    )
    print(
        f"arm={arm} completed={report.get('completed')} clean_exit={report.get('close', {}).get('clean')} "
        f"turns={report.get('turns_completed')}/{workload['turns']} markers={report.get('observed_output_markers')} "
        f"requests={counts.get('provider_request_count')} responses={counts.get('server_response_count')} "
        f"extras={counts.get('extra_provider_request_count')} "
        f"compaction={report.get('compaction', {}).get('compaction_start_complete_event_count')} "
        f"truncations={report.get('compaction', {}).get('truncation_event_count')} "
        f"elapsed_s={report.get('elapsed_s')} peak_pss_kib={report.get('peak_pss_kib')} "
        f"hook_ok={hook_summary['all_ok']} child_inherited={inheritance['child_inherited_options']} "
        f"checks={report['completion_checks']['errors']}",
        flush=True,
    )
    return 0 if report["completion_checks"]["ok"] else 1


def arm_command(arm: str) -> list[str]:
    unshare = shutil.which("unshare")
    if not unshare:
        raise SystemExit("unshare is required")
    return [
        unshare,
        "-Urn",
        sys.executable,
        "-B",
        str(Path(__file__).resolve()),
        "--mode",
        "arm",
        "--arm",
        arm,
        "--in-netns",
    ]


def run_mode(results_dir: Path) -> int:
    plan_path = HERE / "plan.json"
    plan, plan_sha = load_plan(plan_path)
    verify_frozen(plan_sha, plan_path.read_bytes(), results_dir)
    pins_before = verify_pins(results_dir / "pins_before.json")
    if not pins_before["ok"]:
        raise SystemExit(f"pins changed before run: {pins_before}")
    statuses = {}
    for arm in plan["order"]:
        print(f"START confirmation arm={arm} order={plan['order']}", flush=True)
        proc = subprocess.run(arm_command(arm))
        statuses[arm] = proc.returncode
        print(f"END confirmation arm={arm} exit={proc.returncode}", flush=True)
    pins_after = verify_pins(results_dir / "pins_before.json")
    summary = {
        "schema": "ozma-j12-confirmation-run-v1",
        "label": LABEL,
        "plan_sha256": plan_sha,
        "order": plan["order"],
        "predeclared_both_included": True,
        "no_reroll": True,
        "arm_exit_statuses": statuses,
        "original_pins_unchanged_before": pins_before,
        "original_pins_unchanged_after": pins_after,
        "all_arms_exit_zero": all(v == 0 for v in statuses.values()),
        "pins_preserved": bool(pins_before["ok"] and pins_after["ok"]),
    }
    write_json(results_dir / "run_summary.json", summary)
    if not summary["all_arms_exit_zero"] or not summary["pins_preserved"]:
        return 1
    return audit_mode(results_dir)


def audit_mode(results_dir: Path) -> int:
    plan_path = HERE / "plan.json"
    plan, plan_sha = load_plan(plan_path)
    verify_frozen(plan_sha, plan_path.read_bytes(), results_dir)
    pins_before = verify_pins(results_dir / "pins_before.json")
    if not pins_before["ok"]:
        raise SystemExit(f"pins changed before audit: {pins_before}")
    report_paths = [results_dir / OUTPUT_NAMES[arm] for arm in plan["order"]]
    for path in report_paths:
        if not path.is_file():
            raise SystemExit(f"missing new report: {path.name}")
    proc = subprocess.run(
        [str(TIMELINE_BIN), *[str(p) for p in report_paths]],
        capture_output=True,
        text=True,
        timeout=180,
        cwd=str(HERE),
    )
    if proc.returncode not in (0, 1):
        raise SystemExit(f"timeline CLI failed: {proc.stderr[:500]}")
    try:
        audit = json.loads(proc.stdout)
    except ValueError as exc:
        raise SystemExit(f"timeline CLI output not JSON: {exc}")
    write_json(results_dir / "timeline_audit.json", audit)
    audit_hash = sha256_file(results_dir / "timeline_audit.json")
    reports = {}
    for arm in plan["order"]:
        path = results_dir / OUTPUT_NAMES[arm]
        data = json.loads(path.read_text())
        rows = data.get("rows") or []
        fields = data.get("row_fields") or []
        idx = {name: fields.index(name) for name in fields}
        mem = {
            "peak_pss_kib": max((r[idx["pss_kib"]] for r in rows), default=0),
            "peak_pss_anon_kib": max((r[idx["pss_anon_kib"]] for r in rows), default=0),
            "peak_pss_file_kib": max((r[idx["pss_file_kib"]] for r in rows), default=0),
            "peak_rss_kib": max((r[idx["rss_kib"]] for r in rows), default=0),
            "last_turn_pss_kib": rows[-1][idx["pss_kib"]] if rows else None,
        }
        compaction = data.get("compaction", {})
        reports[arm] = {
            "file": OUTPUT_NAMES[arm],
            "sha256": sha256_file(path),
            "node_options": data.get("node_options"),
            "completed": data.get("completed"),
            "turns_completed": data.get("turns_completed"),
            "observed_output_markers": data.get("observed_output_markers"),
            "missing_markers": data.get("missing_markers"),
            "elapsed_s": data.get("elapsed_s"),
            "memory": mem,
            "last_request_bytes": (data.get("request_response_evidence") or {}).get(
                "last_request_bytes"
            ),
            "last_response_bytes": (data.get("request_response_evidence") or {}).get(
                "last_response_bytes"
            ),
            "compaction_start_count": compaction.get("compaction_start_count"),
            "compaction_complete_count": compaction.get("compaction_complete_count"),
            "compaction_event_count": compaction.get("compaction_event_count"),
            "truncation_event_count": compaction.get("truncation_event_count"),
            "event_counts": compaction.get("event_counts"),
            "extra_provider_request_count": data.get("extra_provider_request_count"),
            "unaccounted_extra_provider_request_count": data.get(
                "unaccounted_extra_provider_request_count"
            ),
            "completion_checks": data.get("completion_checks"),
            "memory_hook": {
                key: data.get("confirmation_memory_hook", {}).get(key)
                for key in (
                    "all_ok",
                    "whole_tree_calls",
                    "process_breakdown_calls",
                    "baseline_totals_match_baseline_breakdown",
                    "all_checkpoint_totals_match_breakdown",
                    "all_checkpoint_totals_match_rows",
                    "all_totals_match_breakdown_sums",
                    "no_stale_snapshot_reuse",
                    "timestamps_ordered",
                    "max_breakdown_age_s",
                )
            },
            "child_inherited_options": data.get("app_child_flag_inheritance", {}).get(
                "child_inherited_options"
            ),
            "child_inheritance_samples": data.get("app_child_flag_inheritance", {}).get(
                "breakdown_sample_count"
            ),
            "close": data.get("close"),
            "workspace": data.get("workspace"),
            "tool_grants": data.get("tool_grants"),
            "credentials": data.get("credentials"),
            "network": data.get("network"),
            "integrity_after": data.get("integrity_after"),
            "original_pins_preserved": data.get("original_pins_preserved"),
            "no_forced_full_gc": data.get("no_forced_full_gc"),
        }
    audit_reports = [
        {
            "label": r.get("label"),
            "status": r.get("status"),
            "complete": r.get("complete"),
            "valid": r.get("valid"),
            "checks_ok": r.get("checks_ok"),
            "mismatches": r.get("mismatches"),
            "missing_checks": r.get("missing_checks"),
        }
        for r in audit.get("reports", [])
    ]
    comparisons = []
    for comp in audit.get("comparisons", []):
        comparisons.append(
            {
                "baseline": comp.get("baseline"),
                "comparison": comp.get("comparison"),
                "comparison_arm": comp.get("comparison_arm"),
                "comparison_node_options": comp.get("comparison_node_options"),
                "matched": comp.get("matched"),
                "paired_deltas": comp.get("paired_deltas"),
                "wins_claimed": comp.get("wins_claimed"),
                "winner": comp.get("winner"),
            }
        )
    pins_after = verify_pins(results_dir / "pins_before.json")
    summary = {
        "schema": "ozma-j12-confirmation-summary-v1",
        "label": LABEL,
        "plan_sha256": plan_sha,
        "order": plan["order"],
        "sequential_reversed_order": True,
        "predeclared_both_included": True,
        "no_reroll": True,
        "histories_not_rewritten": True,
        "reports": reports,
        "timeline_audit": {
            "file": "results/timeline_audit.json",
            "sha256": audit_hash,
            "tool": audit.get("tool"),
            "schema": audit.get("schema"),
            "mode": audit.get("mode"),
            "status": audit.get("status"),
            "complete": audit.get("complete"),
            "valid": audit.get("valid"),
            "wins_claimed": audit.get("wins_claimed"),
            "winner": audit.get("winner"),
            "reports": audit_reports,
            "comparisons": comparisons,
        },
        "original_pins_unchanged_before": pins_before,
        "original_pins_unchanged_after": pins_after,
        "pins_preserved": bool(pins_before["ok"] and pins_after["ok"]),
        "constraints": plan["constraints"],
        "limits": [
            "New independent two-arm confirmation only; both arms predeclared and included in reversed sequential order hgp50_mss8 then default; no reroll and no other arms.",
            "Original files/pins and historical reports are not rewritten; runner writes only under j12/confirmation/results.",
            "Same per-process smaps_rollup snapshot drives both tree totals and corresponding breakdown for baseline and all 65 checkpoints; hook refuses stale/mismatched reuse.",
            "Existing strict ../timeline Rust CLI and audit gates were used unchanged; wins_claimed is false and no policy winner is claimed by the audit.",
            "Synthetic deterministic loopback model only; no real inference, accounts, credentials, tool grants or external network; V8 tuning only, no native ownership or live-release claim.",
            "One Linux x86-64 pinned package/embedded Node sample; sequential single-run confirmation is exploratory and not a statistical or production claim.",
        ],
    }
    write_json(results_dir / "confirmation_summary.json", summary)
    print(
        f"timeline audit: exit={proc.returncode} status={audit.get('status')} "
        f"complete={audit.get('complete')} valid={audit.get('valid')} "
        f"wins_claimed={audit.get('wins_claimed')} pins_preserved={pins_before['ok'] and pins_after['ok']}",
        flush=True,
    )
    ok = (
        proc.returncode == 0
        and audit.get("status") == "valid"
        and audit.get("complete") is True
        and audit.get("valid") is True
        and pins_before["ok"]
        and pins_after["ok"]
    )
    return 0 if ok else 1


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--mode",
        choices=("freeze", "preflight", "arm", "run", "audit", "verify-pins", "net-check-only"),
        default="run",
    )
    parser.add_argument("--arm", choices=tuple(ARM_ORDER), default=None)
    parser.add_argument("--plan", type=Path, default=HERE / "plan.json")
    parser.add_argument("--results-dir", type=Path, default=HERE / "results")
    parser.add_argument("--engine24", type=Path, default=None)
    parser.add_argument("--package", type=Path, default=None)
    parser.add_argument("--in-netns", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args(sys.argv[1:] if argv is None else argv)
    args.results_dir.mkdir(parents=True, exist_ok=True)
    if args.mode == "net-check-only":
        reexec_in_netns()
        sustained = load_sustained()
        print(
            json.dumps(
                sustained.pty_engine24.enforce_network_policy(), indent=2, sort_keys=True
            )
        )
        return 0
    plan, plan_sha = load_plan(args.plan)
    if args.mode == "freeze":
        freeze = freeze_plan(args.plan, args.results_dir)
        print(json.dumps(freeze, indent=2, sort_keys=True))
        return 0
    if args.mode == "verify-pins":
        result = verify_pins(args.results_dir / "pins_before.json")
        print(json.dumps(result, indent=2, sort_keys=True))
        return 0 if result["ok"] else 1
    if args.mode == "preflight":
        sustained = load_sustained()
        engine = (args.engine24 or sustained.DEFAULT_ENGINE24).resolve(strict=True)
        package_root = (args.package or sustained.DEFAULT_PACKAGE).resolve(strict=True)
        return preflight_mode(args.results_dir, engine, package_root)
    if args.mode == "arm":
        if args.arm is None:
            raise SystemExit("--arm required for arm mode")
        return arm_mode(args.results_dir, args.arm, args.engine24, args.package)
    if args.mode == "run":
        return run_mode(args.results_dir)
    if args.mode == "audit":
        return audit_mode(args.results_dir)
    return 1


if __name__ == "__main__":
    raise SystemExit(main())
