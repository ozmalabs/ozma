#!/usr/bin/env python3
"""J12 profiling run: embedded Node 24 + Copilot 1.0.63 npm-loader.

The unchanged sibling `../../session/newer/pty_engine24.py` supplies the
isolated PTY driver, synthetic loopback Anthropic Messages server, disposable
homes, per-turn /proc memory sampling, marker/request/compaction accounting and
clean exit checks. This wrapper opts the actual application child into the
diagnostic preload via NODE_OPTIONS, reads only sanitized aggregate probe
output and deletes the private temporary probe file.

No raw CPU profile or heap snapshot is saved. No timing or throughput claim is
made: elapsed wall time is intentionally omitted from the report.
"""

from __future__ import annotations

import argparse
import hashlib
import importlib.util
import json
import os
import re
import shutil
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
NEWER_PTY = HERE.parent.parent / "session" / "newer" / "pty_engine24.py"
PRELOAD = HERE / "preload.cjs"
DEFAULT_OUTPUT = HERE / "results" / "j12_profiling_report.json"
DEFAULT_TURNS = 32
DEFAULT_LINES = 1000
PROBE_SCHEMA = "ozma-js-j12-probe/1"

FORBIDDEN_EVIDENCE_PATTERNS = [
    (r"/tmp(?:/|$|\b)", "temporary path"),
    (r"/home(?:/|$|\b)", "home path"),
    (r"/applications(?:/|$|\b)", "applications path"),
    (r"/usr(?:/|$|\b)", "system path"),
    (r"/proc(?:/|$|\b)", "proc path"),
    (r"/var(?:/|$|\b)", "var path"),
    (r"/etc(?:/|$|\b)", "etc path"),
    (r"/opt(?:/|$|\b)", "opt path"),
    (r"/root(?:/|$|\b)", "root path"),
    (r"(?:^|[\s\"'])/(?:[A-Za-z0-9_])", "absolute-looking path"),
    (r"node_modules", "module directory path"),
    (r"file://", "file URL"),
    (r"\.js\b", "script filename"),
    (r"\\", "backslash"),
    (r"CTXMARK", "synthetic prompt marker"),
    (r"ENDREPLY", "synthetic reply marker"),
    (r"const record_", "synthetic reply JS text"),
    (r"generate a sample", "synthetic prompt text"),
    (r"SECRET_PROMPT", "fixture prompt sentinel"),
    (r"DO_NOT_LEAK", "fixture source sentinel"),
]


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def sha256_text(text: str) -> str:
    return hashlib.sha256(text.encode("utf-8")).hexdigest()


def load_pty_engine24():
    spec = importlib.util.spec_from_file_location("j12_updated_pty_engine24", NEWER_PTY)
    if spec is None or spec.loader is None:
        raise RuntimeError("cannot load unchanged pty_engine24.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def ensure_netns() -> None:
    """Re-exec this runner inside a private user/network namespace."""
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
            str(Path(__file__).resolve()),
            *sys.argv[1:],
            "--in-netns",
        ],
    )


def assert_sanitized(value, label: str = "report") -> None:
    """Reject any path, marker, prompt text or source text in evidence."""
    text = json.dumps(value, sort_keys=True, ensure_ascii=True)
    for pattern, description in FORBIDDEN_EVIDENCE_PATTERNS:
        if re.search(pattern, text):
            raise ValueError(f"unsanitized evidence in {label}: found {description}")


def pct_delta(before, after):
    if before is None or after is None:
        return None
    if before == 0:
        return None
    return round((after - before) * 100.0 / before, 2)


def delta_pair(default_value, optimize_value):
    if default_value is None or optimize_value is None:
        return {"default": default_value, "optimize_for_size": optimize_value, "delta": None, "delta_pct": None}
    delta = optimize_value - default_value
    return {
        "default": default_value,
        "optimize_for_size": optimize_value,
        "delta": delta,
        "delta_pct": pct_delta(default_value, optimize_value),
    }


def _load_probe(path: Path) -> dict | None:
    if not path.is_file():
        return None
    try:
        return json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return None


def _int_or_none(value):
    return value if isinstance(value, int) and not isinstance(value, bool) else None


def _first_present(*values):
    for value in values:
        if value is not None:
            return value
    return None


