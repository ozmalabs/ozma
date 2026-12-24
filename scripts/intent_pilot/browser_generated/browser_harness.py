#!/usr/bin/env python3
"""Run the browser DOM/callback trace scenarios in Firefox and Chromium.

This file performs only I/O and test orchestration:
- loads authored page/kernel scripts into an offline Playwright page,
- forwards delegated native calls to the compiled Rust executable,
- injects binding failures for the fallback scenario,
- returns the recorded traces as JSON on stdout.

All computation happens in either the browser JavaScript kernel or the Rust
executable. Python never evaluates the arithmetic itself.
"""
from __future__ import annotations

import argparse
import json
import subprocess
import sys
from pathlib import Path

from playwright.sync_api import sync_playwright

PAGE_HTML = """<!doctype html>
<meta charset="utf-8">
<title>browser generated window bounds pilot</title>
<main id="app">
  <h1>List window remaining bound</h1>
  <output id="window-output" data-value=""></output>
  <ol id="callback-log"></ol>
</main>
"""


def run_native(runner: Path, args: list[int]) -> int:
    """Single-request stdio pipe to the rustc-compiled native runner."""
    if len(args) != 3:
        raise ValueError("native request expects three integers")
    proc = subprocess.run(
        [str(runner)],
        input=f"{args[0]} {args[1]} {args[2]}\n",
        text=True,
        capture_output=True,
        timeout=30,
        check=False,
    )
    if proc.returncode != 0:
        raise RuntimeError(
            f"native runner exited {proc.returncode}: {proc.stderr.strip()}"
        )
    line = proc.stdout.strip()
    if line == "overflow":
        raise RuntimeError("native runner reported safe-integer overflow")
    try:
        return int(line)
    except ValueError as error:
        raise RuntimeError(f"native runner returned non-integer `{line}`") from error


def open_page(browser, window_js: str, host_js: str, runner: Path | None,
              fail_indices: set[int]):
    context = browser.new_context(service_workers="block")
    page = context.new_page()
    page.route("**/*", lambda route: route.abort())
    page.set_content(PAGE_HTML)

    if runner is not None:
        def handler(payload):
            if not isinstance(payload, dict):
                raise TypeError("native request must be an object")
            if payload.get("operation") != "windowRemaining":
                raise ValueError("unexpected native operation")
            op_index = payload.get("opIndex")
            if op_index in fail_indices:
                raise RuntimeError(f"injected binding failure at operation {op_index}")
            args = payload.get("args")
            if not isinstance(args, list) or len(args) != 3:
                raise ValueError("native request args must have three integers")
            if not all(isinstance(value, int) and not isinstance(value, bool)
                       for value in args):
                raise ValueError("native request args must be integers")
            return run_native(runner, args)

        page.expose_function("ozmaNativeCompute", handler)

    page.add_script_tag(content=window_js)
    page.add_script_tag(content=host_js)
    return context, page


def run_scenario(browser, window_js: str, host_js: str, inputs: list[list[int]],
                 runner: Path | None, enabled: bool,
                 fail_indices: set[int] | None = None) -> dict:
    context, page = open_page(
        browser, window_js, host_js, runner, fail_indices or set()
    )
    try:
        page.evaluate(
            "(enabled) => window.__browserPilot.configure({delegateEnabled: enabled})",
            enabled,
        )
        result = page.evaluate(
            """(ops) => window.__browserPilot.runOperations(
                ops.map(([offset, count, total]) => ({offset, count, total}))
            )""",
            inputs,
        )
        return {
            "trace": {
                "callbacks": result["callbacks"],
                "dom": result["dom"],
            },
            "diagnostics": result["diagnostics"],
        }
    finally:
        context.close()


def run_engine(playwright, engine_name: str, window_js: str, host_js: str,
               inputs: list[list[int]], runner: Path, changed_runner: Path,
               fail_indices: list[int]) -> dict:
    browser_type = getattr(playwright, engine_name)
    browser = browser_type.launch()
    try:
        base = {
            "runner": None,
            "enabled": False,
        }
        specs = {
            "baseline": dict(base),
            "delegated": {"runner": runner, "enabled": True},
            "disabled": {"runner": runner, "enabled": False},
            "failure_fallback": {
                "runner": runner,
                "enabled": True,
                "fail_indices": set(fail_indices),
            },
            "changed_operation": {
                "runner": changed_runner,
                "enabled": True,
            },
        }
        scenarios = {}
        for name, spec in specs.items():
            scenarios[name] = run_scenario(
                browser,
                window_js,
                host_js,
                inputs,
                spec["runner"],
                spec["enabled"],
                spec.get("fail_indices"),
            )
        return {
            "engine": f"{engine_name} {browser.version}",
            "scenarios": scenarios,
        }
    finally:
        browser.close()


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--runner", required=True, type=Path)
    parser.add_argument("--changed-runner", required=True, type=Path)
    parser.add_argument("--window-js", required=True, type=Path)
    parser.add_argument("--host-js", required=True, type=Path)
    parser.add_argument("--inputs", required=True, type=Path)
    parser.add_argument("--fail-indices", default="2,5,8,11")
    args = parser.parse_args()

    window_js = args.window_js.read_text(encoding="utf-8")
    host_js = args.host_js.read_text(encoding="utf-8")
    inputs = json.loads(args.inputs.read_text(encoding="utf-8"))
    fail_indices = [int(part) for part in args.fail_indices.split(",") if part.strip()]

    output = {"inputs": inputs, "fail_indices": fail_indices, "engines": {}}
    with sync_playwright() as playwright:
        for engine_name in ("firefox", "chromium"):
            output["engines"][engine_name] = run_engine(
                playwright,
                engine_name,
                window_js,
                host_js,
                inputs,
                args.runner,
                args.changed_runner,
                fail_indices,
            )
    print(json.dumps(output, sort_keys=True))
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except Exception as error:
        print(f"browser harness failed: {error}", file=sys.stderr)
        raise
