#!/usr/bin/env python3
"""Independent predeclared J12 policy follow-up: only other tier1 candidate.

Runs hgp50_mss8 (--heap-growing-percent=50 --max-semi-space-size=8) against
default in a fixed ABBA 100-turn x 1,000-line sequence with the unchanged
1,000,000-token ceiling and existing thresholds. This file lives only under
j12/policy/alternate/, imports ../policy_runner.py read-only with bytecode
writes disabled, preserves all initial files/results, and labels itself as an
exploratory post-screen follow-up independent of the primary failed selection.
"""

from __future__ import annotations

import sys

sys.dont_write_bytecode = True

import argparse  # noqa: E402
import hashlib  # noqa: E402
import json  # noqa: E402
import os  # noqa: E402
import shutil  # noqa: E402
import subprocess  # noqa: E402
from pathlib import Path  # noqa: E402

HERE = Path(__file__).resolve().parent
PARENT = HERE.parent
JS_RUNNER = PARENT.parent.parent
sys.path.insert(0, str(PARENT))
import policy_runner as parent  # noqa: E402

base = parent.base
PLAN_SCHEMA = "ozma-j12-policy-alternate-plan-v1"
LABEL = "exploratory_post_screen_independent_of_primary_failed_selection"


def ensure_netns() -> None:
    if "--in-netns" in sys.argv:
        return
    unshare = shutil.which("unshare")
    if not unshare:
        raise SystemExit("unshare is required to enforce network denial")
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


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: Path) -> str:
    return sha256_bytes(path.read_bytes())


def load_plan(path: Path) -> tuple[dict, str, bytes]:
    raw = path.read_bytes()
    plan = json.loads(raw.decode("utf-8"))
    if plan.get("schema") != PLAN_SCHEMA:
        raise SystemExit("unexpected alternate plan schema")
    if plan.get("label") != LABEL:
        raise SystemExit("unexpected alternate follow-up label")
    return plan, sha256_bytes(raw), raw


def verify_frozen(plan_sha: str, raw: bytes, results_dir: Path) -> dict:
    freeze_path = results_dir / "plan_freeze.json"
    copied_path = results_dir / "plan.json"
    manifest_path = results_dir / "parent_files_before.json"
    if not freeze_path.is_file() or not copied_path.is_file():
        raise SystemExit("alternate plan not frozen: run --mode freeze first")
    if not manifest_path.is_file():
        raise SystemExit("parent manifest missing")
    freeze = json.loads(freeze_path.read_text())
    if freeze.get("plan_sha256") != plan_sha:
        raise SystemExit("alternate plan hash differs from frozen hash")
    if sha256_file(copied_path) != plan_sha:
        raise SystemExit("frozen alternate plan copy hash mismatch")
    if sha256_bytes(raw) != plan_sha:
        raise SystemExit("alternate plan source hash mismatch")
    manifest_sha = sha256_file(manifest_path)
    if freeze.get("parent_manifest_sha256") != manifest_sha:
        raise SystemExit("parent manifest hash differs from frozen hash")
    return freeze


def freeze_plan(plan_path: Path, results_dir: Path) -> dict:
    plan, plan_sha, raw = load_plan(plan_path)
    results_dir.mkdir(parents=True, exist_ok=True)
    freeze_path = results_dir / "plan_freeze.json"
    copied_path = results_dir / "plan.json"
    manifest_path = results_dir / "parent_files_before.json"
    if not manifest_path.is_file():
        raise SystemExit("parent manifest missing before freeze")
    manifest_sha = sha256_file(manifest_path)
    if freeze_path.exists():
        existing = json.loads(freeze_path.read_text())
        if existing.get("plan_sha256") != plan_sha:
            raise SystemExit("alternate plan already frozen with a different hash")
        return existing
    copied_path.write_bytes(raw)
    freeze = {
        "schema": PLAN_SCHEMA,
        "label": plan["label"],
        "plan_sha256": plan_sha,
        "plan_bytes": len(raw),
        "frozen_utc": plan.get("frozen_utc"),
        "frozen_before_any_alternate_arm": True,
        "copy": "results/plan.json",
        "parent_manifest": "results/parent_files_before.json",
        "parent_manifest_sha256": manifest_sha,
        "parent_criteria_sha256": plan["relationship_to_primary"][
            "parent_criteria_sha256"
        ],
        "parent_criteria": "../criteria.json",
    }
    base.write_json(freeze_path, freeze)
    return freeze