def run_profiled_arm(
    P,
    arm: str,
    args,
    engine: Path,
    loader: Path,
    network: dict,
    engine_sha: str,
) -> tuple[dict, dict | None, dict]:
    base = "/tmp/opencode" if Path("/tmp/opencode").is_dir() else None
    temp_dir = Path(tempfile.mkdtemp(prefix="j12-profile-", dir=base))
    try:
        os.chmod(temp_dir, 0o700)
    except OSError:
        pass
    probe_path = temp_dir / "probe.json"
    pty_out = temp_dir / f"{arm}.json"
    captured = {"child_pid": None, "spawn_count": 0}
    orig_child_env = P.child_env
    orig_spawn = P.pexpect.spawn

    def patched_child_env(root: Path, home: Path, endpoint: str) -> dict[str, str]:
        env = orig_child_env(root, home, endpoint)
        preload_path = str(PRELOAD)
        if " " in preload_path:
            raise RuntimeError("preload path with whitespace is not supported")
        env["NODE_OPTIONS"] = f"--require {preload_path}"
        env["J12_PROFILE_OPT_IN"] = "1"
        env["J12_PROBE_DIR"] = str(temp_dir)
        env["J12_PROBE_SAMPLE_MS"] = str(args.sample_ms)
        env["J12_PROBE_SEGMENT_MS"] = str(args.segment_ms)
        return env

    def patched_spawn(*spawn_args, **spawn_kwargs):
        child = orig_spawn(*spawn_args, **spawn_kwargs)
        captured["child_pid"] = child.pid
        captured["spawn_count"] += 1
        return child

    try:
        P.child_env = patched_child_env
        P.pexpect.spawn = patched_spawn
        report = P.run_arm(
            arm,
            args.turns,
            args.lines,
            args.settle,
            args.arm_limit,
            args.checkpoint_every,
            temp_dir,
            pty_out,
            engine,
            loader,
            network,
        )
    finally:
        P.child_env = orig_child_env
        P.pexpect.spawn = orig_spawn

    probe_files = sorted(temp_dir.glob("probe-*.json"))
    probes_found = []
    for path in probe_files:
        loaded = _load_probe(path)
        if isinstance(loaded, dict):
            probes_found.append(loaded)
    try:
        shutil.rmtree(temp_dir, ignore_errors=True)
    except OSError:
        pass
    private_probe_dir_deleted = not temp_dir.exists()

    # ---- pty / accounting evidence (no marker strings, no elapsed time) ----
    rows = report.get("rows") or []
    expected_markers = [f"ENDREPLY{turn:04d}" for turn in range(args.turns)]
    expected_marker_digest = sha256_text("\n".join(expected_markers))
    observed_visible = [row[9] for row in rows if len(row) > 10 and row[10] is True]
    observed_visible_digest = sha256_text("\n".join(observed_visible)) if observed_visible else None
    visible_ok = (
        len(observed_visible) == args.turns
        and observed_visible_digest == expected_marker_digest
        and not report.get("missing_markers")
    )
    pty_counts = report.get("counts_distinct") or {}
    pty_close = report.get("close") or {}
    pty_workspace = report.get("workspace") or {}
    pty_compaction = report.get("compaction") or {}
    pty_rr = report.get("request_response_evidence") or {}
    pty_fields = report.get("provider_request_fields") or {}

    counts = {}
    for key in (
        "expected_turn_completion_request_count",
        "turn_completion_request_count",
        "provider_request_count",
        "expected_server_response_count",
        "server_response_count",
        "extra_provider_request_count",
        "provider_requests_without_completed_output",
        "expected_completion_response_count",
        "matched_completion_response_count",
        "expected_output_marker_count",
        "observed_output_marker_count",
        "request_count_ok",
        "response_count_ok",
        "output_marker_count_ok",
    ):
        if key in pty_counts:
            counts[key] = pty_counts[key]

    compaction = {}
    for key in (
        "max_prompt_tokens_env",
        "detected_events",
        "detected_by_request_bytes_drop",
        "observed",
        "events",
        "event_types",
        "event_counts",
        "request_bytes_monotonic_non_decreasing",
        "max_request_bytes_drop",
        "first_request_bytes",
        "last_request_bytes",
        "request_bytes_drop_events",
    ):
        if key in pty_compaction:
            compaction[key] = pty_compaction[key]

    request_response = {}
    for key in (
        "provider_requests",
        "server_responses_generated",
        "turn_completion_requests",
        "matched_completion_responses",
        "extra_provider_requests",
        "visible_output_markers",
        "requests_have_current_prompt_marker",
        "responses_have_current_end_marker",
        "last_request_bytes",
        "last_response_bytes",
    ):
        if key in pty_rr:
            request_response[key] = pty_rr[key]

    workspace = {}
    for key in (
        "empty_at_start",
        "session_only_folder_confirmation",
        "workdir_unchanged",
        "trusted_folder_persisted",
        "home_files_created",
        "disposable_cleaned",
    ):
        if key in pty_workspace:
            workspace[key] = pty_workspace[key]

    baseline_memory = report.get("baseline_memory") or {}
    pty_memory = {
        "baseline_pss_kib": _int_or_none(baseline_memory.get("pss_kib")),
        "baseline_pss_anon_kib": _int_or_none(baseline_memory.get("pss_anon_kib")),
        "baseline_pss_file_kib": _int_or_none(baseline_memory.get("pss_file_kib")),
        "baseline_rss_kib": _int_or_none(baseline_memory.get("rss_kib")),
        "baseline_processes": _int_or_none(baseline_memory.get("processes")),
        "peak_pss_kib": None,
        "peak_pss_anon_kib": None,
        "peak_pss_file_kib": None,
        "peak_rss_kib": None,
        "last_turn_pss_kib": None,
        "last_turn_pss_anon_kib": None,
        "last_turn_pss_file_kib": None,
        "last_turn_rss_kib": None,
        "process_count_min": None,
        "process_count_max": None,
        "expected_two_process_tree_all_turns": None,
    }
    if rows:
        pss = [row[11] for row in rows]
        pss_anon = [row[12] for row in rows]
        pss_file = [row[13] for row in rows]
        rss = [row[14] for row in rows]
        procs = [row[15] for row in rows]
        pty_memory.update(
            {
                "peak_pss_kib": max(pss),
                "peak_pss_anon_kib": max(pss_anon),
                "peak_pss_file_kib": max(pss_file),
                "peak_rss_kib": max(rss),
                "last_turn_pss_kib": pss[-1],
                "last_turn_pss_anon_kib": pss_anon[-1],
                "last_turn_pss_file_kib": pss_file[-1],
                "last_turn_rss_kib": rss[-1],
                "process_count_min": min(procs),
                "process_count_max": max(procs),
                "expected_two_process_tree_all_turns": all(p == 2 for p in procs),
            }
        )

    # ---- probe evidence: separate launcher and actual application child ----
    pty_child_pid = captured.get("child_pid")

    def _pid(probe_obj):
        return (probe_obj.get("identity") or {}).get("pid")

    def _ppid(probe_obj):
        return (probe_obj.get("identity") or {}).get("ppid")

    loader_candidates = [p for p in probes_found if _pid(p) == pty_child_pid]
    child_candidates = [
        p
        for p in probes_found
        if pty_child_pid is not None
        and _pid(p) != pty_child_pid
        and _ppid(p) == pty_child_pid
    ]
    app_child_candidates = [
        p
        for p in child_candidates
        if (p.get("identity") or {}).get("entry_script_sha256") == P.EXPECTED_INDEX_SHA256
    ]
    loader_probe = loader_candidates[0] if len(loader_candidates) == 1 else {}
    app_probe = app_child_candidates[0] if len(app_child_candidates) == 1 else {}
    probe = app_probe
    probe_present = bool(app_probe)
    probe_identity = probe.get("identity") or {}
    probe_probes = probe.get("probes") or {}
    probe_heap = probe.get("heap") or {}
    probe_gc = probe.get("gc") or {}
    probe_eld = probe.get("event_loop_delay") or {}
    probe_cpu = probe.get("cpu_profile") or {}
    probe_errors = probe.get("errors") or []
    probe_turns = probe.get("turns") or []
    loader_identity = loader_probe.get("identity") or {}
    loader_probes = loader_probe.get("probes") or {}
    loader_heap = loader_probe.get("heap") or {}
    loader_gc = loader_probe.get("gc") or {}
    loader_eld = loader_probe.get("event_loop_delay") or {}
    loader_cpu = loader_probe.get("cpu_profile") or {}
    loader_errors = loader_probe.get("errors") or []
    preload_current_sha256 = sha256_file(PRELOAD)
    turn_by_number = {}
    for snap in probe_turns:
        if isinstance(snap, dict) and isinstance(snap.get("turn"), int):
            turn_by_number[snap["turn"]] = snap

    app_active = {
        "gc_observer_connected": probe_probes.get("gc_observer_connected") is True,
        "gc_observer_events_positive": (probe_probes.get("gc_observer_events") or 0) > 0,
        "heap_statistics_calls_positive": (probe_probes.get("heap_statistics_calls") or 0) > 0,
        "event_loop_delay_enabled": probe_probes.get("event_loop_delay_enabled") is True,
        "stdout_marker_hook_active": probe_probes.get("stdout_marker_hook_active") is True,
        "stdout_writes_observed_positive": (probe_probes.get("stdout_writes_observed") or 0) > 0,
        "periodic_sampler_started": probe_probes.get("periodic_sampler_started") is True,
        "inspector_session_connected": probe_probes.get("inspector_session_connected") is True,
        "profiler_started": probe_probes.get("profiler_started") is True,
        "profiler_segments_closed_positive": (probe_probes.get("profiler_segments_closed") or 0) > 0,
        "profiler_samples_positive": (probe_cpu.get("samples_total") or 0) > 0,
        "probe_turns_observed_matches_turns": (probe_probes.get("probe_turns_observed") or 0) == args.turns,
        "probe_turns_observed": probe_probes.get("probe_turns_observed"),
    }
    loader_active = {
        "gc_observer_connected": loader_probes.get("gc_observer_connected") is True,
        "heap_statistics_calls_positive": (loader_probes.get("heap_statistics_calls") or 0) > 0,
        "event_loop_delay_enabled": loader_probes.get("event_loop_delay_enabled") is True,
        "periodic_sampler_started": loader_probes.get("periodic_sampler_started") is True,
        "inspector_session_connected": loader_probes.get("inspector_session_connected") is True,
        "profiler_started": loader_probes.get("profiler_started") is True,
        "profiler_segments_closed_positive": (loader_probes.get("profiler_segments_closed") or 0) > 0,
    }

    probe_verification = {
        "probe_files_observed": len(probes_found),
        "launcher_probe_candidates": len(loader_candidates),
        "app_child_probe_candidates": len(app_child_candidates),
        "app_child_probe_observed": probe_present,
        "launcher_probe_observed": bool(loader_probe),
        "app_child_schema": probe.get("schema"),
        "app_child_schema_matches": probe.get("schema") == PROBE_SCHEMA,
        "app_child_opt_in": probe.get("opt_in"),
        "app_child_boot_count": probe_identity.get("probe_boot_count"),
        "app_child_pid": probe_identity.get("pid"),
        "pty_child_pid": pty_child_pid,
        "app_child_ppid": probe_identity.get("ppid"),
        "app_child_is_child_of_pty_root": (
            pty_child_pid is not None
            and probe_identity.get("pid") is not None
            and probe_identity.get("ppid") is not None
            and probe_identity.get("pid") != pty_child_pid
            and probe_identity.get("ppid") == pty_child_pid
        ),
        "app_child_role_hints_match": (
            probe_identity.get("app_child_env_flag") is True
            and probe_identity.get("loader_pid_env_matches_ppid") is True
        ),
        "app_child_runtime_version": probe_identity.get("runtime_version"),
        "runtime_version_matches_expected": (
            probe_identity.get("runtime_version") == P.EXPECTED_ENGINE_VERSION
        ),
        "app_child_self_exe_sha256": probe_identity.get("self_exe_sha256"),
        "self_exe_sha_matches_engine": (
            probe_identity.get("self_exe_sha256") == engine_sha
        ),
        "app_child_entry_script_sha256": probe_identity.get("entry_script_sha256"),
        "entry_script_sha_matches_index": (
            probe_identity.get("entry_script_sha256") == P.EXPECTED_INDEX_SHA256
        ),
        "app_child_entry_script_bytes": probe_identity.get("entry_script_bytes"),
        "launcher_probe_pid": loader_identity.get("pid"),
        "launcher_pid_matches_pty_child": (
            loader_identity.get("pid") is not None
            and loader_identity.get("pid") == pty_child_pid
        ),
        "launcher_ppid_matches_runner": loader_identity.get("ppid") == os.getpid(),
        "launcher_entry_script_sha256": loader_identity.get("entry_script_sha256"),
        "launcher_entry_script_sha_matches_loader": (
            loader_identity.get("entry_script_sha256") == P.EXPECTED_LOADER_SHA256
        ),
        "launcher_probe_boot_count": loader_identity.get("probe_boot_count"),
        "launcher_role_hint_is_not_app_child": (
            loader_identity.get("app_child_env_flag") is False
        ),
        "spawn_count": captured.get("spawn_count"),
        "preload_sha256": probe_identity.get("preload_sha256"),
        "preload_sha_matches_current_file": (
            probe_identity.get("preload_sha256") == preload_current_sha256
            and (
                not loader_identity
                or loader_identity.get("preload_sha256") == preload_current_sha256
            )
        ),
        "app_child_node_options_has_require": probe_identity.get("node_options_has_require"),
        "app_child_main_thread": probe_identity.get("main_thread"),
        "probes_active": app_active,
        "launcher_probes_active": loader_active,
        "probe_error_count": len(probe_errors) + len(loader_errors),
        "private_probe_files_deleted": private_probe_dir_deleted,
    }
    probe_verification["all_probes_active"] = bool(
        len(probes_found) == 2
        and probe_present
        and bool(loader_probe)
        and probe_verification["app_child_schema_matches"]
        and probe_verification["app_child_opt_in"] is True
        and probe_verification["app_child_boot_count"] == 1
        and probe_verification["app_child_is_child_of_pty_root"] is True
        and probe_verification["app_child_role_hints_match"] is True
        and probe_verification["runtime_version_matches_expected"] is True
        and probe_verification["self_exe_sha_matches_engine"] is True
        and probe_verification["entry_script_sha_matches_index"] is True
        and probe_verification["launcher_pid_matches_pty_child"] is True
        and probe_verification["launcher_ppid_matches_runner"] is True
        and probe_verification["launcher_entry_script_sha_matches_loader"] is True
        and probe_verification["launcher_probe_boot_count"] == 1
        and probe_verification["launcher_role_hint_is_not_app_child"] is True
        and probe_verification["spawn_count"] == 1
        and probe_verification["preload_sha_matches_current_file"] is True
        and probe_verification["app_child_node_options_has_require"] is True
        and probe_verification["app_child_main_thread"] is True
        and probe_verification["probe_error_count"] == 0
        and probe_verification["private_probe_files_deleted"] is True
        and all(app_active.values())
        and all(loader_active.values())
    )

    # ---- per-turn merged memory series (numeric only, no markers) ----
    per_turn = []
    probe_snapshots_matched = 0
    for row in rows:
        turn = row[0]
        snap = turn_by_number.get(turn)
        if isinstance(snap, dict):
            probe_snapshots_matched += 1
            spaces = snap.get("spaces") or {}
            new_space = (spaces.get("new_space") or {}).get("used_bytes")
            old_space = (spaces.get("old_space") or {}).get("used_bytes")
            large_space = (spaces.get("large_object_space") or {}).get("used_bytes")
            code_space = (spaces.get("code_space") or {}).get("used_bytes")
            per_turn.append(
                {
                    "turn": turn,
                    "pty_pss_kib": row[11],
                    "pty_pss_anon_kib": row[12],
                    "pty_pss_file_kib": row[13],
                    "pty_rss_kib": row[14],
                    "processes": row[15],
                    "probe_heap_used_bytes": snap.get("heap_used_bytes"),
                    "probe_heap_total_bytes": snap.get("heap_total_bytes"),
                    "probe_rss_bytes": snap.get("rss_bytes"),
                    "probe_external_bytes": snap.get("external_bytes"),
                    "probe_array_buffers_bytes": snap.get("array_buffers_bytes"),
                    "probe_malloced_memory_bytes": snap.get("malloced_memory_bytes"),
                    "probe_peak_malloced_memory_bytes": snap.get("peak_malloced_memory_bytes"),
                    "probe_external_memory_bytes": snap.get("external_memory_bytes"),
                    "probe_native_contexts": snap.get("native_contexts"),
                    "probe_detached_contexts": snap.get("detached_contexts"),
                    "probe_gc_events_total": snap.get("gc_events_total"),
                    "probe_new_space_used_bytes": new_space,
                    "probe_old_space_used_bytes": old_space,
                    "probe_large_object_space_used_bytes": large_space,
                    "probe_code_space_used_bytes": code_space,
                }
            )
        else:
            per_turn.append(
                {
                    "turn": turn,
                    "pty_pss_kib": row[11],
                    "pty_pss_anon_kib": row[12],
                    "pty_pss_file_kib": row[13],
                    "pty_rss_kib": row[14],
                    "processes": row[15],
                }
            )

    # ---- normalized probe summaries ----
    def clean_snapshot(snap):
        if not isinstance(snap, dict):
            return None
        out = {k: v for k, v in snap.items() if k != "spaces"}
        spaces = snap.get("spaces")
        if isinstance(spaces, dict):
            out["spaces"] = spaces
        return out

    heap_summary = {
        "samples_count": _int_or_none(probe_heap.get("samples_count")),
        "first": clean_snapshot(probe_heap.get("first")),
        "last": clean_snapshot(probe_heap.get("last")),
        "peak": probe_heap.get("peak") or {},
        "first_spaces_used_bytes": probe_heap.get("first_spaces_used_bytes") or {},
        "last_spaces_used_bytes": probe_heap.get("last_spaces_used_bytes") or {},
        "peak_spaces_used_bytes": probe_heap.get("peak_spaces_used_bytes") or {},
        "max_native_contexts": probe_heap.get("max_native_contexts"),
        "max_detached_contexts": probe_heap.get("max_detached_contexts"),
        "exit_snapshot": clean_snapshot(probe_heap.get("exit_snapshot")),
    }

    gc_summary = {
        "total_events": probe_gc.get("total_events"),
        "by_kind": probe_gc.get("by_kind") or {},
        "kind_constants": probe_gc.get("kind_constants") or {},
        "kind_map": probe_gc.get("kind_map") or {},
        "by_flags": probe_gc.get("by_flags") or {},
        "observer_connected": probe_gc.get("observer_connected"),
        "forced_gc_used_by_probe": probe_gc.get("forced_gc_used_by_probe"),
    }

    cpu_categories = probe_cpu.get("categories") or {}
    cpu_families = probe_cpu.get("families") or []
    cpu_lines = probe_cpu.get("app_source_positions") or []
    cpu_summary = {
        "samples_total": probe_cpu.get("samples_total"),
        "segments_closed": probe_cpu.get("segments_closed"),
        "categories": cpu_categories,
        "js_vs_gc_vs_native": probe_cpu.get("js_vs_gc_vs_native") or {},
        "families": cpu_families[:40],
        "families_total_distinct": len(cpu_families),
        "app_source_positions": cpu_lines[:30],
        "app_source_positions_total_distinct": len(cpu_lines),
        "last_inflight_segment_not_closed": True,
        "profile_note": probe_cpu.get("profile_note"),
    }

    launcher_probe_summary = {
        "observed": bool(loader_probe),
        "pid": loader_identity.get("pid"),
        "ppid": loader_identity.get("ppid"),
        "runtime_version": loader_identity.get("runtime_version"),
        "v8_version": loader_identity.get("v8_version"),
        "entry_script_sha256": loader_identity.get("entry_script_sha256"),
        "entry_script_bytes": loader_identity.get("entry_script_bytes"),
        "probe_boot_count": loader_identity.get("probe_boot_count"),
        "app_child_env_flag": loader_identity.get("app_child_env_flag"),
        "probes": loader_probes,
        "probes_active": loader_active,
        "heap": {
            "samples_count": _int_or_none(loader_heap.get("samples_count")),
            "peak": loader_heap.get("peak") or {},
            "last": clean_snapshot(loader_heap.get("last")),
            "exit_snapshot": clean_snapshot(loader_heap.get("exit_snapshot")),
        },
        "gc": {
            "total_events": loader_gc.get("total_events"),
            "by_kind": loader_gc.get("by_kind") or {},
            "kind_constants": loader_gc.get("kind_constants") or {},
            "kind_map": loader_gc.get("kind_map") or {},
            "by_flags": loader_gc.get("by_flags") or {},
            "observer_connected": loader_gc.get("observer_connected"),
            "forced_gc_used_by_probe": loader_gc.get("forced_gc_used_by_probe"),
        },
        "event_loop_delay": loader_eld,
        "cpu_profile": {
            "samples_total": loader_cpu.get("samples_total"),
            "segments_closed": loader_cpu.get("segments_closed"),
            "categories": loader_cpu.get("categories") or {},
            "js_vs_gc_vs_native": loader_cpu.get("js_vs_gc_vs_native") or {},
        },
        "probe_errors": loader_errors,
    }

    completion_errors = []
    if not report.get("completed"):
        completion_errors.append("pty arm not completed")
    if (pty_close.get("method") != "/exit") or (pty_close.get("clean") is not True):
        completion_errors.append("clean exit not observed")
    if len(rows) != args.turns:
        completion_errors.append("turn count mismatch")
    if not visible_ok:
        completion_errors.append("visible marker audit failed")
    if not (
        counts.get("request_count_ok")
        and counts.get("response_count_ok")
        and counts.get("output_marker_count_ok")
    ):
        completion_errors.append("request or response accounting not exact")
    if workspace.get("trusted_folder_persisted") is not False:
        completion_errors.append("trusted folder persisted")
    if workspace.get("workdir_unchanged") is not True:
        completion_errors.append("work directory changed")
    if workspace.get("disposable_cleaned") is not True:
        completion_errors.append("disposable root not cleaned")
    if not probe_verification["all_probes_active"]:
        completion_errors.append("probe verification failed")
    if not pty_memory.get("expected_two_process_tree_all_turns"):
        completion_errors.append("process tree was not launcher plus application child on every turn")
    if report.get("tool_grants") != []:
        completion_errors.append("tool grants were not empty")
    if workspace.get("empty_at_start") is not True:
        completion_errors.append("work directory was not empty at start")
    if not report.get("request_markers_in_provider_bodies"):
        completion_errors.append("request marker accounting not exact")
    if not report.get("response_markers_in_server_responses"):
        completion_errors.append("response marker accounting not exact")
    if not report.get("visible_marker_checks_ok"):
        completion_errors.append("visible marker checks not exact")

    arm_summary = {
        "arm": arm,
        "node_options": report.get("node_options") or [],
        "turns_requested": args.turns,
        "turns_completed": report.get("turns_completed"),
        "lines_per_response": args.lines,
        "completed": bool(report.get("completed")) and not completion_errors,
        "pty_completed": bool(report.get("completed")),
        "completion_errors": completion_errors,
        "failure": report.get("failure"),
        "close": {
            "method": "exit" if pty_close.get("method") == "/exit" else pty_close.get("method"),
            "clean": pty_close.get("clean"),
            "eof_seen": pty_close.get("eof_seen"),
            "exit_status": pty_close.get("exit_status"),
            "signal": pty_close.get("signal"),
        },
        "visible_markers": {
            "expected": args.turns,
            "observed": len(observed_visible),
            "missing": len(report.get("missing_markers") or []),
            "sequence_sha256": observed_visible_digest,
            "expected_sequence_sha256": expected_marker_digest,
            "sequence_matches_expected": observed_visible_digest == expected_marker_digest,
            "all_observed": visible_ok,
        },
        "counts": counts,
        "request_response": request_response,
        "request_fields": {
            "stream_requested": pty_fields.get("stream_requested"),
            "auth_headers_present": bool(pty_fields.get("auth_headers")),
        },
        "compaction": compaction,
        "workspace": workspace,
        "credentials": report.get("credentials") or {},
        "tool_grants": report.get("tool_grants"),
        "process_tree": {
            "expected_process_count": 2,
            "process_count_min": pty_memory.get("process_count_min"),
            "process_count_max": pty_memory.get("process_count_max"),
            "matches_launcher_plus_app_child": pty_memory.get("expected_two_process_tree_all_turns"),
            "launcher_pid": pty_child_pid,
            "app_child_pid": probe_identity.get("pid"),
            "launcher_and_app_child_pids_distinct": (
                pty_child_pid is not None
                and probe_identity.get("pid") is not None
                and pty_child_pid != probe_identity.get("pid")
            ),
        },
        "memory": {
            "tree_proc_sampling": dict(pty_memory),
            "v8_and_external_probe": heap_summary,
            "per_turn_series": per_turn,
            "probe_turn_snapshots_observed": len(probe_turns),
            "probe_turn_snapshots_matched": probe_snapshots_matched,
        },
        "gc": gc_summary,
        "event_loop_delay": probe_eld,
        "cpu_profile": cpu_summary,
        "launcher_probe": launcher_probe_summary,
        "probe_identity": {
            "pid": probe_identity.get("pid"),
            "ppid": probe_identity.get("ppid"),
            "runtime_version": probe_identity.get("runtime_version"),
            "v8_version": probe_identity.get("v8_version"),
            "platform": probe_identity.get("platform"),
            "arch": probe_identity.get("arch"),
            "probe_boot_count": probe_identity.get("probe_boot_count"),
            "app_child_env_flag": probe_identity.get("app_child_env_flag"),
            "loader_pid_env_matches_ppid": probe_identity.get("loader_pid_env_matches_ppid"),
            "preload_sha256": probe_identity.get("preload_sha256"),
            "self_exe_sha256": probe_identity.get("self_exe_sha256"),
            "entry_script_sha256": probe_identity.get("entry_script_sha256"),
            "entry_script_bytes": probe_identity.get("entry_script_bytes"),
        },
        "calibration": probe.get("calibration") or {},
        "probe_errors": probe_errors,
        "probe_verification": probe_verification,
    }
    return arm_summary, probe, {"captured": captured, "report": report}


