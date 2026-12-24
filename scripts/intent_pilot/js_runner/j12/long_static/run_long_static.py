#!/usr/bin/env python3
"""Independent single long validation for frozen hgp50_mss8 flags.

Runs one 650-turn x 1,000-line, 1,000,000-token-ceiling arm through
../sustained/sustained.py read only (imported in process with bytecode writes
disabled and with candidate constants configured only in memory). Compares
read-only against the existing ../sustained/results/sustained_default.json;
default is not rerun. Writes only under j12/long_static/.
"""

from __future__ import annotations

import sys

sys.dont_write_bytecode = True
import os

os.environ["PYTHONDONTWRITEBYTECODE"] = "1"

import argparse  # noqa: E402
import hashlib  # noqa: E402
import importlib.util  # noqa: E402
import json  # noqa: E402
import shutil  # noqa: E402
import statistics  # noqa: E402
import subprocess  # noqa: E402
import tempfile  # noqa: E402
import threading  # noqa: E402
import time  # noqa: E402
from contextlib import contextmanager  # noqa: E402
from pathlib import Path  # noqa: E402

import pexpect  # noqa: E402
import psutil  # noqa: E402

HERE = Path(__file__).resolve().parent
J12 = HERE.parent
SUSTAINED_DIR = J12 / "sustained"
SUSTAINED_PATH = SUSTAINED_DIR / "sustained.py"
REFERENCE_DEFAULT = SUSTAINED_DIR / "results" / "sustained_default.json"
JS_RUNNER = J12.parent
PTY_ENGINE24_PATH = JS_RUNNER / "session" / "newer" / "pty_engine24.py"
PLAN_SCHEMA = "ozma-j12-long-static-plan-v1"
LABEL = "independent_long_validation_hgp50_mss8"
ARM = "hgp50_mss8"
NODE_OPTIONS = ["--heap-growing-percent=50", "--max-semi-space-size=8"]
OUTPUT_NAME = "long_static_hgp50_mss8.json"
PARTIAL_NAME = "long_static_hgp50_mss8.partial.json"
V8_FLAG_NAMES = (
    "--heap-growing-percent",
    "--max-semi-space-size",
    "--optimize-for-size",
    "--min-semi-space-size",
    "--semi-space-growth-factor",
    "--max-old-space-size",
)
FORBIDDEN_GC = (
    "expose-gc",
    "gc-global",
    "stress-compaction",
    "full-gc",
    "gc-interval",
)


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: Path) -> str:
    return sha256_bytes(path.read_bytes())


def ensure_netns() -> None:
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
        raise SystemExit("unexpected long-static plan schema")
    if plan.get("label") != LABEL:
        raise SystemExit("unexpected long-static label")
    if plan["candidate"]["name"] != ARM:
        raise SystemExit("unexpected long-static candidate")
    if plan["candidate"]["node_options"] != NODE_OPTIONS:
        raise SystemExit("unexpected long-static candidate options")
    return plan, sha256_bytes(raw)


def verify_frozen(plan_sha: str, raw: bytes, results_dir: Path) -> dict:
    freeze_path = results_dir / "plan_freeze.json"
    copied_path = results_dir / "plan.json"
    manifest_path = results_dir / "sibling_files_before.json"
    if not freeze_path.is_file() or not copied_path.is_file():
        raise SystemExit("long-static plan not frozen: run --mode freeze first")
    if not manifest_path.is_file():
        raise SystemExit("sibling manifest missing")
    freeze = json.loads(freeze_path.read_text())
    if freeze.get("plan_sha256") != plan_sha:
        raise SystemExit("long-static plan hash differs from frozen hash")
    if sha256_file(copied_path) != plan_sha:
        raise SystemExit("frozen long-static plan copy hash mismatch")
    if sha256_bytes(raw) != plan_sha:
        raise SystemExit("long-static plan source hash mismatch")
    if freeze.get("sibling_manifest_sha256") != sha256_file(manifest_path):
        raise SystemExit("sibling manifest hash differs from frozen hash")
    return freeze


def freeze_plan(plan_path: Path, results_dir: Path) -> dict:
    plan, plan_sha = load_plan(plan_path)
    results_dir.mkdir(parents=True, exist_ok=True)
    freeze_path = results_dir / "plan_freeze.json"
    copied_path = results_dir / "plan.json"
    manifest_path = results_dir / "sibling_files_before.json"
    if not manifest_path.is_file():
        raise SystemExit("sibling manifest missing before freeze")
    if freeze_path.exists():
        existing = json.loads(freeze_path.read_text())
        if existing.get("plan_sha256") != plan_sha:
            raise SystemExit("long-static plan already frozen with a different hash")
        return existing
    copied_path.write_bytes(plan_path.read_bytes())
    freeze = {
        "schema": PLAN_SCHEMA,
        "label": LABEL,
        "plan_sha256": plan_sha,
        "plan_bytes": len(plan_path.read_bytes()),
        "frozen_utc": plan.get("frozen_utc"),
        "frozen_before_any_long_arm": True,
        "copy": "results/plan.json",
        "sibling_manifest": "results/sibling_files_before.json",
        "sibling_manifest_sha256": sha256_file(manifest_path),
        "sustained_py_sha256": plan["relationship_to_existing"]["sustained_py_sha256"],
        "reference_default_sha256": plan["relationship_to_existing"][
            "reference_default"
        ]["sha256"],
    }
    (results_dir / "plan_freeze.json").write_text(
        json.dumps(freeze, indent=2, sort_keys=True) + "\n"
    )
    return freeze


