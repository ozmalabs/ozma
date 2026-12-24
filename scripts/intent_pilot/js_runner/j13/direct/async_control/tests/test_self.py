#!/usr/bin/env python3
"""Small self-test for async_control scenarios (does not rerun the 650-turn diagnostic)."""

from __future__ import annotations

import json
import os
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
CONTROL = HERE.parent
DEFAULT_ENGINE = Path("/tmp/opencode/ozma-engine24/cargo-target/release/ozma-js")
OUT = CONTROL / "results" / "self_test.json"


def main() -> int:
    sys.dont_write_bytecode = True
    engine = Path(os.environ.get("OZMA_J13_ENGINE", str(DEFAULT_ENGINE))).resolve()
    results = {
        "suite": "async_control_self_test",
        "ok": False,
        "cases": 0,
        "checks": 0,
        "turns": 12,
        "lines": 100,
        "bounded_turns": 8,
        "error": None,
    }
    tmp_root = Path(tempfile.mkdtemp(prefix="ozma-j13-async-selftest-", dir="/tmp/opencode"))
    os.chmod(tmp_root, 0o700)
    exit_code = 0
    try:
        for measurement in ("timing", "memory"):
            for yield_mode in ("sync", "immediate"):
                for impl in ("native", "js_buffer"):
                    out_path = tmp_root / f"{impl}-{yield_mode}-{measurement}.json"
                    completed = subprocess.run(
                        [
                            str(engine),
                            "--expose-gc",
                            str(CONTROL / "scenario.cjs"),
                            "--impl",
                            impl,
                            "--yield-mode",
                            yield_mode,
                            "--measurement",
                            measurement,
                            "--turns",
                            "12",
                            "--lines",
                            "100",
                            "--viewport-units",
                            "256",
                            "--bounded-turns",
                            "8",
                            "--out",
                            str(out_path),
                        ],
                        cwd=str(CONTROL),
                        stdout=subprocess.PIPE,
                        stderr=subprocess.PIPE,
                        text=True,
                        timeout=60,
                        check=False,
                    )
                    if completed.returncode != 0 or not out_path.is_file():
                        raise RuntimeError(
                            f"small scenario failed for {impl}/{yield_mode}/{measurement}: "
                            f"{completed.stderr.strip()}"
                        )
                    raw = out_path.read_text()
                    if "/tmp/" in raw or "/applications/" in raw:
                        raise RuntimeError("self-test result leaked a path")
                    data = json.loads(raw)
                    label = f"{impl}/{yield_mode}/{measurement}"
                    results["cases"] += 1

                    def check(cond: bool, name: str) -> None:
                        results["checks"] += 1
                        if not cond:
                            raise RuntimeError(f"{label}: {name}")

                    check(data.get("ok") is True, "ok")
                    check(data.get("content_ok") is True, "content_ok")
                    check(data.get("turns") == 12, "turns")
                    check(data.get("lines") == 100, "lines")
                    check(data.get("bounded_turns") == 8, "bounded 8 only")
                    check(data.get("ring_window") == 8, "ring window")
                    check(data.get("forced_gc_during_turns") is False, "no forced GC in turns")
                    check(data.get("capacity_errors_during_turns") == 0, "no capacity errors")
                    check(data.get("distinct_turn_markers") == 12, "distinct markers")
                    check(data.get("yield_per_turn") == (1 if yield_mode == "immediate" else 0), "yield per turn field")
                    check(data.get("yield_awaits") == (12 if yield_mode == "immediate" else 0), "yield await count")
                    check(data.get("memory_sampling_in_loop") is (measurement == "memory"), "sampling flag")
                    if measurement == "timing":
                        check(data.get("samples") == 0, "timing samples zero")
                        check(data.get("baseline") is None and data.get("peak") is None, "timing no memory sample")
                        check(data.get("timing_scope").startswith("timing-only"), "timing scope")
                        if impl == "native":
                            ns = data.get("native_stats") or {}
                            check(ns.get("stats_sampled_each_turn") is False, "timing native stats not per turn")
                            check(ns.get("final_live_bytes") == 0 and ns.get("final_live_strings") == 0, "timing final live zero")
                            check(ns.get("released_after_cleanup") == 12, "timing cleanup released")
                        else:
                            check(data.get("native_stats") is None, "js_buffer no native stats")
                    else:
                        check(data.get("samples") >= 12, "memory sampled each turn")
                        check(data.get("peak") is not None, "memory peak present")
                        check(data.get("timing_scope").startswith("memory run"), "memory timing scope")
                        if impl == "native":
                            ns = data.get("native_stats") or {}
                            fin = data.get("finalization") or {}
                            check(ns.get("stats_sampled_each_turn") is True, "memory native stats per turn")
                            check(ns.get("live_bytes_peak", 0) > 0, "memory native live peak")
                            check(ns.get("final_live_bytes") == 0 and ns.get("final_live_strings") == 0, "memory final live zero")
                            check("during_turns_count" in fin and "after_turns_count" in fin, "memory finalization fields")
                            check(fin.get("during_turns_count") == ns.get("released_during_turns"), "during count")
                            check(fin.get("after_turns_count") == ns.get("released_after_turns_cleanup"), "after count")
                        else:
                            check(data.get("native_stats") is None and data.get("finalization") is None, "js_buffer null stats")
        results["ok"] = True
        print(f"self_test ok: {results['cases']} small cases, {results['checks']} checks")
    except Exception as error:  # noqa: BLE001
        exit_code = 1
        results["error"] = {
            "name": type(error).__name__,
            "message": str(error).replace(str(CONTROL), "<async-control>").replace("/tmp/opencode", "<private-tmp>"),
        }
        print(f"self_test FAILED: {error}", file=sys.stderr)
    finally:
        try:
            for path in tmp_root.glob("*"):
                path.unlink()
            tmp_root.rmdir()
        except OSError:
            pass
    OUT.parent.mkdir(parents=True, exist_ok=True)
    temporary = OUT.with_name(f"{OUT.name}.tmp-{os.getpid()}")
    temporary.write_text(json.dumps(results, indent=2) + "\n")
    os.chmod(temporary, 0o600)
    temporary.replace(OUT)
    return exit_code


if __name__ == "__main__":
    raise SystemExit(main())
