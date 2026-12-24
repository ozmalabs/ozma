#!/usr/bin/env python3
"""J13 capture runner: in-memory observer + four sequential 650-turn arms.

Writes only under j13/capture/. Reuses pinned ../j12/confirmation read-only by
import for same-snapshot memory monitoring and network/flag preflight helpers;
never edits sibling directories. Executes predeclared A1/B1/B2/A2 order with no
rerolls, saves per-arm context.json/report.json, and runs existing strict J12
timeline audits with default reports first.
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
import time  # noqa: E402
from datetime import datetime, timezone  # noqa: E402
from pathlib import Path  # noqa: E402

HERE = Path(__file__).resolve().parent
J13 = HERE.parent
JS_RUNNER = J13.parent
CONFIRMATION_DIR = JS_RUNNER / "j12" / "confirmation"
CONFIRMATION_RUNNER = CONFIRMATION_DIR / "run_confirmation.py"
SUSTAINED_PY = JS_RUNNER / "j12" / "sustained" / "sustained.py"
PTY_PATH = JS_RUNNER / "session" / "newer" / "pty_engine24.py"
TIMELINE_BIN = (
    JS_RUNNER / "j12" / "timeline" / "target" / "release" / "ozma-j12-timeline"
)
PLAN_SCHEMA = "ozma-j13-capture-plan-v1"
ARMS = {
    "A1": {
        "arm": "A1",
        "policy": "default",
        "node_options": [],
        "order_index": 0,
    },
    "B1": {
        "arm": "B1",
        "policy": "fixed",
        "node_options": ["--heap-growing-percent=50", "--max-semi-space-size=8"],
        "order_index": 1,
    },
    "B2": {
        "arm": "B2",
        "policy": "fixed",
        "node_options": ["--heap-growing-percent=50", "--max-semi-space-size=8"],
        "order_index": 2,
    },
    "A2": {
        "arm": "A2",
        "policy": "default",
        "node_options": [],
        "order_index": 3,
    },
}
ARM_ORDER = ["A1", "B1", "B2", "A2"]
FORBIDDEN_GC = (
    "expose-gc",
    "gc-global",
    "stress-compaction",
    "full-gc",
    "gc-interval",
)


def utc_now() -> str:
    return (
        datetime.now(timezone.utc)
        .isoformat(timespec="milliseconds")
        .replace("+00:00", "Z")
    )


def sha256_file(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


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
        raise SystemExit("unshare is required for loopback-only isolation")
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


def load_confirmation():
    spec = importlib.util.spec_from_file_location(
        "j12_confirmation_readonly_for_j13", CONFIRMATION_RUNNER
    )
    if spec is None or spec.loader is None:
        raise SystemExit("cannot import pinned J12 confirmation runner")
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


def load_observer_module():
    spec = importlib.util.spec_from_file_location(
        "j13_capture_observer", HERE / "observer.py"
    )
    if spec is None or spec.loader is None:
        raise SystemExit("cannot load observer.py")
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


def load_plan(path: Path) -> tuple[dict, str]:
    raw = path.read_bytes()
    plan = json.loads(raw.decode("utf-8"))
    if plan.get("schema") != PLAN_SCHEMA:
        raise SystemExit("unexpected J13 capture plan schema")
    if plan.get("order") != ARM_ORDER:
        raise SystemExit("unexpected J13 capture arm order")
    if [a["arm"] for a in plan["arms"]] != ARM_ORDER:
        raise SystemExit("unexpected J13 capture arms list")
    if len(plan["arms"]) != len(ARM_ORDER):
        raise SystemExit("plan arms count mismatch")
    for plan_arm, arm_name in zip(plan["arms"], ARM_ORDER):
        for key in ("arm", "policy", "node_options", "order_index"):
            if plan_arm.get(key) != ARMS[arm_name][key]:
                raise SystemExit("plan arms differ from fixed arm definitions")
    if not plan.get("predeclared_all_four_included"):
        raise SystemExit("plan must predeclare all four arms")
    if not plan.get("no_rerolls") or not plan.get("no_exclusions"):
        raise SystemExit("plan must forbid rerolls/exclusions")
    if not plan["smoke"]["required_before_full"]:
        raise SystemExit("smoke must be required before full trials")
    return plan, hashlib.sha256(raw).hexdigest()


def verify_frozen(plan_sha: str, raw: bytes, results_dir: Path) -> dict:
    freeze_path = results_dir / "plan_freeze.json"
    copied = results_dir / "plan.json"
    pins_manifest = results_dir / "pins_before.json"
    if not freeze_path.is_file() or not copied.is_file():
        raise SystemExit("J13 capture plan not frozen: run --mode freeze first")
    freeze = json.loads(freeze_path.read_text())
    if freeze.get("plan_sha256") != plan_sha:
        raise SystemExit("J13 capture plan hash differs from frozen hash")
    if sha256_file(copied) != plan_sha or hashlib.sha256(raw).hexdigest() != plan_sha:
        raise SystemExit("J13 capture frozen plan copy hash mismatch")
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
            raise SystemExit("J13 capture plan already frozen with different hash")
        return existing
    copied.write_bytes(plan_path.read_bytes())
    freeze = {
        "schema": PLAN_SCHEMA,
        "plan_sha256": plan_sha,
        "plan_bytes": len(plan_path.read_bytes()),
        "frozen_utc": plan.get("frozen_utc"),
        "frozen_before_smoke_and_arms": True,
        "copy": "results/plan.json",
        "pins_manifest": "results/pins_before.json",
        "pins_manifest_sha256": sha256_file(pins_manifest),
        "order": ARM_ORDER,
        "predeclared_all_four_included": True,
        "no_rerolls": True,
        "smoke_required_before_full": True,
    }
    write_json(freeze_path, freeze)
    return freeze


def verify_pins(confirmation, manifest_path: Path) -> dict:
    result = confirmation.verify_pins(manifest_path)
    result["scope"] = (
        "pinned J12 confirmation runner/results, sustained.py, pty_engine24.py, timeline Rust gate/source/binary and prior j13 README; writes only under j13/capture/results."
    )
    return result


def pins_summary_brief(result: dict) -> dict:
    return {
        "ok": result.get("ok"),
        "files_checked": result.get("files_checked"),
        "missing": result.get("missing"),
        "mismatched": result.get("mismatched"),
    }


def preflight_mode(results_dir: Path) -> int:
    reexec_in_netns()
    confirmation = load_confirmation()
    observer = load_observer_module()
    plan_path = HERE / "plan.json"
    plan, plan_sha = load_plan(plan_path)
    freeze = verify_frozen(plan_sha, plan_path.read_bytes(), results_dir)
    pins_before = verify_pins(confirmation, results_dir / "pins_before.json")
    if not pins_before["ok"]:
        raise SystemExit(f"pins changed before preflight: {pins_before}")
    sustained = confirmation.load_sustained()
    network = sustained.pty_engine24.enforce_network_policy()
    engine = sustained.DEFAULT_ENGINE24.resolve(strict=True)
    package_root = sustained.DEFAULT_PACKAGE.resolve(strict=True)
    pins = sustained.verify_pins(engine, package_root)
    loader = package_root / "npm-loader.js"
    fixed = ARMS["B1"]["node_options"]
    support = confirmation.flags_support(engine)
    probe_script = (
        'console.log(JSON.stringify({execArgv: process.execArgv, node: process.version}));'
    )
    rc, out, err = confirmation.run_engine_script(engine, fixed, probe_script)
    try:
        parsed = json.loads(out.strip())
    except ValueError:
        parsed = None
    acceptance = {
        "node_options": fixed,
        "exit_status": rc,
        "exec_argv_matches": bool(parsed and parsed.get("execArgv") == fixed),
        "runtime_version": parsed.get("node") if parsed else None,
        "stderr_empty": err == "",
    }
    allowlist = {}
    for opt in fixed:
        rc_opt, _out, err_opt = confirmation.run_engine_script(
            engine, [], probe_script, {"NODE_OPTIONS": opt}
        )
        allowlist[opt] = {
            "allowed": rc_opt == 0,
            "exit_status": rc_opt,
            "disallowed_message": "not allowed in NODE_OPTIONS" in err_opt,
        }
    bad_rc, _bad_out, bad_err = confirmation.run_engine_script(
        engine, ["--not-a-real-flag"], probe_script
    )
    invalid_rejected = bad_rc != 0 and "bad option" in bad_err
    inheritance_fixed = confirmation.child_inheritance_check(engine, loader, fixed)
    inheritance_default = confirmation.child_inheritance_check(engine, loader, [])
    after = sustained.verify_after(engine, package_root, pins)
    pins_after = verify_pins(confirmation, results_dir / "pins_before.json")
    report = {
        "schema": "ozma-j13-capture-preflight-v1",
        "phase": "preflight",
        "label": plan["label"],
        "plan_sha256": plan_sha,
        "frozen": freeze,
        "order": plan["order"],
        "arms": plan["arms"],
        "engine": pins["engine"],
        "package": pins["package"],
        "pty_engine24": pins["pty_engine24"],
        "flags_support": support,
        "runtime_acceptance_fixed": acceptance,
        "node_options_allowlist": allowlist,
        "invalid_flag_rejected": {
            "option": "--not-a-real-flag",
            "exit_status": bad_rc,
            "bad_option_message": "bad option" in bad_err,
            "rejected": invalid_rejected,
        },
        "child_inheritance_fixed": inheritance_fixed,
        "child_inheritance_default": inheritance_default,
        "observer_reuse": {
            "confirmation_runner_sha256": sha256_file(CONFIRMATION_RUNNER),
            "observer_module_sha256": sha256_file(HERE / "observer.py"),
            "observer_no_body_persistence": True,
        },
        "no_forced_full_gc": not any(
            bad in opt.lower() for opt in fixed for bad in FORBIDDEN_GC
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
        and inheritance_fixed["child_inherited_options"]
        and inheritance_default["child_inherited_options"]
        and invalid_rejected
        and after["package_unchanged"]
        and after["pty_engine24_unchanged"]
        and pins_before["ok"]
        and pins_after["ok"]
    )
    print(
        f"capture preflight: flags_supported={sum(1 for v in support['supported'].values() if v)}/{len(support['supported'])} "
        f"fixed_accept={acceptance['exec_argv_matches']} fixed_inherited={inheritance_fixed['child_inherited_options']} "
        f"default_inherited={inheritance_default['child_inherited_options']} package_unchanged={after['package_unchanged']} "
        f"pins_untouched={pins_before['ok'] and pins_after['ok']}",
        flush=True,
    )
    return 0 if ok else 1


def observer_checks(observer_sidecar: dict, report: dict) -> dict:
    requests = observer_sidecar.get("requests", [])
    timeline = report.get("provider_request_timeline", []) or []
    counts = report.get("counts_distinct", {}) or {}
    checks = {
        "request_count_matches_timeline": len(requests) == len(timeline),
        "request_count_matches_http_count": len(requests)
        == counts.get("total_http_provider_request_count", len(requests)),
        "indices_zero_based_sequential": [r.get("index") for r in requests]
        == list(range(len(requests))),
        "turns_match_timeline": all(
            r.get("turn") == tl.get("last_turn")
            for r, tl in zip(requests, timeline)
        ),
        "request_bytes_match_timeline": all(
            r.get("request_bytes") == tl.get("request_bytes")
            for r, tl in zip(requests, timeline)
        ),
        "input_tokens_match_fixture_usage_formula": all(
            r.get("input_tokens") == max(1, int(r.get("request_bytes", 0)) // 4)
            for r in requests
        ),
        "all_ok": all(r.get("ok") is True for r in requests),
        "no_missing_evidence": all(not r.get("missing") for r in requests),
        "messages_arrays_present": all(
            isinstance(r.get("messages"), list) for r in requests
        ),
    }
    checks["all_required_ok"] = all(
        checks[key]
        for key in (
            "request_count_matches_timeline",
            "request_count_matches_http_count",
            "indices_zero_based_sequential",
            "turns_match_timeline",
            "request_bytes_match_timeline",
            "input_tokens_match_fixture_usage_formula",
            "all_ok",
            "no_missing_evidence",
            "messages_arrays_present",
        )
    )
    return checks


def run_observed_arm(
    plan: dict,
    plan_sha: str,
    arm_info: dict,
    results_dir: Path,
    result_dir: Path,
    turns: int,
    freeze: dict,
) -> tuple[dict, dict]:
    confirmation = load_confirmation()
    observer_module = load_observer_module()
    arm = arm_info["arm"]
    options = list(arm_info["node_options"])
    pins_before = verify_pins(confirmation, results_dir / "pins_before.json")
    if not pins_before["ok"]:
        raise SystemExit(f"pins changed before arm {arm}: {pins_before}")
    sustained = confirmation.load_sustained()
    sustained.ARMS = (arm,)
    sustained.NODE_OPTIONS = {arm: options}
    sustained.ARM_OUTPUT_NAMES = {arm: "report.json"}
    sustained.ARM_PARTIAL_NAMES = {arm: "report.partial.json"}
    workload = plan["workload"]
    if turns == workload["turns"]:
        if (
            sustained.TURNS != workload["turns"]
            or sustained.LINES != workload["lines_per_response"]
            or sustained.MAX_PROMPT_TOKENS != workload["max_prompt_tokens_env"]
            or sustained.MAX_OUTPUT_TOKENS != workload["max_output_tokens_env"]
        ):
            raise SystemExit("sustained workload constants differ from plan")
    network = sustained.pty_engine24.enforce_network_policy()
    engine = sustained.DEFAULT_ENGINE24.resolve(strict=True)
    package_root = sustained.DEFAULT_PACKAGE.resolve(strict=True)
    pins = sustained.verify_pins(engine, package_root)
    if pins["pty_engine24"]["sha256_before"] != sustained.PTY_ENGINE24_EXPECTED_SHA256:
        raise SystemExit("read-only pty_engine24.py hash changed")
    loader = package_root / "npm-loader.js"
    result_dir.mkdir(parents=True, exist_ok=True)
    output_path = result_dir / "report.json"
    partial_path = result_dir / "report.partial.json"
    context_path = result_dir / "context.json"
    lines = workload["lines_per_response"]

    observer_state = observer_module.ObserverState(arm)
    monitor = confirmation.SnapshotMemoryMonitor(options)
    original_totals = sustained.pty_engine24.whole_tree_memory
    original_breakdown = sustained.process_breakdown
    original_model_server = sustained.model_server
    try:
        sustained.pty_engine24.whole_tree_memory = monitor.whole_tree_memory
        sustained.process_breakdown = monitor.process_breakdown
        sustained.model_server = observer_module.make_observing_model_server(
            sustained, observer_state
        )
        report = sustained.run_arm(
            arm,
            turns,
            lines,
            workload["settle_s"],
            workload["arm_limit_s"],
            workload["checkpoint_every"],
            result_dir,
            output_path,
            engine,
            loader,
            network,
            pins,
        )
    finally:
        sustained.pty_engine24.whole_tree_memory = original_totals
        sustained.process_breakdown = original_breakdown
        sustained.model_server = original_model_server

    after = sustained.verify_after(engine, package_root, pins)
    pins_after = verify_pins(confirmation, results_dir / "pins_before.json")
    hook_summary, inheritance, whole_events, breakdown_events = monitor.summarize(
        report, options
    )
    sidecar = observer_state.sidecar()
    sidecar_checks = observer_checks(sidecar, report)
    # Response/usage preservation checks from the unchanged synthetic reply
    # formula and report evidence.
    timeline = report.get("provider_request_timeline", []) or []
    response_bytes_formula_ok = all(
        (tl.get("response_bytes") == 0)
        if tl.get("kind") != "messages"
        else (
            tl.get("response_bytes")
            == len(sustained.pty_engine24.synthetic_reply(tl.get("last_turn"), lines))
        )
        for tl in timeline
    )
    response_markers_ok = all(
        (tl.get("response_generated") is True and tl.get("response_delivered") is True)
        for tl in timeline
    )
    sidecar_checks["response_bytes_match_unchanged_formula"] = response_bytes_formula_ok
    sidecar_checks["response_generated_and_delivered"] = response_markers_ok
    sidecar_checks["all_required_ok"] = all(
        sidecar_checks[key]
        for key in (
            "request_count_matches_timeline",
            "request_count_matches_http_count",
            "indices_zero_based_sequential",
            "turns_match_timeline",
            "request_bytes_match_timeline",
            "input_tokens_match_fixture_usage_formula",
            "all_ok",
            "no_missing_evidence",
            "messages_arrays_present",
            "response_bytes_match_unchanged_formula",
            "response_generated_and_delivered",
        )
    )

    observer_summary = observer_state.summary()
    report["j13_capture_label"] = plan["label"]
    report["j13_plan_sha256"] = plan_sha
    report["j13_arm"] = arm
    report["j13_policy"] = arm_info["policy"]
    report["j13_order_index"] = arm_info["order_index"]
    report["j13_arm_order"] = plan["order"]
    report["j13_frozen"] = freeze
    report["diagnostic_instrumented"] = True
    report["diagnostic_disqualified_from_performance_comparisons"] = True
    report["observer_context_file"] = "context.json"
    report["observer_sidecar_schema"] = 1
    report["observer_sidecar_sha256"] = hashlib.sha256(
        json.dumps(sidecar, sort_keys=True).encode()
    ).hexdigest()
    report["observer_checks"] = sidecar_checks
    report["observer_request_summary"] = observer_summary
    report["confirmation_memory_hook"] = hook_summary
    report["app_child_flag_inheritance"] = inheritance
    report["integrity_after"] = after
    report["original_pins_unchanged_before"] = pins_summary_brief(pins_before)
    report["original_pins_unchanged_after"] = pins_summary_brief(pins_after)
    report["original_pins_preserved"] = bool(
        pins_before["ok"] and pins_after["ok"]
    )
    report["sustained_py_reused_read_only"] = True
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
    if not sidecar_checks["all_required_ok"]:
        checks.append("observer checks failed")
    if report["no_forced_full_gc"] is not True:
        checks.append("forbidden forced-GC option")
    report["completion_checks"] = {"ok": not checks, "errors": checks}
    sanitized = sustained.sanitize_report(report)
    # Write observer sidecar (fixed schema-shaped data only; no raw bodies).
    write_json(context_path, sidecar)
    sustained.write_json(output_path, sanitized)
    if not report.get("completed"):
        partial = dict(sanitized)
        partial["status"] = "timed_out" if report.get("timed_out") else "incomplete"
        partial["preserved_partial"] = True
        partial["rows_preserved"] = len(report.get("rows", []))
        partial["checkpoints_preserved"] = len(report.get("checkpoints", []))
        sustained.write_json(partial_path, partial)
    hook_dir = results_dir / "hooks"
    hook_dir.mkdir(parents=True, exist_ok=True)
    sustained.write_json(
        hook_dir / f"{arm}.json",
        sustained.sanitize_report(
            {
                "schema": "ozma-j13-capture-memory-hook-v1",
                "arm": arm,
                "plan_sha256": plan_sha,
                "summary": hook_summary,
                "child_flag_inheritance": inheritance,
                "whole_tree_events": whole_events,
                "breakdown_events": breakdown_events,
            }
        ),
    )
    if not report.get("completed"):
        # Preserve partial context/report (already written); no reroll.
        pass
    print(
        f"arm={arm} policy={arm_info['policy']} completed={report.get('completed')} "
        f"turns={report.get('turns_completed')}/{turns} markers={report.get('observed_output_markers')} "
        f"requests={counts.get('provider_request_count')} observer_requests={len(sidecar['requests'])} "
        f"observer_ok={observer_summary['ok_count']} missing={observer_summary['missing_codes']} "
        f"ambiguous={observer_summary['ambiguous_codes']} "
        f"compaction={report.get('compaction', {}).get('compaction_start_complete_event_count')} "
        f"truncations={report.get('compaction', {}).get('truncation_event_count')} "
        f"elapsed_s={report.get('elapsed_s')} peak_pss_kib={report.get('peak_pss_kib')} "
        f"hook_ok={hook_summary['all_ok']} child_inherited={inheritance['child_inherited_options']} "
        f"checks={checks}",
        flush=True,
    )
    return report, sidecar


def arm_mode(results_dir: Path, arm: str) -> int:
    reexec_in_netns()
    if arm not in ARMS:
        raise SystemExit(f"unknown arm: {arm}")
    plan_path = HERE / "plan.json"
    plan, plan_sha = load_plan(plan_path)
    freeze = verify_frozen(plan_sha, plan_path.read_bytes(), results_dir)
    report, sidecar = run_observed_arm(
        plan,
        plan_sha,
        ARMS[arm],
        results_dir,
        results_dir / arm,
        plan["workload"]["turns"],
        freeze,
    )
    return 0 if report["completion_checks"]["ok"] else 1


def smoke_mode(results_dir: Path) -> int:
    reexec_in_netns()
    plan_path = HERE / "plan.json"
    plan, plan_sha = load_plan(plan_path)
    freeze = verify_frozen(plan_sha, plan_path.read_bytes(), results_dir)
    smoke_cfg = plan["smoke"]
    arm_info = {
        "arm": smoke_cfg["arm"],
        "policy": smoke_cfg["policy"],
        "node_options": list(smoke_cfg["node_options"]),
        "order_index": -1,
    }
    result_dir = results_dir / "smoke"
    report, sidecar = run_observed_arm(
        plan,
        plan_sha,
        arm_info,
        results_dir,
        result_dir,
        smoke_cfg["turns"],
        freeze,
    )
    checks = report["observer_checks"]
    summary = {
        "schema": "ozma-j13-capture-smoke-v1",
        "required_before_full": True,
        "plan_sha256": plan_sha,
        "arm": arm_info["arm"],
        "turns": smoke_cfg["turns"],
        "report_sha256": sha256_file(result_dir / "report.json"),
        "context_sha256": sha256_file(result_dir / "context.json"),
        "report_completed": report.get("completed"),
        "completion_checks": report.get("completion_checks"),
        "observer_checks": checks,
        "observer_request_summary": report.get("observer_request_summary"),
        "context_request_count": len(sidecar["requests"]),
        "extra_provider_request_turns": report.get("extra_provider_request_turns"),
        "all_passed": bool(
            report.get("completed")
            and report["completion_checks"]["ok"]
            and checks["all_required_ok"]
        ),
    }
    write_json(result_dir / "smoke_summary.json", summary)
    print(
        f"smoke arm={arm_info['arm']} turns={smoke_cfg['turns']} passed={summary['all_passed']} "
        f"observer_ok={report['observer_request_summary']['ok_count']}/"
        f"{report['observer_request_summary']['request_count']} "
        f"missing={report['observer_request_summary']['missing_codes']} "
        f"ambiguous={report['observer_request_summary']['ambiguous_codes']}",
        flush=True,
    )
    return 0 if summary["all_passed"] else 1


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
    freeze = verify_frozen(plan_sha, plan_path.read_bytes(), results_dir)
    confirmation = load_confirmation()
    pins_before = verify_pins(confirmation, results_dir / "pins_before.json")
    if not pins_before["ok"]:
        raise SystemExit(f"pins changed before full runs: {pins_before}")
    smoke_summary_path = results_dir / "smoke" / "smoke_summary.json"
    smoke_ok = False
    if smoke_summary_path.is_file():
        smoke = json.loads(smoke_summary_path.read_text())
        smoke_ok = bool(
            smoke.get("all_passed") and smoke.get("plan_sha256") == plan_sha
        )
    if not smoke_ok:
        raise SystemExit("smoke verification missing or failed; refusing full trials")
    statuses = {}
    for arm in plan["order"]:
        print(f"START capture arm={arm} order={plan['order']}", flush=True)
        proc = subprocess.run(arm_command(arm))
        statuses[arm] = proc.returncode
        print(f"END capture arm={arm} exit={proc.returncode}", flush=True)
    pins_after = verify_pins(confirmation, results_dir / "pins_before.json")
    summary = {
        "schema": "ozma-j13-capture-run-v1",
        "label": plan["label"],
        "plan_sha256": plan_sha,
        "order": plan["order"],
        "predeclared_all_four_included": True,
        "no_rerolls": True,
        "no_exclusions": True,
        "preserve_incomplete_arms": True,
        "diagnostic_instrumented": True,
        "diagnostic_disqualified_from_performance_comparisons": True,
        "arm_exit_statuses": statuses,
        "smoke_verified_before_full": smoke_ok,
        "original_pins_unchanged_before": pins_summary_brief(pins_before),
        "original_pins_unchanged_after": pins_summary_brief(pins_after),
        "all_arms_exit_zero": all(v == 0 for v in statuses.values()),
        "pins_preserved": bool(pins_before["ok"] and pins_after["ok"]),
        "finished_utc": utc_now(),
    }
    write_json(results_dir / "run_summary.json", summary)
    audit_rc = audit_mode(results_dir)
    if not summary["pins_preserved"]:
        return 1
    if any(status not in (0, 1) for status in statuses.values()):
        return 1
    return 0 if audit_rc in (0, 1) else 1


def audit_mode(results_dir: Path) -> int:
    plan_path = HERE / "plan.json"
    plan, plan_sha = load_plan(plan_path)
    verify_frozen(plan_sha, plan_path.read_bytes(), results_dir)
    confirmation = load_confirmation()
    pins_before = verify_pins(confirmation, results_dir / "pins_before.json")
    if not pins_before["ok"]:
        raise SystemExit(f"pins changed before audits: {pins_before}")
    link_dir = results_dir / "audit_inputs"
    link_dir.mkdir(parents=True, exist_ok=True)
    for arm in plan["order"]:
        report_path = results_dir / arm / "report.json"
        if not report_path.is_file():
            raise SystemExit(f"missing arm report for audit: {arm}")
        link = link_dir / f"{arm}_report.json"
        target = Path("..") / arm / "report.json"
        if link.is_symlink() or link.exists():
            link.unlink()
        link.symlink_to(target)
    audit_dir = results_dir / "audits"
    audit_dir.mkdir(parents=True, exist_ok=True)
    pairs = [
        {
            "pair_id": "pair1_default_first",
            "base_arm": "A1",
            "comparison_arm": "B1",
            "base_link": link_dir / "A1_report.json",
            "comparison_link": link_dir / "B1_report.json",
            "output": audit_dir / "pair1_A1_B1.json",
        },
        {
            "pair_id": "pair2_default_first",
            "base_arm": "A2",
            "comparison_arm": "B2",
            "base_link": link_dir / "A2_report.json",
            "comparison_link": link_dir / "B2_report.json",
            "output": audit_dir / "pair2_A2_B2.json",
        },
    ]
    summaries = []
    all_rc = []
    for pair in pairs:
        proc = subprocess.run(
            [str(TIMELINE_BIN), str(pair["base_link"]), str(pair["comparison_link"])],
            capture_output=True,
            text=True,
            timeout=180,
            cwd=str(HERE),
        )
        if proc.returncode not in (0, 1):
            raise SystemExit(f"timeline audit failed for {pair['pair_id']}: {proc.stderr[:300]}")
        try:
            audit = json.loads(proc.stdout)
        except ValueError as exc:
            raise SystemExit(f"timeline audit non-JSON for {pair['pair_id']}: {exc}")
        write_json(pair["output"], audit)
        all_rc.append(proc.returncode)
        report_briefs = [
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
        comp_briefs = []
        for comp in audit.get("comparisons", []):
            matched = comp.get("matched", {}) or {}
            paired = comp.get("paired_deltas", {}) or {}
            comp_briefs.append(
                {
                    "baseline": comp.get("baseline"),
                    "comparison": comp.get("comparison"),
                    "matched_status": matched.get("status"),
                    "matched_ok": matched.get("ok"),
                    "matched_mismatches": matched.get("mismatches"),
                    "matched_details": matched.get("details"),
                    "paired_status": paired.get("status"),
                    "paired_ok": paired.get("ok"),
                    "paired_mismatches": paired.get("mismatches"),
                    "wins_claimed": comp.get("wins_claimed"),
                    "winner": comp.get("winner"),
                }
            )
        summaries.append(
            {
                "pair_id": pair["pair_id"],
                "default_first_order": [pair["base_arm"], pair["comparison_arm"]],
                "base_arm": pair["base_arm"],
                "comparison_arm": pair["comparison_arm"],
                "command_order": [
                    f"results/audit_inputs/{pair['base_arm']}_report.json",
                    f"results/audit_inputs/{pair['comparison_arm']}_report.json",
                ],
                "output_file": f"results/audits/{pair['output'].name}",
                "output_sha256": sha256_file(pair["output"]),
                "exit_status": proc.returncode,
                "schema": audit.get("schema"),
                "tool": audit.get("tool"),
                "status": audit.get("status"),
                "complete": audit.get("complete"),
                "valid": audit.get("valid"),
                "wins_claimed": audit.get("wins_claimed"),
                "winner": audit.get("winner"),
                "reports": report_briefs,
                "comparisons": comp_briefs,
            }
        )
    pins_after = verify_pins(confirmation, results_dir / "pins_before.json")
    summary = {
        "schema": "ozma-j13-capture-audit-summary-v1",
        "label": plan["label"],
        "plan_sha256": plan_sha,
        "tool": str(TIMELINE_BIN.relative_to(JS_RUNNER)),
        "tool_sha256": sha256_file(TIMELINE_BIN),
        "no_gate_changes": True,
        "default_first_pair_orders": {
            "pair1_default_first": ["A1", "B1"],
            "pair2_default_first": ["A2", "B2"],
        },
        "pairs": summaries,
        "pins_preserved": bool(pins_before["ok"] and pins_after["ok"]),
        "original_pins_unchanged_before": pins_summary_brief(pins_before),
        "original_pins_unchanged_after": pins_summary_brief(pins_after),
    }
    write_json(audit_dir / "audit_summary.json", summary)
    print(
        "strict audits: "
        + ", ".join(
            f"{p['pair_id']}={p['status']}(exit={p['exit_status']})" for p in summaries
        )
        + f" pins_preserved={summary['pins_preserved']}",
        flush=True,
    )
    return 0 if summary["pins_preserved"] else 1


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--mode",
        choices=(
            "freeze",
            "preflight",
            "smoke",
            "arm",
            "run",
            "audit",
            "verify-pins",
            "net-check-only",
        ),
        default="run",
    )
    parser.add_argument("--arm", choices=tuple(ARM_ORDER), default=None)
    parser.add_argument("--plan", type=Path, default=HERE / "plan.json")
    parser.add_argument("--results-dir", type=Path, default=HERE / "results")
    parser.add_argument("--in-netns", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args(sys.argv[1:] if argv is None else argv)
    args.results_dir.mkdir(parents=True, exist_ok=True)
    if args.mode == "net-check-only":
        reexec_in_netns()
        confirmation = load_confirmation()
        sustained = confirmation.load_sustained()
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
        confirmation = load_confirmation()
        result = verify_pins(confirmation, args.results_dir / "pins_before.json")
        print(json.dumps(result, indent=2, sort_keys=True))
        return 0 if result["ok"] else 1
    if args.mode == "preflight":
        return preflight_mode(args.results_dir)
    if args.mode == "smoke":
        return smoke_mode(args.results_dir)
    if args.mode == "arm":
        if args.arm is None:
            raise SystemExit("--arm required for arm mode")
        return arm_mode(args.results_dir, args.arm)
    if args.mode == "run":
        return run_mode(args.results_dir)
    if args.mode == "audit":
        return audit_mode(args.results_dir)
    return 1


if __name__ == "__main__":
    raise SystemExit(main())