def verify_siblings(manifest_path: Path) -> dict:
    manifest = json.loads(manifest_path.read_text())
    expected: dict[str, str] = manifest["files"]
    mismatched = []
    missing = []
    for rel, digest in expected.items():
        path = JS_RUNNER / rel
        if not path.is_file():
            missing.append(rel)
        elif sha256_file(path) != digest:
            mismatched.append(rel)
    return {
        "ok": not mismatched and not missing,
        "files_checked": len(expected),
        "missing": missing,
        "mismatched": mismatched,
        "scope": "reused sustained.py, existing sustained_default.json reference and read-only pty_engine24.py hashes only; concurrently active sibling files are not claimed.",
    }


def load_sustained():
    spec = importlib.util.spec_from_file_location(
        "sustained_readonly_for_long_static", SUSTAINED_PATH
    )
    if spec is None or spec.loader is None:
        raise SystemExit("cannot load ../sustained/sustained.py")
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


def configure_sustained_in_memory(sustained) -> None:
    sustained.ARMS = (ARM,)
    sustained.NODE_OPTIONS = {ARM: list(NODE_OPTIONS)}
    sustained.ARM_OUTPUT_NAMES = {ARM: OUTPUT_NAME}
    sustained.ARM_PARTIAL_NAMES = {ARM: PARTIAL_NAME}


@contextmanager
def disposable_probe():
    base = "/tmp/opencode" if Path("/tmp/opencode").is_dir() else None
    root = Path(tempfile.mkdtemp(prefix="ozma-j12-longstatic-probe-", dir=base))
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
            exe_name = Path(pr.exe()).name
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
                "exe_basename": exe_name,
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
        return {
            "options": list(options),
            "entries": entries,
            "process_count": len(entries or []),
            "loader_has_options": any(
                e["script_basename"] == "npm-loader.js"
                and e["all_expected_options_present"]
                for e in (entries or [])
            ),
            "app_child_has_options": any(
                e["script_basename"] == "index.js"
                and e["all_expected_options_present"]
                for e in (entries or [])
            ),
            "child_inherited_options": any(
                e["script_basename"] == "npm-loader.js"
                and e["all_expected_options_present"]
                for e in (entries or [])
            )
            and any(
                e["script_basename"] == "index.js"
                and e["all_expected_options_present"]
                for e in (entries or [])
            ),
            "close_after_trust_screen": close_info,
        }
    finally:
        if child is not None and child.isalive():
            try:
                child.close(force=True)
            except Exception:
                pass


def preflight_mode(plan, plan_sha, results_dir, engine, package_root):
    raw_plan = (HERE / "plan.json").read_bytes()
    freeze = verify_frozen(plan_sha, raw_plan, results_dir)
    siblings_before = verify_siblings(results_dir / "sibling_files_before.json")
    if not siblings_before["ok"]:
        raise SystemExit(f"sibling files changed before preflight: {siblings_before}")
    sustained_py_sha = sha256_file(SUSTAINED_PATH)
    if sustained_py_sha != plan["relationship_to_existing"]["sustained_py_sha256"]:
        raise SystemExit("sustained.py hash differs from frozen plan")
    if sha256_file(PTY_ENGINE24_PATH) != plan["relationship_to_existing"]["pty_engine24_sha256"]:
        raise SystemExit("pty_engine24.py hash differs from frozen plan")
    sustained = load_sustained()
    configure_sustained_in_memory(sustained)
    if sustained.TURNS != 650 or sustained.LINES != 1000 or sustained.MAX_PROMPT_TOKENS != 1_000_000:
        raise SystemExit("sustained workload constants differ from expected")
    network = sustained.pty_engine24.enforce_network_policy()
    pins = sustained.verify_pins(engine, package_root)
    loader = package_root / "npm-loader.js"
    support = flags_support(engine)
    probe_script = (
        'console.log(JSON.stringify({execArgv: process.execArgv, node: process.version}));'
    )
    rc, out, err = run_engine_script(engine, NODE_OPTIONS, probe_script)
    try:
        parsed = json.loads(out.strip())
    except ValueError:
        parsed = None
    acceptance = {
        "node_options": NODE_OPTIONS,
        "exit_status": rc,
        "exec_argv_matches": bool(parsed and parsed.get("execArgv") == NODE_OPTIONS),
        "runtime_version": parsed.get("node") if parsed else None,
        "stderr_empty": err == "",
    }
    allowlist = {}
    for opt in NODE_OPTIONS:
        rc_opt, _out_opt, err_opt = run_engine_script(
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
    inheritance = child_inheritance_check(engine, loader, NODE_OPTIONS)
    after = sustained.verify_after(engine, package_root, pins)
    siblings_after = verify_siblings(results_dir / "sibling_files_before.json")
    report = {
        "schema": "ozma-j12-long-static-preflight-v1",
        "phase": "preflight",
        "label": LABEL,
        "plan_sha256": plan_sha,
        "frozen": freeze,
        "candidate": plan["candidate"],
        "workload": plan["workload"],
        "engine": pins["engine"],
        "package": pins["package"],
        "pty_engine24": pins["pty_engine24"],
        "sustained_py_sha256": sustained_py_sha,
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
            bad in opt.lower() for opt in NODE_OPTIONS for bad in FORBIDDEN_GC
        ),
        "integrity_after": after,
        "sibling_files_unchanged_before": siblings_before,
        "sibling_files_unchanged_after": siblings_after,
        "network": network,
        "constraints": plan["constraints"],
    }
    (results_dir / "preflight.json").write_text(
        json.dumps(report, indent=2, sort_keys=True) + "\n"
    )
    ok = (
        acceptance["exec_argv_matches"]
        and inheritance["child_inherited_options"]
        and invalid_rejected
        and after["package_unchanged"]
        and after["pty_engine24_unchanged"]
        and siblings_before["ok"]
        and siblings_after["ok"]
    )
    print(
        f"long_static preflight: flags_supported="
        f"{sum(1 for v in support['supported'].values() if v)}/{len(support['supported'])} "
        f"candidate_accept={acceptance['exec_argv_matches']} "
        f"child_inherited={inheritance['child_inherited_options']} "
        f"package_unchanged={after['package_unchanged']} "
        f"siblings_untouched={siblings_before['ok'] and siblings_after['ok']}",
        flush=True,
    )
    return 0 if ok else 1