def verify_parent_untouched(manifest_path: Path) -> dict:
    manifest = json.loads(manifest_path.read_text())
    alt = HERE.resolve()
    root = PARENT.resolve()
    current: dict[str, str] = {}
    for path in sorted(root.rglob("*")):
        if not path.is_file():
            continue
        resolved = path.resolve()
        if resolved == alt or alt in resolved.parents:
            continue
        current[resolved.relative_to(root).as_posix()] = sha256_file(resolved)
    expected = manifest["policy_files"]
    missing = sorted(set(expected) - set(current))
    extra = sorted(set(current) - set(expected))
    mismatched = sorted(
        rel for rel in expected if rel in current and current[rel] != expected[rel]
    )
    external_mismatched = []
    for rel, digest in manifest.get("external_files", {}).items():
        path = JS_RUNNER / rel
        if not path.is_file() or sha256_file(path) != digest:
            external_mismatched.append(rel)
    return {
        "ok": not missing and not extra and not mismatched and not external_mismatched,
        "policy_files_checked": len(expected),
        "external_files_checked": len(manifest.get("external_files", {})),
        "missing_files": missing,
        "extra_files": extra,
        "mismatched_files": mismatched,
        "external_mismatched_files": external_mismatched,
    }


def load_parent_criteria(plan: dict) -> tuple[dict, str]:
    criteria_path = PARENT / "criteria.json"
    raw = criteria_path.read_bytes()
    criteria_sha = sha256_bytes(raw)
    criteria = json.loads(raw.decode("utf-8"))
    expected_sha = plan["relationship_to_primary"]["parent_criteria_sha256"]
    if criteria_sha != expected_sha:
        raise SystemExit("parent criteria hash differs from predeclared plan")
    if criteria.get("schema") != "ozma-j12-policy-criteria-v1":
        raise SystemExit("unexpected parent criteria schema")
    method = plan["methodology"]
    final_cfg = criteria["final"]
    checks = [
        (method["turns"], final_cfg["turns"], "turns"),
        (method["lines_per_response"], final_cfg["lines_per_response"], "lines"),
        (
            method["max_prompt_tokens_env"],
            final_cfg["max_prompt_tokens_env"],
            "max_prompt_tokens_env",
        ),
        (method["sequence"], final_cfg["sequence"], "sequence"),
        (method["pairs"], final_cfg["pairs"], "pairs"),
        (
            method["thresholds"]["target_peak_pss_reduction_fraction"],
            final_cfg["target_peak_pss_reduction_fraction"],
            "target_peak_pss_reduction_fraction",
        ),
        (
            method["thresholds"]["max_added_elapsed_fraction"],
            final_cfg["max_added_elapsed_fraction"],
            "max_added_elapsed_fraction",
        ),
    ]
    for actual, expected, label in checks:
        if actual != expected:
            raise SystemExit(f"plan differs from existing parent criteria: {label}")
    candidate = plan["candidate"]
    planned_options = candidate["node_options"]
    screening = {c["name"]: c["node_options"] for c in criteria["screening"]["candidates"]}
    if screening.get(candidate["name"]) != planned_options:
        raise SystemExit("planned candidate options differ from frozen primary screening")
    return criteria, criteria_sha