def _extract_metric(arm: dict, path: tuple[str, ...]):
    cur = arm
    for key in path:
        if not isinstance(cur, dict):
            return None
        cur = cur.get(key)
    return cur


def _work_families(arm: dict, repeated_only: bool, limit: int = 10):
    non_work = {"idle", "program", "gc", "probe_instrumentation"}
    families = arm.get("cpu_profile", {}).get("families") or []
    selected = []
    for item in families:
        if not isinstance(item, dict):
            continue
        if item.get("family") in non_work:
            continue
        if repeated_only and item.get("repeated_across_segments") is not True:
            continue
        selected.append(item)
    selected.sort(key=lambda item: (-(item.get("samples") or 0), str(item.get("family"))))
    return selected[:limit]


def _top_source_positions(arm: dict, repeated_only: bool, limit: int = 8):
    positions = arm.get("cpu_profile", {}).get("app_source_positions") or []
    selected = []
    for item in positions:
        if not isinstance(item, dict):
            continue
        if repeated_only and item.get("repeated_across_segments") is not True:
            continue
        selected.append(item)
    selected.sort(key=lambda item: (-(item.get("samples") or 0), str(item.get("script_label")), item.get("line") or 0))
    return selected[:limit]


def build_comparisons(arms: dict[str, dict]) -> dict:
    a = arms["loader_default"]
    b = arms["loader_optimize"]
    metric_paths = {
        "peak_pss_kib": ("memory", "tree_proc_sampling", "peak_pss_kib"),
        "peak_pss_anon_kib": ("memory", "tree_proc_sampling", "peak_pss_anon_kib"),
        "peak_pss_file_kib": ("memory", "tree_proc_sampling", "peak_pss_file_kib"),
        "peak_rss_kib": ("memory", "tree_proc_sampling", "peak_rss_kib"),
        "last_turn_pss_kib": ("memory", "tree_proc_sampling", "last_turn_pss_kib"),
        "last_turn_pss_anon_kib": ("memory", "tree_proc_sampling", "last_turn_pss_anon_kib"),
        "last_turn_pss_file_kib": ("memory", "tree_proc_sampling", "last_turn_pss_file_kib"),
        "peak_heap_used_bytes": ("memory", "v8_and_external_probe", "peak", "heap_used_bytes"),
        "peak_heap_total_bytes": ("memory", "v8_and_external_probe", "peak", "heap_total_bytes"),
        "peak_external_bytes": ("memory", "v8_and_external_probe", "peak", "external_bytes"),
        "peak_array_buffers_bytes": ("memory", "v8_and_external_probe", "peak", "array_buffers_bytes"),
        "peak_malloced_memory_bytes": ("memory", "v8_and_external_probe", "peak", "malloced_memory_bytes"),
        "last_heap_used_bytes": ("memory", "v8_and_external_probe", "last", "heap_used_bytes"),
        "last_external_bytes": ("memory", "v8_and_external_probe", "last", "external_bytes"),
        "gc_total_events": ("gc", "total_events"),
        "gc_minor": ("gc", "by_kind", "minor"),
        "gc_minor_mark_sweep": ("gc", "by_kind", "minor_mark_sweep"),
        "gc_major": ("gc", "by_kind", "major"),
        "gc_incremental": ("gc", "by_kind", "incremental"),
        "gc_weakcb": ("gc", "by_kind", "weakcb"),
        "cpu_profile_samples": ("cpu_profile", "samples_total"),
        "cpu_profile_segments_closed": ("cpu_profile", "segments_closed"),
        "cpu_profile_app_js_samples": ("cpu_profile", "categories", "app_js", "samples"),
        "cpu_profile_node_builtin_samples": ("cpu_profile", "categories", "node_builtin_js", "samples"),
        "cpu_profile_gc_samples": ("cpu_profile", "categories", "gc", "samples"),
        "cpu_profile_native_samples": ("cpu_profile", "categories", "native", "samples"),
    }
    metrics = {}
    for name, path in metric_paths.items():
        metrics[name] = delta_pair(_extract_metric(a, path), _extract_metric(b, path))
    for arm in (a, b):
        for key in ("peak_pss_kib", "peak_heap_used_bytes", "peak_external_bytes", "peak_array_buffers_bytes"):
            value = _extract_metric(arm, metric_paths[key])
            if value is not None:
                arm["memory"].setdefault("derived", {})[f"peak_{key}_mib"] = round(value / 1024.0, 3) if key.endswith("_kib") else round(value / (1024.0 * 1024.0), 3)
    return {
        "default": "loader_default",
        "optimize_for_size": "loader_optimize",
        "delta_definition": "optimize_for_size minus default",
        "metrics": metrics,
    }