class LoadSampler(threading.Thread):
    def __init__(self, interval: float = 10.0):
        super().__init__(daemon=True)
        self.interval = interval
        self.stop_event = threading.Event()
        self.samples: list[dict] = []
        self.lock = threading.Lock()
        self.started_mono = time.monotonic()

    def sample_once(self) -> None:
        try:
            parts = Path("/proc/loadavg").read_text().split()
            item = {
                "elapsed_s": round(time.monotonic() - self.started_mono, 3),
                "load1": round(float(parts[0]), 2),
                "load5": round(float(parts[1]), 2),
                "load15": round(float(parts[2]), 2),
                "runnable_over_total": parts[3],
                "cpu_count": os.cpu_count(),
            }
        except (OSError, ValueError, IndexError):
            item = {
                "elapsed_s": round(time.monotonic() - self.started_mono, 3),
                "load1": None,
                "load5": None,
                "load15": None,
                "runnable_over_total": None,
                "cpu_count": os.cpu_count(),
            }
        with self.lock:
            self.samples.append(item)

    def run(self) -> None:
        while not self.stop_event.wait(self.interval):
            self.sample_once()

    def stop(self) -> None:
        self.stop_event.set()


def summarize_load(samples: list[dict], interval: float) -> dict:
    def values(key: str) -> list[float]:
        return [s[key] for s in samples if isinstance(s.get(key), (int, float))]

    summary = {
        "method": "background /proc/loadavg sampling during single run",
        "sampling_interval_s": interval,
        "sample_count": len(samples),
        "cpu_count": os.cpu_count(),
        "note": "Shared busy host load is concurrent and uncontrolled; record only, not a controlled benchmark.",
    }
    for key in ("load1", "load5", "load15"):
        vals = values(key)
        if vals:
            summary[f"{key}_min"] = min(vals)
            summary[f"{key}_median"] = round(statistics.median(vals), 2)
            summary[f"{key}_max"] = max(vals)
            summary[f"{key}_first"] = vals[0]
            summary[f"{key}_last"] = vals[-1]
            summary[f"{key}_mean"] = round(statistics.fmean(vals), 2)
        else:
            for suffix in ("min", "median", "max", "first", "last", "mean"):
                summary[f"{key}_{suffix}"] = None
    if samples:
        summary["runnable_over_total_first"] = samples[0].get("runnable_over_total")
        summary["runnable_over_total_last"] = samples[-1].get("runnable_over_total")
        summary["runnable_over_total_max"] = max(
            (
                s.get("runnable_over_total")
                for s in samples
                if s.get("runnable_over_total")
            ),
            key=lambda x: int(str(x).split("/")[0]),
            default=None,
        )
    return summary


def row_indices(fields: list[str] | None) -> dict[str, int]:
    fields = fields or []
    wanted = (
        "turn",
        "request_marker",
        "request_marker_in_body",
        "request_bytes",
        "response_marker",
        "response_bytes",
        "visible_marker",
        "visible_ok",
        "pss_kib",
        "pss_anon_kib",
        "pss_file_kib",
        "rss_kib",
        "processes",
    )
    return {name: fields.index(name) for name in wanted if name in fields}


def memory_metrics(report: dict) -> dict:
    rows = report.get("rows") or []
    idx = row_indices(report.get("row_fields"))
    if not rows or len(idx) != 13:
        return {
            "row_count": len(rows),
            "peak_pss_kib": report.get("peak_pss_kib"),
            "peak_pss_anon_kib": None,
            "peak_pss_file_kib": None,
            "peak_rss_kib": report.get("peak_rss_kib"),
            "last_turn_pss_kib": report.get("last_turn_pss_kib"),
            "last_turn_pss_anon_kib": None,
            "last_turn_pss_file_kib": None,
            "last_turn_rss_kib": None,
            "baseline_memory": report.get("baseline_memory"),
        }
    last = rows[-1]
    return {
        "row_count": len(rows),
        "peak_pss_kib": max(r[idx["pss_kib"]] for r in rows),
        "peak_pss_anon_kib": max(r[idx["pss_anon_kib"]] for r in rows),
        "peak_pss_file_kib": max(r[idx["pss_file_kib"]] for r in rows),
        "peak_rss_kib": max(r[idx["rss_kib"]] for r in rows),
        "last_turn_pss_kib": last[idx["pss_kib"]],
        "last_turn_pss_anon_kib": last[idx["pss_anon_kib"]],
        "last_turn_pss_file_kib": last[idx["pss_file_kib"]],
        "last_turn_rss_kib": last[idx["rss_kib"]],
        "baseline_memory": report.get("baseline_memory"),
    }