def preflight_mode(
    plan: dict,
    plan_sha: str,
    results_dir: Path,
    engine: Path,
    package_root: Path,
) -> int:
    plan_source_raw = (HERE / "plan.json").read_bytes()
    # verify source plan by re-reading via load_plan below in main; verify frozen copy
    freeze = verify_frozen(plan_sha, plan_source_raw, results_dir)
    parent_before = verify_parent_untouched(results_dir / "parent_files_before.json")
    if not parent_before["ok"]:
        raise SystemExit(f"parent files changed before preflight: {parent_before}")
    criteria, criteria_sha = load_parent_criteria(plan)
    network = base.enforce_network_policy()
    env_info = parent.validate_environment(engine, package_root)
    support = parent.flags_support(engine)
    options = plan["candidate"]["node_options"]
    probe_script = (
        'console.log(JSON.stringify({execArgv: process.execArgv, '
        'node: process.version}));'
    )
    rc, out, err = parent.run_engine_script(engine, options, probe_script)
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
        rc_opt, _out_opt, err_opt = parent.run_engine_script(
            engine, [], probe_script, {"NODE_OPTIONS": opt}
        )
        allowlist[opt] = {
            "allowed": rc_opt == 0,
            "exit_status": rc_opt,
            "disallowed_message": "not allowed in NODE_OPTIONS" in err_opt,
        }
    bad_rc, _bad_out, bad_err = parent.run_engine_script(
        engine, ["--not-a-real-flag"], probe_script
    )
    invalid_rejected = bad_rc != 0 and "bad option" in bad_err
    inheritance = parent.child_inheritance_check(
        engine, env_info["loader"], options, network
    )
    pkg = parent.package_after(engine, package_root, env_info)
    parent_after = verify_parent_untouched(results_dir / "parent_files_before.json")
    report = {
        "schema": "ozma-j12-policy-alternate-preflight-v1",
        "phase": "preflight",
        "label": plan["label"],
        "followup_independent": True,
        "primary_result_preserved": True,
        "plan_sha256": plan_sha,
        "criteria_sha256": criteria_sha,
        "frozen": freeze,
        "candidate": plan["candidate"],
        "engine": {
            "runtime_version": env_info["engine_version"],
            "sha256": env_info["engine_sha256"],
            "entry": "original npm-loader.js",
        },
        "package": pkg,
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
        "no_forced_full_gc": not parent.forbidden_gc_flags(options, criteria),
        "parent_files_unchanged_before": parent_before,
        "parent_files_unchanged_after": parent_after,
        "network": network,
    }
    base.write_json(results_dir / "preflight.json", report)
    print(
        "alternate preflight: "
        f"flags_supported={sum(1 for v in support['supported'].values() if v)}/"
        f"{len(support['supported'])} candidate_accept={acceptance['exec_argv_matches']} "
        f"child_inherited={inheritance['child_inherited_options']} "
        f"invalid_rejected={invalid_rejected} package_unchanged={pkg['unchanged']} "
        f"parent_untouched={parent_before['ok'] and parent_after['ok']}",
        flush=True,
    )
    return 0 if (
        acceptance["exec_argv_matches"]
        and inheritance["child_inherited_options"]
        and invalid_rejected
        and pkg["unchanged"]
        and parent_before["ok"]
        and parent_after["ok"]
    ) else 1


def run_mode(
    plan: dict,
    plan_sha: str,
    results_dir: Path,
    engine: Path,
    package_root: Path,
) -> int:
    raw_plan = (HERE / "plan.json").read_bytes()
    freeze = verify_frozen(plan_sha, raw_plan, results_dir)
    parent_before = verify_parent_untouched(results_dir / "parent_files_before.json")
    if not parent_before["ok"]:
        raise SystemExit(f"parent files changed before alternate arms: {parent_before}")
    criteria, criteria_sha = load_parent_criteria(plan)
    network = base.enforce_network_policy()
    env_info = parent.validate_environment(engine, package_root)
    candidate = plan["candidate"]
    selected_name = candidate["name"]
    selected_options = list(candidate["node_options"])
    method = plan["methodology"]
    order_sequence = []
    for pair in method["pairs"]:
        for pos, role in enumerate(pair["order"], 1):
            order_sequence.append(
                {
                    "pair_id": pair["pair_id"],
                    "order_position": pos,
                    "role": role,
                    "run_id": f"alternate_{pair['pair_id']}_{role}",
                }
            )
    runs_compact: list[dict] = []
    all_ok = True
    summary_path = results_dir / "final_runs.json"
    base_payload = {
        "schema": "ozma-j12-policy-alternate-runs-v1",
        "phase": "final",
        "label": plan["label"],
        "title": plan["title"],
        "followup_independent": True,
        "exploratory_post_screen": True,
        "primary_result_preserved": True,
        "plan_sha256": plan_sha,
        "criteria_sha256": criteria_sha,
        "criteria_schema": criteria["schema"],
        "criteria_reference": "../criteria.json",
        "research": (
            "Independent predeclared follow-up: only other tier1 candidate "
            "hgp50_mss8 vs default, fixed ABBA 100 turns x 1000 lines, "
            "1,000,000-token ceiling, existing thresholds"
        ),
        "candidate": candidate,
        "selected": {"name": selected_name, "node_options": selected_options},
        "default": {"name": "default", "node_options": []},
        "turns_requested": method["turns"],
        "lines_per_response": method["lines_per_response"],
        "max_prompt_tokens_env": method["max_prompt_tokens_env"],
        "thresholds": method["thresholds"],
        "sequence": order_sequence,
        "runs": runs_compact,
        "runs_completed": len(runs_compact),
        "no_forced_full_gc": True,
        "native_ownership_claim": False,
        "live_release_claim": False,
    }

    def write_incremental() -> None:
        payload = dict(base_payload)
        payload["runs"] = runs_compact
        payload["runs_completed"] = len(runs_compact)
        base.write_json(summary_path, payload)

    write_incremental()
    for entry in order_sequence:
        role = entry["role"]
        if role == "default":
            options = []
            arm_candidate = "default"
        else:
            options = selected_options
            arm_candidate = selected_name
        run_id = entry["run_id"]
        print(
            f"START {run_id} role={role} options={options} "
            f"load={parent.read_loadavg()['load1']}",
            flush=True,
        )
        report = parent.run_arm(
            run_id=run_id,
            candidate=arm_candidate,
            role=role,
            phase="final",
            pair_id=entry["pair_id"],
            order_position=entry["order_position"],
            node_options=options,
            turns=method["turns"],
            lines=method["lines_per_response"],
            settle=method.get("settle_s", 0.02),
            arm_limit=method.get("arm_limit_s", 720),
            checkpoint_every=method.get("checkpoint_every", 10),
            results_dir=results_dir,
            output_path=results_dir / f"{run_id}.json",
            engine=engine,
            loader=env_info["loader"],
            network=network,
            criteria_sha=criteria_sha,
            criteria=criteria,
        )
        report["label"] = plan["label"]
        report["followup_plan_sha256"] = plan_sha
        report["followup_independent"] = True
        report["exploratory_post_screen"] = True
        report["primary_result_preserved"] = True
        report["parent_criteria_sha256"] = criteria_sha
        check = parent.check_run(report, "final", criteria)
        report["completion_checks"] = check
        base.write_json(results_dir / f"{run_id}.json", report)
        all_ok = all_ok and check["ok"]
        compact = parent.compact_run(report, "final")
        compact.update(
            {
                "label": plan["label"],
                "followup_plan_sha256": plan_sha,
                "followup_independent": True,
                "exploratory_post_screen": True,
                "primary_result_preserved": True,
                "parent_criteria_sha256": criteria_sha,
            }
        )
        runs_compact.append(compact)
        write_incremental()
        print(
            f"DONE {run_id} ok={check['ok']} peak_pss_kib={report['peak_pss_kib']} "
            f"elapsed_s={report['elapsed_s']} checks={check['errors']}",
            flush=True,
        )
    pkg = parent.package_after(engine, package_root, env_info)
    parent_after = verify_parent_untouched(results_dir / "parent_files_before.json")
    summary = dict(base_payload)
    summary.update(
        {
            "runs": runs_compact,
            "runs_completed": len(runs_compact),
            "package": pkg,
            "network": network,
            "parent_files_unchanged_before": parent_before,
            "parent_files_unchanged_after": parent_after,
            "all_runs_valid": all_ok and pkg["unchanged"] and parent_after["ok"],
            "frozen": freeze,
        }
    )
    base.write_json(summary_path, summary)
    return 0 if summary["all_runs_valid"] else 1