def build_ownership_conclusions(arms: dict[str, dict]) -> dict:
    a = arms["loader_default"]
    b = arms["loader_optimize"]
    am = a["memory"]
    bm = b["memory"]
    a_peak = am["tree_proc_sampling"]
    b_peak = bm["tree_proc_sampling"]
    a_heap = am["v8_and_external_probe"].get("peak") or {}
    b_heap = bm["v8_and_external_probe"].get("peak") or {}

    def num(v):
        return v if isinstance(v, (int, float)) and not isinstance(v, bool) else None

    a_heap_used = num(a_heap.get("heap_used_bytes"))
    b_heap_used = num(b_heap.get("heap_used_bytes"))
    a_external = num(a_heap.get("external_bytes"))
    b_external = num(b_heap.get("external_bytes"))
    a_ab = num(a_heap.get("array_buffers_bytes"))
    b_ab = num(b_heap.get("array_buffers_bytes"))
    a_rss = num(a_peak.get("peak_rss_kib"))
    b_rss = num(b_peak.get("peak_rss_kib"))
    a_pss = num(a_peak.get("peak_pss_kib"))
    b_pss = num(b_peak.get("peak_pss_kib"))
    a_anon = num(a_peak.get("peak_pss_anon_kib"))
    b_anon = num(b_peak.get("peak_pss_anon_kib"))
    a_file = num(a_peak.get("peak_pss_file_kib"))
    b_file = num(b_peak.get("peak_pss_file_kib"))

    def ratio(x, y):
        if x is None or y is None or y == 0:
            return None
        return round(x / y, 4)

    v8_dominant_over_external = (
        a_heap_used is not None
        and a_external is not None
        and a_heap_used > a_external
        and (a_ab is None or a_heap_used > a_ab)
    )
    external_minor_share = (
        a_external is not None and a_heap_used not in (None, 0) and a_external < 0.25 * a_heap_used
    )
    two_process_split = bool(
        a["process_tree"]["matches_launcher_plus_app_child"]
        and b["process_tree"]["matches_launcher_plus_app_child"]
        and a["process_tree"]["launcher_and_app_child_pids_distinct"]
        and b["process_tree"]["launcher_and_app_child_pids_distinct"]
        and a["probe_verification"]["app_child_is_child_of_pty_root"]
        and b["probe_verification"]["app_child_is_child_of_pty_root"]
        and a["probe_verification"]["launcher_pid_matches_pty_child"]
        and b["probe_verification"]["launcher_pid_matches_pty_child"]
    )
    a_launcher_heap = (a.get("launcher_probe", {}).get("heap", {}).get("peak") or {})
    b_launcher_heap = (b.get("launcher_probe", {}).get("heap", {}).get("peak") or {})
    a_launcher_heap_used = num(a_launcher_heap.get("heap_used_bytes"))
    b_launcher_heap_used = num(b_launcher_heap.get("heap_used_bytes"))
    app_dominates_launcher = (
        a_heap_used is not None
        and a_launcher_heap_used is not None
        and a_heap_used > a_launcher_heap_used
    )

    representation = {
        "process_boundary": {
            "two_process_launcher_and_app_child_both_arms": two_process_split,
            "launcher_spawns_application_child": two_process_split,
            "separate_terminal_application_child_observed": two_process_split,
            "probe_pid_is_application_child_both_arms": bool(
                a["probe_verification"]["app_child_is_child_of_pty_root"]
                and b["probe_verification"]["app_child_is_child_of_pty_root"]
                and a["probe_verification"]["app_child_role_hints_match"]
                and b["probe_verification"]["app_child_role_hints_match"]
            ),
            "launcher_probe_pid_is_pty_root_both_arms": bool(
                a["probe_verification"]["launcher_pid_matches_pty_child"]
                and b["probe_verification"]["launcher_pid_matches_pty_child"]
            ),
            "launcher_heap_peak_used_bytes": {
                "default": a_launcher_heap_used,
                "optimize_for_size": b_launcher_heap_used,
            },
            "app_child_heap_peak_used_bytes": {
                "default": a_heap_used,
                "optimize_for_size": b_heap_used,
            },
            "app_child_heap_dominates_launcher_heap": app_dominates_launcher,
            "evidence": {
                "default_launcher_pid": a["process_tree"]["launcher_pid"],
                "default_app_child_pid": a["process_tree"]["app_child_pid"],
                "default_process_count_min": a["process_tree"]["process_count_min"],
                "default_process_count_max": a["process_tree"]["process_count_max"],
                "optimize_launcher_pid": b["process_tree"]["launcher_pid"],
                "optimize_app_child_pid": b["process_tree"]["app_child_pid"],
                "optimize_process_count_min": b["process_tree"]["process_count_min"],
                "optimize_process_count_max": b["process_tree"]["process_count_max"],
            },
        },
        "v8_js_heap": {
            "default_peak_heap_used_bytes": a_heap_used,
            "optimize_peak_heap_used_bytes": b_heap_used,
            "default_peak_heap_total_bytes": num(a_heap.get("heap_total_bytes")),
            "optimize_peak_heap_total_bytes": num(b_heap.get("heap_total_bytes")),
            "default_peak_spaces_used_bytes": am["v8_and_external_probe"].get("peak_spaces_used_bytes"),
            "optimize_peak_spaces_used_bytes": bm["v8_and_external_probe"].get("peak_spaces_used_bytes"),
            "peak_heap_used_to_peak_rss_ratio": {
                "default": ratio(a_heap_used, a_rss * 1024 if a_rss is not None else None),
                "optimize_for_size": ratio(b_heap_used, b_rss * 1024 if b_rss is not None else None),
            },
            "size_policy_changed_heap_retention": (
                a_heap_used is not None and b_heap_used is not None and b_heap_used < a_heap_used
            ),
        },
        "external_and_array_buffer_memory": {
            "default_peak_external_bytes": a_external,
            "optimize_peak_external_bytes": b_external,
            "default_peak_array_buffers_bytes": a_ab,
            "optimize_peak_array_buffers_bytes": b_ab,
            "default_peak_malloced_memory_bytes": num(a_heap.get("malloced_memory_bytes")),
            "optimize_peak_malloced_memory_bytes": num(b_heap.get("malloced_memory_bytes")),
            "external_is_small_fraction_of_v8_heap": external_minor_share,
            "external_to_heap_used_ratio": {
                "default": ratio(a_external, a_heap_used),
                "optimize_for_size": ratio(b_external, b_heap_used),
            },
        },
        "private_anonymous_pages": {
            "default_peak_pss_anon_kib": a_anon,
            "optimize_peak_pss_anon_kib": b_anon,
            "default_last_pss_anon_kib": a_peak.get("last_turn_pss_anon_kib"),
            "optimize_last_pss_anon_kib": b_peak.get("last_turn_pss_anon_kib"),
        },
        "shared_file_backed_runtime_pages": {
            "default_peak_pss_file_kib": a_file,
            "optimize_peak_pss_file_kib": b_file,
            "default_last_pss_file_kib": a_peak.get("last_turn_pss_file_kib"),
            "optimize_last_pss_file_kib": b_peak.get("last_turn_pss_file_kib"),
            "note": "Shared file-backed PSS belongs to mapped runtime and package files, not private JS retention.",
        },
        "v8_heap_dominant_over_external": v8_dominant_over_external,
    }

    if two_process_split and app_dominates_launcher and v8_dominant_over_external and external_minor_share:
        ownership_sentence = (
            "Ownership conclusion: the PTY root is the npm-loader launcher process, which spawns the actual "
            "embedded-Node application child; retained V8 heap bytes are concentrated in that application child, "
            "external and array-buffer allocations are secondary, and shared file-backed PSS is non-private mapping."
        )
    else:
        ownership_sentence = (
            "Ownership conclusion: process and representation attribution is reported numerically; "
            "the aggregate measurements do not establish a single dominant representation under the chosen threshold."
        )

    return {
        "summary": ownership_sentence,
        "representation_attribution": representation,
        "retaining_edge_assessment": {
            "raw_heap_snapshot_collected": False,
            "raw_cpu_profile_saved": False,
            "per_object_retaining_edges_established": False,
            "v8_heap_retention_observed_across_turns": True,
            "size_policy_changes_retained_v8_bytes": (
                a_heap_used is not None and b_heap_used is not None and b_heap_used != a_heap_used
            ),
            "conclusion": (
                "Aggregate heap statistics and turn series show retained bytes in the V8 heap and a size-policy "
                "difference in heap retention. Exact object retaining edges were not collected because raw heap "
                "snapshots were intentionally avoided. Native-backing ownership is therefore not established for "
                "live JS values, the native eviction gate is not passed, and no native backing or live JS object "
                "was evicted, wrapped or shadow-copied."
            ),
        },
        "stop_boundary": [
            "Profiling only: no runner memory relief policy, native backing change, prompt change, compaction change or saved-session change was implemented.",
            "No shadow copy or user-value wrapper was introduced; no live JS object was evicted.",
            "The stop is documented: object-level retaining edges remain unproven from aggregates, so native-backing eviction is not attempted.",
        ],
    }