def delta_metrics(old: dict, new: dict) -> dict:
    result = {}
    for key in ("peak_pss_kib", "peak_pss_anon_kib", "peak_pss_file_kib", "peak_rss_kib"):
        old_v = old.get(key)
        new_v = new.get(key)
        if isinstance(old_v, (int, float)) and isinstance(new_v, (int, float)) and old_v:
            result[f"{key}_delta"] = new_v - old_v
            result[f"{key}_percent"] = round((new_v - old_v) / old_v * 100.0, 3)
        else:
            result[f"{key}_delta"] = None
            result[f"{key}_percent"] = None
    return result


def same_turn_comparison(default_report: dict, candidate_report: dict) -> dict:
    d_rows = default_report.get("rows") or []
    c_rows = candidate_report.get("rows") or []
    d_idx = row_indices(default_report.get("row_fields"))
    c_idx = row_indices(candidate_report.get("row_fields"))
    want = (
        "turn",
        "request_marker",
        "request_marker_in_body",
        "request_bytes",
        "response_marker",
        "response_bytes",
        "visible_marker",
        "visible_ok",
    )
    if len(d_idx) != 13 or len(c_idx) != 13 or any(k not in d_idx or k not in c_idx for k in want):
        return {"error": "row fields missing", "turns_compared": 0}
    d_by_turn = {row[d_idx["turn"]]: row for row in d_rows}
    c_by_turn = {row[c_idx["turn"]]: row for row in c_rows}
    common_turns = sorted(set(d_by_turn) & set(c_by_turn))
    marker_mismatches = []
    req_mismatches = []
    resp_mismatches = []
    for turn in common_turns:
        d = d_by_turn[turn]
        c = c_by_turn[turn]
        exp_req = f"CTXMARK_{turn:04d}"
        exp_resp = f"ENDREPLY{turn:04d}"
        marker_ok = (
            d[d_idx["request_marker"]] == exp_req
            and d[d_idx["response_marker"]] == exp_resp
            and d[d_idx["visible_marker"]] == exp_resp
            and d[d_idx["request_marker_in_body"]] is True
            and d[d_idx["visible_ok"]] is True
            and c[c_idx["request_marker"]] == exp_req
            and c[c_idx["response_marker"]] == exp_resp
            and c[c_idx["visible_marker"]] == exp_resp
            and c[c_idx["request_marker_in_body"]] is True
            and c[c_idx["visible_ok"]] is True
        )
        if not marker_ok:
            marker_mismatches.append(turn)
        if d[d_idx["request_bytes"]] != c[c_idx["request_bytes"]]:
            req_mismatches.append(
                {
                    "turn": turn,
                    "default_request_bytes": d[d_idx["request_bytes"]],
                    "candidate_request_bytes": c[c_idx["request_bytes"]],
                }
            )
        if d[d_idx["response_bytes"]] != c[c_idx["response_bytes"]]:
            resp_mismatches.append(
                {
                    "turn": turn,
                    "default_response_bytes": d[d_idx["response_bytes"]],
                    "candidate_response_bytes": c[c_idx["response_bytes"]],
                }
            )
    expected_turns = set(range(650))
    d_last = d_rows[-1] if d_rows else None
    c_last = c_rows[-1] if c_rows else None
    return {
        "default_row_count": len(d_rows),
        "candidate_row_count": len(c_rows),
        "turns_compared": len(common_turns),
        "expected_650_turn_indices": sorted(common_turns) == sorted(expected_turns),
        "default_visible_markers": default_report.get("observed_output_markers"),
        "candidate_visible_markers": candidate_report.get("observed_output_markers"),
        "default_missing_markers": default_report.get("missing_markers"),
        "candidate_missing_markers": candidate_report.get("missing_markers"),
        "marker_matching_turn_count": len(common_turns) - len(marker_mismatches),
        "all_same_turn_markers_match": not marker_mismatches
        and len(common_turns) == 650
        and default_report.get("observed_output_markers") == 650
        and candidate_report.get("observed_output_markers") == 650
        and not default_report.get("missing_markers")
        and not candidate_report.get("missing_markers"),
        "marker_mismatch_turns": marker_mismatches,
        "request_markers_in_provider_bodies_default": default_report.get(
            "request_markers_in_provider_bodies"
        ),
        "request_markers_in_provider_bodies_candidate": candidate_report.get(
            "request_markers_in_provider_bodies"
        ),
        "response_markers_in_server_responses_default": default_report.get(
            "response_markers_in_server_responses"
        ),
        "response_markers_in_server_responses_candidate": candidate_report.get(
            "response_markers_in_server_responses"
        ),
        "request_bytes_matching_turn_count": len(common_turns) - len(req_mismatches),
        "request_bytes_identical_all_turns": not req_mismatches
        and len(common_turns) == 650,
        "request_bytes_mismatch_turns": req_mismatches,
        "response_bytes_matching_turn_count": len(common_turns) - len(resp_mismatches),
        "response_bytes_identical_all_turns": not resp_mismatches
        and len(common_turns) == 650,
        "response_bytes_mismatch_turns": resp_mismatches,
        "last_request_bytes_default": (
            d_last[d_idx["request_bytes"]] if d_last else None
        ),
        "last_request_bytes_candidate": (
            c_last[c_idx["request_bytes"]] if c_last else None
        ),
        "last_response_bytes_default": (
            d_last[d_idx["response_bytes"]] if d_last else None
        ),
        "last_response_bytes_candidate": (
            c_last[c_idx["response_bytes"]] if c_last else None
        ),
    }