def evaluate_mode(plan: dict, plan_sha: str, results_dir: Path) -> int:
    raw_plan = (HERE / "plan.json").read_bytes()
    freeze = verify_frozen(plan_sha, raw_plan, results_dir)
    parent_before = verify_parent_untouched(results_dir / "parent_files_before.json")
    criteria, criteria_sha = load_parent_criteria(plan)
    selector = PARENT / "selector" / "target" / "release" / "j12-policy-select"
    if not selector.is_file():
        raise SystemExit("existing Rust selector release binary missing")
    input_path = results_dir / "final_runs.json"
    output_path = results_dir / "final_evaluation.json"
    if not input_path.is_file():
        raise SystemExit("alternate final_runs.json missing")
    proc = subprocess.run(
        [
            str(selector),
            "evaluate",
            "--criteria",
            str(PARENT / "criteria.json"),
            "--input",
            str(input_path),
            "--output",
            str(output_path),
        ],
        capture_output=True,
        text=True,
        timeout=60,
    )
    if proc.returncode != 0:
        raise SystemExit(f"Rust evaluate failed: {proc.stderr}")
    evaluation = json.loads(output_path.read_text())
    runs_summary = json.loads(input_path.read_text())
    parent_after = verify_parent_untouched(results_dir / "parent_files_before.json")
    parent_selection = PARENT / "results" / "selection.json"
    parent_eval = PARENT / "results" / "final_evaluation.json"
    sanitized_methodology = dict(plan["methodology"])
    sanitized_methodology["engine"] = (
        "unchanged embedded Node24 ozma-js host (configured executable path omitted from runtime summary)"
    )
    summary = {
        "schema": "ozma-j12-policy-alternate-summary-v1",
        "label": plan["label"],
        "title": plan["title"],
        "followup_independent": True,
        "exploratory_post_screen": True,
        "primary_failed_selection": {
            "preserved": True,
            "primary_selection_sha256": (
                sha256_file(parent_selection) if parent_selection.is_file() else None
            ),
            "primary_final_evaluation_sha256": (
                sha256_file(parent_eval) if parent_eval.is_file() else None
            ),
            "parent_criteria_sha256": criteria_sha,
            "note": "This adjacent follow-up does not alter the primary hgp20_mss8 failed latency result; it is separately labelled.",
        },
        "candidate": plan["candidate"],
        "methodology": sanitized_methodology,
        "plan_sha256": plan_sha,
        "criteria_sha256": criteria_sha,
        "frozen": freeze,
        "thresholds": {
            "target_peak_pss_reduction_fraction": evaluation["checks"][
                "target_memory_reduction_fraction"
            ],
            "max_added_elapsed_fraction": evaluation["checks"][
                "max_added_elapsed_fraction"
            ],
        },
        "rust_evaluation_command": "existing ../selector/target/release/j12-policy-select evaluate",
        "rust_evaluation_stdout": proc.stdout.strip(),
        "correctness": evaluation["checks"],
        "paired_differences": evaluation["pairs"],
        "medians": {
            "default": evaluation["default"],
            "selected": evaluation["selected"],
            "comparison": evaluation["comparison"],
        },
        "evaluation_schema": evaluation["schema"],
        "evaluation_input_sha256": evaluation["input_sha256"],
        "invalid_runs": evaluation["invalid_runs"],
        "parent_files_unchanged_before": parent_before,
        "parent_files_unchanged_after": parent_after,
        "package": runs_summary.get("package"),
        "constraints": {
            "no_forced_full_gc": True,
            "no_tuning": True,
            "no_further_candidates": True,
            "no_sibling_changes": True,
            "no_commits": True,
            "native_ownership_claim": False,
            "live_release_claim": False,
        },
        "limits": [
            "Exploratory post-screen follow-up independent of the primary failed hgp20_mss8 selection; the primary result and all initial files are retained untouched.",
            "Only the other tier1 candidate hgp50_mss8 was run; no tuning and no further candidates.",
            "Synthetic loopback Anthropic-format replies only; no real inference, tools, credentials or GitHub login.",
            "Two reversed pairs on a shared busy host; host load is recorded per arm and this is not a production or live-release claim.",
            "V8 tuning only; no native backing or ownership change is claimed.",
        ],
    }
    base.write_json(results_dir / "followup_summary.json", summary)
    print(
        f"alternate evaluation: pass_targets={evaluation['checks']['pass_targets']} "
        f"memory_reduction={evaluation['comparison']['median_peak_pss_reduction_fraction']} "
        f"added_elapsed={evaluation['comparison']['median_added_elapsed_fraction']} "
        f"accounting_identical={evaluation['checks']['accounting_identical']} "
        f"all_runs_valid={evaluation['checks']['all_runs_valid']} "
        f"parent_untouched={parent_before['ok'] and parent_after['ok']}",
        flush=True,
    )
    return 0 if (evaluation["checks"]["all_runs_valid"] and parent_after["ok"]) else 1