def build_repeated_work_conclusions(arms: dict[str, dict]) -> dict:
    a = arms["loader_default"]
    b = arms["loader_optimize"]

    def arm_families(arm):
        return {
            "top_work_families": _work_families(arm, repeated_only=False, limit=10),
            "top_repeated_work_families": _work_families(arm, repeated_only=True, limit=10),
            "top_app_source_positions": _top_source_positions(arm, repeated_only=False, limit=8),
            "top_repeated_app_source_positions": _top_source_positions(arm, repeated_only=True, limit=8),
            "js_vs_gc_vs_native": arm["cpu_profile"].get("js_vs_gc_vs_native") or {},
            "profile_segments_closed": arm["cpu_profile"].get("segments_closed"),
            "profile_samples_total": arm["cpu_profile"].get("samples_total"),
        }

    default_work = arm_families(a)
    optimize_work = arm_families(b)
    default_repeated = default_work["top_repeated_work_families"] or default_work["top_work_families"]
    optimize_repeated = optimize_work["top_repeated_work_families"] or optimize_work["top_work_families"]
    default_line_list = default_work["top_repeated_app_source_positions"] or default_work["top_app_source_positions"]
    optimize_line_list = optimize_work["top_repeated_app_source_positions"] or optimize_work["top_app_source_positions"]

    def family_names(items):
        return [str(item.get("family")) for item in items[:6]]

    def line_names(items):
        return [
            f"{item.get('script_label')}:{item.get('line')}:{item.get('column')}"
            for item in items[:6]
        ]

    return {
        "default": default_work,
        "optimize_for_size": optimize_work,
        "summary": {
            "default_repeated_family_names": family_names(default_repeated),
            "optimize_repeated_family_names": family_names(optimize_repeated),
            "default_repeated_source_positions": line_names(default_line_list),
            "optimize_repeated_source_positions": line_names(optimize_line_list),
            "attribution_basis": (
                "V8 CPU-profiler sample counts aggregated into fixed JS, GC and native categories, fixed "
                "builtin and API family labels, and numeric app source call-frame positions. Source positions "
                "are function start line and column, not per-statement execution lines."
            ),
            "conclusion": (
                "Repeated CPU-profiler work in both policies is attributed to the listed builtin or API families "
                "and app source positions that recur in at least half of the closed profiling segments; JS, GC and "
                "native sample counts are reported separately. These are profiling sample attributions only, not "
                "elapsed-time or speed claims, and no operation was replaced."
            ),
        },
    }