def compaction_metrics(report: dict) -> dict:
    c = report.get("compaction", {}) or {}
    counts = report.get("counts_distinct", {}) or {}
    other_drops = c.get("other_request_bytes_drops", []) or []
    comp_drops = c.get("compaction_associated_request_bytes_drops", []) or []
    return {
        "compaction_start_count": c.get("compaction_start_count"),
        "compaction_complete_count": c.get("compaction_complete_count"),
        "compaction_event_count": c.get("compaction_event_count"),
        "truncation_event_count": c.get("truncation_event_count"),
        "other_event_count": c.get("other_event_count"),
        "all_event_count": c.get("all_event_count"),
        "event_counts": c.get("event_counts"),
        "extra_provider_request_count": counts.get(
            "extra_provider_request_count", report.get("extra_provider_request_count")
        ),
        "compaction_extra_request_count": report.get(
            "compaction_extra_request_count",
            counts.get("compaction_extra_request_count"),
        ),
        "unaccounted_extra_provider_request_count": report.get(
            "unaccounted_extra_provider_request_count",
            counts.get("unaccounted_extra_provider_request_count"),
        ),
        "request_bytes_drop_event_count": len(c.get("request_bytes_drop_events", []) or []),
        "max_request_bytes_drop": c.get("max_request_bytes_drop"),
        "first_request_bytes": c.get("first_request_bytes"),
        "last_request_bytes": c.get("last_request_bytes"),
        "request_bytes_monotonic_non_decreasing": c.get(
            "request_bytes_monotonic_non_decreasing"
        ),
        "compaction_associated_request_bytes_drops": comp_drops,
        "compaction_associated_drops_sha256": sha256_bytes(
            json.dumps(comp_drops, sort_keys=True).encode()
        ),
        "other_request_bytes_drop_count": c.get(
            "other_request_bytes_drop_count", len(other_drops)
        ),
        "other_request_bytes_drops_sha256": sha256_bytes(
            json.dumps(other_drops, sort_keys=True).encode()
        ),
    }