def main(argv: list[str] | None = None) -> int:
    ensure_netns()
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--mode",
        choices=(
            "freeze",
            "preflight",
            "run",
            "evaluate",
            "verify-parent",
            "net-check-only",
        ),
        default="run",
    )
    parser.add_argument("--plan", type=Path, default=HERE / "plan.json")
    parser.add_argument("--results-dir", type=Path, default=HERE / "results")
    parser.add_argument("--engine24", type=Path, default=base.DEFAULT_ENGINE24)
    parser.add_argument("--package", type=Path, default=base.DEFAULT_PACKAGE)
    parser.add_argument("--in-netns", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args(sys.argv[1:] if argv is None else argv)
    args.results_dir.mkdir(parents=True, exist_ok=True)
    if args.mode == "net-check-only":
        network = base.enforce_network_policy()
        print(json.dumps(network, indent=2, sort_keys=True))
        return 0
    plan, plan_sha, _raw = load_plan(args.plan)
    if args.mode == "freeze":
        freeze = freeze_plan(args.plan, args.results_dir)
        print(json.dumps(freeze, indent=2, sort_keys=True))
        return 0
    if args.mode == "verify-parent":
        result = verify_parent_untouched(args.results_dir / "parent_files_before.json")
        print(json.dumps(result, indent=2, sort_keys=True))
        return 0 if result["ok"] else 1
    engine = args.engine24.resolve(strict=True)
    package_root = args.package.resolve(strict=True)
    if args.mode == "preflight":
        return preflight_mode(plan, plan_sha, args.results_dir, engine, package_root)
    if args.mode == "run":
        return run_mode(plan, plan_sha, args.results_dir, engine, package_root)
    if args.mode == "evaluate":
        return evaluate_mode(plan, plan_sha, args.results_dir)
    return 1


if __name__ == "__main__":
    raise SystemExit(main())