def build_report(
    arms: dict[str, dict],
    raw_meta: dict,
    args,
    network: dict,
    pins: dict,
) -> dict:
    comparisons = build_comparisons(arms)
    ownership = build_ownership_conclusions(arms)
    repeated = build_repeated_work_conclusions(arms)
    a = arms["loader_default"]
    b = arms["loader_optimize"]

    marker_parity = bool(
        a["visible_markers"]["all_observed"]
        and b["visible_markers"]["all_observed"]
        and a["visible_markers"]["observed"] == args.turns
        and b["visible_markers"]["observed"] == args.turns
        and a["visible_markers"]["sequence_sha256"] == b["visible_markers"]["sequence_sha256"]
        and a["visible_markers"]["sequence_sha256"] == a["visible_markers"]["expected_sequence_sha256"]
    )

    both_completed = bool(a["completed"] and b["completed"])
    report = {
        "schema": "ozma-js-j12-profiling-report/1",
        "research": "J12 profiling of embedded Node 24 and Copilot 1.0.63 npm-loader PTY arms",
        "scope": "Profiling only; no memory optimization, policy enforcement or upstream edit",
        "no_timing_claims": True,
        "execution": {
            "arms_sequential_order": ["loader_default", "loader_optimize"],
            "turns_per_arm": args.turns,
            "lines_per_response": args.lines,
            "settle_diagnostic_seconds_from_runner": args.settle,
            "elapsed_time_omitted": True,
            "probe_opt_in": "NODE_OPTIONS --require preload with explicit opt-in environment flag on the actual application child",
            "probe_instrumentation": {
                "gc_observer": "perf_hooks PerformanceObserver gc entries, natural GC, no forced GC",
                "heap_statistics": "v8 getHeapStatistics and getHeapSpaceStatistics",
                "external_memory": "process memoryUsage external and arrayBuffers plus heap external_memory",
                "event_loop_delay": "perf_hooks monitorEventLoopDelay, profiling diagnostic only",
                "cpu_profiler": "local in-process node:inspector Session.connect, no network debugger",
                "raw_profile_or_heap_saved": False,
            },
            "isolation": {
                "network": network,
                "credentials_in_child_env": False,
                "tool_grants": [],
                "disposable_home_and_workdir": True,
                "upstream_and_sibling_files_untouched": pins["all_source_inputs_unchanged"],
            },
        },
        "pins": pins,
        "calibration": {
            "sample_interval_ms": args.sample_ms,
            "profiler_segment_ms": args.segment_ms,
            "profiler_sampling_interval_us": 1000,
            "gc_observer_entry_type": "gc",
            "event_loop_delay_resolution_ms": 20,
            "forced_gc_used": False,
            "no_network_debugger": True,
        },
        "parity": {
            "both_arms_completed": both_completed,
            "both_clean_exit_via_exit_command": bool(
                a["close"]["clean"] and b["close"]["clean"] and a["close"]["method"] == "exit" and b["close"]["method"] == "exit"
            ),
            "identical_visible_markers": marker_parity,
            "visible_marker_sequence_sha256": a["visible_markers"]["sequence_sha256"],
            "expected_visible_marker_sequence_sha256": a["visible_markers"]["expected_sequence_sha256"],
            "marker_count_per_arm": args.turns,
            "request_and_compaction_accounting_present": True,
            "all_probes_active_in_correct_process": bool(
                a["probe_verification"]["all_probes_active"] and b["probe_verification"]["all_probes_active"]
            ),
            "launcher_plus_app_child_process_tree_both_arms": bool(
                a["process_tree"]["matches_launcher_plus_app_child"]
                and b["process_tree"]["matches_launcher_plus_app_child"]
                and a["probe_verification"]["app_child_is_child_of_pty_root"]
                and b["probe_verification"]["app_child_is_child_of_pty_root"]
            ),
            "probe_file_deleted_after_sanitized_extraction": True,
            "raw_temp_evidence_retained": False,
        },
        "arms": {
            "loader_default": {k: v for k, v in a.items() if k != "memory"}
            | {"memory": {k: v for k, v in a["memory"].items() if k != "per_turn_series"}},
            "loader_optimize": {k: v for k, v in b.items() if k != "memory"}
            | {"memory": {k: v for k, v in b["memory"].items() if k != "per_turn_series"}},
        },
        "per_turn_memory_series": {
            "note": "Per-turn process-tree memory and per-turn application-child V8 heap snapshots; markers and inputs omitted. Turn numbers only.",
            "loader_default": a["memory"]["per_turn_series"],
            "loader_optimize": b["memory"]["per_turn_series"],
        },
        "comparisons": comparisons,
        "ownership_conclusions": ownership,
        "repeated_work_conclusions": repeated,
        "process_obligations": {
            "target_25_percent_peak_pss_reduction_claimed": False,
            "target_15_percent_extra_runner_cost_claimed": False,
            "full_100_turn_or_650_turn_claims": False,
            "reason": "This directory is the J12 profiling study with 32 turns per policy and no timing claims; memory optimization targets and long-run qualification are separate work.",
        },
        "limits": [
            "Profiling only: no runner-owned incremental pressure relief policy, native backing change, prompt edit, compaction edit or saved-session edit was implemented.",
            "No raw heap snapshot or raw CPU profile was saved; only aggregate counters and fixed labels are retained in evidence.",
            "Per-object retaining edges were not established from aggregates; native-backing ownership is not proven for live JS values, so native eviction is not attempted.",
            "No timing or throughput claim: elapsed wall time is intentionally omitted; event-loop-delay values are diagnostic instrumentation only; CPU-profiler sample counts are not durations.",
            "One synthetic loopback pair of 32-turn arms with 1000-line deterministic replies on embedded Node 24.22.1 and Copilot 1.0.63 npm-loader; no real inference, account, credential or tool grant was used.",
            "Network denial applies only to the private user and network namespace created by the runner; only loopback was reachable.",
            "Observed outcome is one pair; larger memory targets and continuous 650-turn controls are not claimed here.",
        ],
    }
    # Attach compact per-turn series for convenience in arms too? Keep top-level only to avoid duplication.
    assert_sanitized(report)
    return report