def build_comparison(
    plan: dict,
    plan_sha: str,
    candidate_report: dict,
    default_report: dict,
    inheritance: dict,
    load_summary: dict,
    siblings_before: dict,
    siblings_after: dict,
) -> dict:
    d_mem = memory_metrics(default_report)
    c_mem = memory_metrics(candidate_report)
    memory = {
        "default": d_mem,
        "hgp50_mss8": c_mem,
        "delta_candidate_minus_default": delta_metrics(d_mem, c_mem),
    }
    d_elapsed = default_report.get("elapsed_s")
    c_elapsed = candidate_report.get("elapsed_s")
    elapsed = {
        "default_s": d_elapsed,
        "hgp50_mss8_s": c_elapsed,
        "delta_s": (
            round(c_elapsed - d_elapsed, 3)
            if isinstance(c_elapsed, (int, float)) and isinstance(d_elapsed, (int, float))
            else None
        ),
        "percent": (
            round((c_elapsed - d_elapsed) / d_elapsed * 100.0, 3)
            if isinstance(c_elapsed, (int, float))
            and isinstance(d_elapsed, (int, float))
            and d_elapsed
            else None
        ),
    }
    same_turn = same_turn_comparison(default_report, candidate_report)
    d_comp = compaction_metrics(default_report)
    c_comp = compaction_metrics(candidate_report)
    compaction_compare = {
        "default": d_comp,
        "hgp50_mss8": c_comp,
        "compaction_start_count_equal": d_comp["compaction_start_count"]
        == c_comp["compaction_start_count"],
        "compaction_complete_count_equal": d_comp["compaction_complete_count"]
        == c_comp["compaction_complete_count"],
        "compaction_event_count_equal": d_comp["compaction_event_count"]
        == c_comp["compaction_event_count"],
        "truncation_event_count_equal": d_comp["truncation_event_count"]
        == c_comp["truncation_event_count"],
        "all_event_count_equal": d_comp["all_event_count"]
        == c_comp["all_event_count"],
        "event_counts_equal": d_comp["event_counts"] == c_comp["event_counts"],
        "compaction_associated_drops_equal": d_comp[
            "compaction_associated_drops_sha256"
        ]
        == c_comp["compaction_associated_drops_sha256"],
        "other_request_bytes_drops_equal": d_comp[
            "other_request_bytes_drops_sha256"
        ]
        == c_comp["other_request_bytes_drops_sha256"],
        "extra_request_accounting_equal": d_comp["extra_provider_request_count"]
        == c_comp["extra_provider_request_count"]
        and d_comp["unaccounted_extra_provider_request_count"]
        == c_comp["unaccounted_extra_provider_request_count"],
        "note": "Compaction (start/complete) and truncation event counts are reported separately; request-byte drops separate compaction-associated from other drops.",
    }
    last_request_bytes = (
        (candidate_report.get("request_response_evidence") or {}).get("last_request_bytes")
    )
    last_response_bytes = (
        (candidate_report.get("request_response_evidence") or {}).get("last_response_bytes")
    )
    correctness_checks = {
        "candidate_completed": candidate_report.get("completed") is True,
        "candidate_turns_650": candidate_report.get("turns_completed") == 650,
        "candidate_visible_markers_650": candidate_report.get("observed_output_markers")
        == 650,
        "candidate_no_missing_markers": not candidate_report.get("missing_markers"),
        "same_turn_markers_match_default": same_turn.get("all_same_turn_markers_match")
        is True,
        "candidate_request_response_counts_exact": bool(
            (candidate_report.get("counts_distinct") or {}).get("request_count_ok")
            and (candidate_report.get("counts_distinct") or {}).get("response_count_ok")
            and (candidate_report.get("counts_distinct") or {}).get(
                "output_marker_count_ok"
            )
        ),
        "candidate_compaction_truncation_accounted": candidate_report.get(
            "unaccounted_extra_provider_request_count"
        )
        == 0
        and bool((candidate_report.get("compaction") or {}).get("observed")),
        "candidate_clean_exit": bool(
            (candidate_report.get("close") or {}).get("clean") is True
            and (candidate_report.get("close") or {}).get("method") == "/exit"
            and (candidate_report.get("close") or {}).get("exit_status") == 0
            and (candidate_report.get("close") or {}).get("signal") is None
        ),
        "candidate_no_tool_grants": candidate_report.get("tool_grants") == [],
        "candidate_credentials_absent": all(
            v is False
            for v in (candidate_report.get("credentials") or {}).values()
        ),
        "candidate_loopback_only": (
            (candidate_report.get("network") or {}).get("interfaces") == ["lo"]
            and (candidate_report.get("network") or {}).get("default_route_present")
            is False
            and (candidate_report.get("network") or {}).get("external_connect")
            == "denied"
            and (candidate_report.get("network") or {}).get("loopback_connect")
            == "allowed"
        ),
        "candidate_workspace_clean": bool(
            (candidate_report.get("workspace") or {}).get("empty_at_start") is True
            and (candidate_report.get("workspace") or {}).get(
                "session_only_folder_confirmation"
            )
            is True
            and (candidate_report.get("workspace") or {}).get("workdir_unchanged")
            is True
            and (candidate_report.get("workspace") or {}).get(
                "trusted_folder_persisted"
            )
            is False
            and (candidate_report.get("workspace") or {}).get("disposable_cleaned")
            is True
        ),
        "candidate_fixture_issue_count_zero": (
            (candidate_report.get("fixture") or {}).get("issue_count") == 0
        ),
        "candidate_app_child_flag_inheritance": inheritance.get(
            "child_inherited_options"
        )
        is True,
        "candidate_package_engine_pty_unchanged": bool(
            (candidate_report.get("integrity_after") or {}).get("package_unchanged")
            and (candidate_report.get("integrity_after") or {}).get(
                "pty_engine24_unchanged"
            )
            and (candidate_report.get("pins") or {}).get("engine", {}).get("sha256")
            == (candidate_report.get("integrity_after") or {}).get(
                "engine_sha256_after"
            )
        ),
        "sibling_files_unchanged": bool(
            siblings_before.get("ok") and siblings_after.get("ok")
        ),
        "host_load_recorded": load_summary.get("sample_count", 0) > 0,
    }
    cleanup = {
        "candidate_close": candidate_report.get("close"),
        "candidate_workspace": candidate_report.get("workspace"),
        "partial_preserved": candidate_report.get("partial_preserved"),
        "fixture": candidate_report.get("fixture"),
        "package_engine_pty_integrity_after": candidate_report.get("integrity_after"),
        "sibling_files_before": siblings_before,
        "sibling_files_after": siblings_after,
    }
    limitations = [
        "Single new hgp50_mss8 long run compared with the single existing default report from ../sustained/results/sustained_default.json; default was not rerun.",
        "Single-run exploratory validation only: no repeats, no statistical significance or production/live-release claim; concurrent shared-host load is recorded but uncontrolled.",
        "Default reference and this run occurred at different times under different concurrent host load; timing and memory differences are observational.",
        "Synthetic deterministic Anthropic-format loopback provider only; no real inference, accounts, credentials, tool grants or external network.",
        "Compaction start/complete events and session.truncation events are counted separately; truncation count is not the same as compaction count.",
        "V8 tuning only; no native backing/ownership change is claimed.",
        "Results apply only to this pinned Linux x86-64 Copilot 1.0.63 package and embedded Node 24.22.1 host.",
    ]
    return {
        "schema": "ozma-j12-long-static-comparison-v1",
        "label": LABEL,
        "plan_sha256": plan_sha,
        "frozen": {
            "sustained_py_sha256": plan["relationship_to_existing"]["sustained_py_sha256"],
            "pty_engine24_sha256": plan["relationship_to_existing"]["pty_engine24_sha256"],
            "reference_default_sha256": plan["relationship_to_existing"][
                "reference_default"
            ]["sha256"],
        },
        "candidate": plan["candidate"],
        "workload": plan["workload"],
        "reference_default": {
            "path": "../sustained/results/sustained_default.json",
            "rerun_default": False,
            "arm": "default",
            "node_options": default_report.get("node_options"),
            "completed": default_report.get("completed"),
            "turns_completed": default_report.get("turns_completed"),
            "elapsed_s": default_report.get("elapsed_s"),
            "sha256": plan["relationship_to_existing"]["reference_default"]["sha256"],
        },
        "candidate_report": {
            "path": f"results/{OUTPUT_NAME}",
            "arm": ARM,
            "node_options": candidate_report.get("node_options"),
            "completed": candidate_report.get("completed"),
            "turns_completed": candidate_report.get("turns_completed"),
            "elapsed_s": candidate_report.get("elapsed_s"),
            "last_request_bytes": last_request_bytes,
            "last_response_bytes": last_response_bytes,
        },
        "memory": memory,
        "elapsed": elapsed,
        "same_turn_markers_bytes": same_turn,
        "compaction_truncation_separately": compaction_compare,
        "app_child_flag_inheritance": inheritance,
        "host_load": load_summary,
        "correctness": {
            "checks": correctness_checks,
            "all_candidate_checks_ok": all(correctness_checks.values()),
        },
        "cleanup": cleanup,
        "constraints": {
            "one_long_run_only": True,
            "no_default_rerun": True,
            "no_other_candidates": True,
            "no_forced_full_gc": True,
            "no_sibling_edits": True,
            "no_commits": True,
            "no_native_ownership_claim": True,
            "no_live_release_claim": True,
        },
        "limitations": limitations,
    }


def run_mode(plan, plan_sha, results_dir, engine, package_root):
    raw_plan = (HERE / "plan.json").read_bytes()
    freeze = verify_frozen(plan_sha, raw_plan, results_dir)
    siblings_before = verify_siblings(results_dir / "sibling_files_before.json")
    if not siblings_before["ok"]:
        raise SystemExit(f"sibling files changed before long run: {siblings_before}")
    if sha256_file(SUSTAINED_PATH) != plan["relationship_to_existing"]["sustained_py_sha256"]:
        raise SystemExit("sustained.py hash differs from frozen plan")
    if sha256_file(REFERENCE_DEFAULT) != plan["relationship_to_existing"]["reference_default"]["sha256"]:
        raise SystemExit("reference default report hash differs from frozen plan")
    sustained = load_sustained()
    configure_sustained_in_memory(sustained)
    workload = plan["workload"]
    if (
        sustained.TURNS != workload["turns"]
        or sustained.LINES != workload["lines_per_response"]
        or sustained.MAX_PROMPT_TOKENS != workload["max_prompt_tokens_env"]
        or sustained.MAX_OUTPUT_TOKENS != workload["max_output_tokens_env"]
    ):
        raise SystemExit("sustained.py workload constants differ from plan")
    network = sustained.pty_engine24.enforce_network_policy()
    pins = sustained.verify_pins(engine, package_root)
    if pins["pty_engine24"]["sha256_before"] != sustained.PTY_ENGINE24_EXPECTED_SHA256:
        raise SystemExit("read-only pty_engine24.py hash changed")
    loader = package_root / "npm-loader.js"
    output_path = results_dir / OUTPUT_NAME
    partial_path = results_dir / PARTIAL_NAME

    load_sampler = LoadSampler(interval=10.0)
    inheritance_samples: list[dict] = []
    original_breakdown = sustained.process_breakdown

    def instrumented_breakdown(proc):
        breakdown = original_breakdown(proc)
        entries = cmdline_entries(proc, NODE_OPTIONS)
        inheritance_samples.append(
            {
                "sample_index": len(inheritance_samples) + 1,
                "process_count": len(entries),
                "entries": entries,
            }
        )
        return breakdown

    sustained.process_breakdown = instrumented_breakdown
    try:
        load_sampler.sample_once()
        load_sampler.start()
        report = sustained.run_arm(
            ARM,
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
        load_sampler.stop()
        load_sampler.join(timeout=5)
        sustained.process_breakdown = original_breakdown
        load_sampler.sample_once()

    after = sustained.verify_after(engine, package_root, pins)
    siblings_after = verify_siblings(results_dir / "sibling_files_before.json")
    inheritance = {
        "expected_node_options": NODE_OPTIONS,
        "sample_count": len(inheritance_samples),
        "baseline_sample": inheritance_samples[0] if inheritance_samples else None,
        "all_samples": inheritance_samples,
        "samples_with_loader": sum(
            1
            for s in inheritance_samples
            if any(
                e["script_basename"] == "npm-loader.js"
                and e["all_expected_options_present"]
                for e in s["entries"]
            )
        ),
        "samples_with_app_child": sum(
            1
            for s in inheritance_samples
            if any(
                e["script_basename"] == "index.js"
                and e["all_expected_options_present"]
                for e in s["entries"]
            )
        ),
    }
    inheritance["all_samples_loader_has_options"] = (
        inheritance["sample_count"] > 0
        and inheritance["samples_with_loader"] == inheritance["sample_count"]
    )
    inheritance["all_samples_app_child_has_options"] = (
        inheritance["sample_count"] > 0
        and inheritance["samples_with_app_child"] == inheritance["sample_count"]
    )
    inheritance["child_inherited_options"] = bool(
        inheritance["all_samples_loader_has_options"]
        and inheritance["all_samples_app_child_has_options"]
    )
    load_summary = summarize_load(load_sampler.samples, 10.0)
    load_summary["samples"] = load_sampler.samples

    report["label"] = LABEL
    report["followup_plan_sha256"] = plan_sha
    report["sustained_py_sha256"] = sha256_file(SUSTAINED_PATH)
    report["sustained_py_reused_read_only"] = True
    report["sustained_reader_note"] = (
        "ARM/options configured only in memory; ../sustained/sustained.py untouched"
    )
    report["app_child_flag_inheritance"] = inheritance
    report["host_load"] = load_summary
    report["integrity_after"] = after
    report["sibling_files_unchanged_before"] = siblings_before
    report["sibling_files_unchanged_after"] = siblings_after
    report["frozen_plan"] = freeze
    report["no_forced_full_gc"] = not any(
        bad in opt.lower() for opt in NODE_OPTIONS for bad in FORBIDDEN_GC
    )
    report["never_reran_default"] = True
    report["no_other_candidates_or_tuning"] = True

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
    if not inheritance["child_inherited_options"]:
        checks.append("app child flag inheritance not verified")
    if not siblings_before["ok"] or not siblings_after["ok"]:
        checks.append("sibling files changed")
    if not report["no_forced_full_gc"]:
        checks.append("forbidden forced-GC option")
    report["completion_checks"] = {"ok": not checks, "errors": checks}
    sanitized_report = sustained.sanitize_report(report)
    sustained.write_json(output_path, sanitized_report)
    if not report.get("completed"):
        partial = dict(sanitized_report)
        partial["status"] = "timed_out" if report.get("timed_out") else "incomplete"
        partial["preserved_partial"] = True
        sustained.write_json(partial_path, partial)

    default_report = json.loads(REFERENCE_DEFAULT.read_text())
    comparison = build_comparison(
        plan,
        plan_sha,
        sanitized_report,
        default_report,
        inheritance,
        summarize_load(load_sampler.samples, 10.0),
        siblings_before,
        siblings_after,
    )
    sustained.write_json(results_dir / "comparison.json", sustained.sanitize_report(comparison))
    print(
        f"arm={ARM} completed={report['completed']} clean_exit={report['close']['clean']} "
        f"turns={report['turns_completed']}/{workload['turns']} "
        f"markers={report['observed_output_markers']} "
        f"requests={counts.get('provider_request_count')} "
        f"responses={counts.get('server_response_count')} "
        f"extras={counts.get('extra_provider_request_count')} "
        f"compaction_events={report['compaction']['compaction_start_complete_event_count']} "
        f"truncations={report['compaction']['truncation_event_count']} "
        f"fixture_issues={report['fixture']['issue_count']} "
        f"elapsed_s={report['elapsed_s']} "
        f"peak_pss_kib={report['peak_pss_kib']} "
        f"peak_rss_kib={report['peak_rss_kib']} "
        f"child_inherited={inheritance['child_inherited_options']} "
        f"load_samples={load_summary['sample_count']}",
        flush=True,
    )
    return 0 if report.get("completed") and not checks else 1


def main(argv: list[str] | None = None) -> int:
    ensure_netns()
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--mode",
        choices=("freeze", "preflight", "run", "verify-siblings", "net-check-only"),
        default="run",
    )
    parser.add_argument("--plan", type=Path, default=HERE / "plan.json")
    parser.add_argument("--results-dir", type=Path, default=HERE / "results")
    parser.add_argument("--engine24", type=Path, default=None)
    parser.add_argument("--package", type=Path, default=None)
    parser.add_argument("--in-netns", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args(sys.argv[1:] if argv is None else argv)
    args.results_dir.mkdir(parents=True, exist_ok=True)
    if args.mode == "net-check-only":
        sustained = load_sustained()
        network = sustained.pty_engine24.enforce_network_policy()
        print(json.dumps(network, indent=2, sort_keys=True))
        return 0
    plan, plan_sha = load_plan(args.plan)
    if args.mode == "freeze":
        freeze = freeze_plan(args.plan, args.results_dir)
        print(json.dumps(freeze, indent=2, sort_keys=True))
        return 0
    if args.mode == "verify-siblings":
        result = verify_siblings(args.results_dir / "sibling_files_before.json")
        print(json.dumps(result, indent=2, sort_keys=True))
        return 0 if result["ok"] else 1
    sustained = load_sustained()
    engine = (args.engine24 or sustained.DEFAULT_ENGINE24).resolve(strict=True)
    package_root = (args.package or sustained.DEFAULT_PACKAGE).resolve(strict=True)
    if args.mode == "preflight":
        return preflight_mode(plan, plan_sha, args.results_dir, engine, package_root)
    if args.mode == "run":
        return run_mode(plan, plan_sha, args.results_dir, engine, package_root)
    return 1


if __name__ == "__main__":
    raise SystemExit(main())