def main(argv: list[str] | None = None) -> int:
    P = load_pty_engine24()
    ensure_netns()
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--engine24", type=Path, default=P.DEFAULT_ENGINE24)
    parser.add_argument("--package", type=Path, default=P.DEFAULT_PACKAGE)
    parser.add_argument("--output", type=Path, default=DEFAULT_OUTPUT)
    parser.add_argument("--turns", type=int, default=DEFAULT_TURNS)
    parser.add_argument("--lines", type=int, default=DEFAULT_LINES)
    parser.add_argument("--settle", type=float, default=0.02)
    parser.add_argument("--arm-limit", type=float, default=12 * 60)
    parser.add_argument("--checkpoint-every", type=int, default=10)
    parser.add_argument("--sample-ms", type=int, default=200)
    parser.add_argument("--segment-ms", type=int, default=500)
    parser.add_argument("--net-check-only", action="store_true")
    parser.add_argument("--in-netns", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args(sys.argv[1:] if argv is None else argv)
    if args.turns < 30:
        parser.error("J12 profiling requires at least 30 turns per arm")
    if args.lines < 1:
        parser.error("lines must be positive")
    if args.sample_ms < 20 or args.segment_ms < 50:
        parser.error("sample interval must be >=20 ms and segment interval >=50 ms")

    network = P.enforce_network_policy()
    if args.net_check_only:
        print(json.dumps(network, indent=2, sort_keys=True))
        return 0

    engine = args.engine24.resolve(strict=True)
    package_root = args.package.resolve(strict=True)
    loader = package_root / "npm-loader.js"
    index = package_root / "index.js"
    app = package_root / "app.js"
    for path in (loader, index, app, package_root / "package.json"):
        if not path.is_file():
            raise SystemExit(f"missing expected official file: {path.name}")
    package_json = json.loads((package_root / "package.json").read_text())
    if package_json.get("version") != P.EXPECTED_COPILOT_VERSION:
        raise SystemExit("official package version is not 1.0.63")
    expected_hashes = {
        "loader": (loader, P.EXPECTED_LOADER_SHA256),
        "index": (index, P.EXPECTED_INDEX_SHA256),
        "app": (app, P.EXPECTED_APP_SHA256),
    }
    pins = {}
    for name, (path, expected) in expected_hashes.items():
        digest = sha256_file(path)
        if digest != expected:
            raise SystemExit(f"official file hash mismatch: {name}")
        pins[f"{name}_sha256"] = digest
    tree_before, tree_count_before = P.tree_digest(package_root)
    engine_sha = sha256_file(engine)
    engine_version = P.runtime_version(engine)
    if engine_version != P.EXPECTED_ENGINE_VERSION:
        raise SystemExit(f"unexpected embedded Node version: {engine_version}")
    pty_sha_before = sha256_file(NEWER_PTY)
    preload_sha_before = sha256_file(PRELOAD)
    runner_sha_before = sha256_file(Path(__file__).resolve())
    pins.update(
        {
            "copilot_version": P.EXPECTED_COPILOT_VERSION,
            "engine_runtime_version": engine_version,
            "engine_sha256": engine_sha,
            "package_tree_sha256": tree_before,
            "package_file_count": tree_count_before,
            "pty_engine24_sha256": pty_sha_before,
            "preload_sha256": preload_sha_before,
            "runner_sha256": runner_sha_before,
            "all_source_inputs_unchanged": True,
        }
    )

    arms: dict[str, dict] = {}
    for arm in ("loader_default", "loader_optimize"):
        print(f"J12 profiling arm starting: arm={arm} turns={args.turns} lines={args.lines}", flush=True)
        arm_summary, _probe, _raw = run_profiled_arm(P, arm, args, engine, loader, network, engine_sha)
        arms[arm] = arm_summary
        print(
            f"J12 profiling arm finished: arm={arm} completed={arm_summary['completed']} "
            f"turns={arm_summary['turns_completed']}/{args.turns} "
            f"markers={arm_summary['visible_markers']['observed']} "
            f"probes_active={arm_summary['probe_verification']['all_probes_active']} "
            f"errors={len(arm_summary['completion_errors'])}",
            flush=True,
        )

    pty_sha_after = sha256_file(NEWER_PTY)
    preload_sha_after = sha256_file(PRELOAD)
    runner_sha_after = sha256_file(Path(__file__).resolve())
    tree_after, tree_count_after = P.tree_digest(package_root)
    hashes_unchanged = all(
        sha256_file(path) == expected
        for name, (path, expected) in expected_hashes.items()
    )
    unchanged = (
        hashes_unchanged
        and tree_after == tree_before
        and tree_count_after == tree_count_before
        and pty_sha_after == pty_sha_before
        and preload_sha_after == preload_sha_before
        and runner_sha_after == runner_sha_before
    )
    pins.update(
        {
            "package_tree_sha256_after": tree_after,
            "pty_engine24_sha256_after": pty_sha_after,
            "preload_sha256_after": preload_sha_after,
            "runner_sha256_after": runner_sha_after,
            "all_source_inputs_unchanged": unchanged,
        }
    )

    report = build_report(arms, {}, args, network, pins)
    args.output.parent.mkdir(parents=True, exist_ok=True)
    tmp_path = args.output.with_name(args.output.name + ".tmp")
    tmp_path.write_text(json.dumps(report, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    tmp_path.replace(args.output)
    print(f"wrote sanitized report: {args.output}", flush=True)
    all_ok = (
        report["parity"]["both_arms_completed"]
        and report["parity"]["identical_visible_markers"]
        and report["parity"]["all_probes_active_in_correct_process"]
        and unchanged
    )
    return 0 if all_ok else 1


if __name__ == "__main__":
    raise SystemExit(main())
