#!/usr/bin/env python3
"""Smoke controls for the 1.0.63 conversational profile selector.

Uses the existing sibling host, preload and dispatch addon read-only:
  ../../host/target/release/ozma-js
  ../../dispatch/preload.cjs
  ../../dispatch/target/release/libozma_dispatch.so

Runs only the pinned official direct index.js (embedded Node 22 host) and
alternate npm-loader.js (embedded Node 24 host) with --version/--help in
private disposable homes/work directories, offline environment, closed
loopback proxies and no credentials/accounts/provider calls.  Verifies byte
parity against the baseline compatibility host, selected positive dispatch
statistics, disabled fallback, no-external-binary execve evidence and
unchanged pinned payload hashes.
"""

from __future__ import annotations

import hashlib
import json
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent.parent
JS_RUNNER = HERE.parent.parent
HOST = (JS_RUNNER / "host/target/release/ozma-js").resolve(strict=True)
ENGINE24_HOST = Path("/tmp/opencode/ozma-engine24/cargo-target/release/ozma-js").resolve()
PRELOAD = JS_RUNNER / "dispatch/preload.cjs"
ADDON = JS_RUNNER / "dispatch/target/release/libozma_dispatch.so"
SELECTOR = HERE / "target/release/ozma-chat-run"
PACKAGE_DIR = Path("/tmp/opencode/ozma-js-newer/node_modules/@github/copilot")
ENTRY = PACKAGE_DIR / "index.js"
LOADER = PACKAGE_DIR / "npm-loader.js"
PAYLOAD = {
    "index.js": PACKAGE_DIR / "index.js",
    "app.js": PACKAGE_DIR / "app.js",
    "npm-loader.js": PACKAGE_DIR / "npm-loader.js",
    "package.json": PACKAGE_DIR / "package.json",
    "prebuilds/linux-x64/runtime.node": (
        PACKAGE_DIR / "prebuilds/linux-x64/runtime.node"
    ),
}
SELECTION_PREFIX = b"OZMA_JS_SELECTION "
STATS_PREFIX = b"OZMA_JS_STATS "


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def payload_hashes() -> dict[str, str]:
    return {name: sha256_file(path) for name, path in PAYLOAD.items()}


def base_env(home: Path) -> dict[str, str]:
    return {
        "HOME": str(home),
        "TMPDIR": str(home),
        "XDG_CONFIG_HOME": str(home / ".config"),
        "XDG_CACHE_HOME": str(home / ".cache"),
        "XDG_DATA_HOME": str(home / ".local/share"),
        "XDG_STATE_HOME": str(home / ".local/state"),
        "PATH": "/usr/bin:/bin",
        "LANG": "C.UTF-8",
        "TERM": "xterm-256color",
        "COPILOT_OFFLINE": "true",
        "COPILOT_AUTO_UPDATE": "false",
        "HTTP_PROXY": "http://127.0.0.1:1",
        "HTTPS_PROXY": "http://127.0.0.1:1",
        "ALL_PROXY": "http://127.0.0.1:1",
        "NO_PROXY": "",
    }


def run(cmd: list[str], env: dict[str, str], cwd: Path) -> subprocess.CompletedProcess[bytes]:
    return subprocess.run(
        cmd,
        env=env,
        cwd=str(cwd),
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        timeout=90,
        check=False,
    )


def split_prefixed(stderr: bytes, prefix: bytes) -> tuple[list[bytes], bytes]:
    matched: list[bytes] = []
    remaining: list[bytes] = []
    for line in stderr.splitlines(keepends=True):
        if line.startswith(prefix):
            matched.append(line[len(prefix) :].rstrip(b"\r\n"))
        else:
            remaining.append(line)
    return matched, b"".join(remaining)


def parse_selection(stderr: bytes) -> dict:
    lines, _ = split_prefixed(stderr, SELECTION_PREFIX)
    if len(lines) != 1:
        raise AssertionError(f"expected one selection line, saw {len(lines)}: {stderr!r}")
    return json.loads(lines[0].decode("utf-8"))


def parse_stats(stderr: bytes) -> list[dict]:
    lines, _ = split_prefixed(stderr, STATS_PREFIX)
    return [json.loads(line.decode("utf-8")) for line in lines]


def remove_selector_and_stats(stderr: bytes) -> bytes:
    _, remaining = split_prefixed(stderr, SELECTION_PREFIX)
    _, final = split_prefixed(remaining, STATS_PREFIX)
    return final


def selector_cmd(
    *flags: str,
    host: Path = HOST,
    entry: Path = ENTRY,
    app_args: tuple[str, ...] = (),
) -> list[str]:
    return [
        str(SELECTOR),
        "--host",
        str(host),
        "--preload",
        str(PRELOAD),
        "--addon",
        str(ADDON),
        *flags,
        str(entry),
        *app_args,
    ]


def main() -> int:
    for required in (
        HOST,
        ENGINE24_HOST,
        PRELOAD,
        ADDON,
        SELECTOR,
        *PAYLOAD.values(),
    ):
        if not required.is_file():
            raise SystemExit(f"smoke prerequisite missing: {required}")
    if (PACKAGE_DIR.parent / "copilot-linux-x64").exists():
        raise SystemExit("smoke prerequisite package tree unexpectedly has optional native package")

    before = payload_hashes()
    temp_base = Path("/tmp/opencode") if Path("/tmp/opencode").is_dir() else None
    summary: dict[str, object] = {"workloads": {}}

    with tempfile.TemporaryDirectory(
        prefix="ozma-chat-profile-smoke-", dir=str(temp_base) if temp_base else None
    ) as raw:
        root = Path(raw)

        def attempt(tag: str, cmd: list[str], extra_env: dict[str, str] | None = None):
            case = root / tag
            home = case / "home"
            work = case / "work"
            for sub in (home / ".config", home / ".cache", home / ".local/share", home / ".local/state"):
                sub.mkdir(parents=True, exist_ok=True)
            work.mkdir(parents=True, exist_ok=True)
            env = base_env(home)
            if extra_env:
                env.update(extra_env)
            result = run(cmd, env, work)
            leftovers = sorted(p.name for p in work.iterdir())
            return result, leftovers, case

        for workload in ("--version", "--help"):
            baseline, leftovers, _ = attempt(
                f"baseline-{workload.lstrip('-')}",
                [str(HOST), str(ENTRY), workload],
            )
            assert baseline.returncode == 0, baseline.stderr
            assert baseline.stderr == b"", baseline.stderr
            assert leftovers == [], f"baseline wrote work files: {leftovers}"

            selected_plain, leftovers, _ = attempt(
                f"selected-{workload.lstrip('-')}",
                selector_cmd(app_args=(workload,)),
            )
            assert selected_plain.returncode == 0, selected_plain.stderr
            assert selected_plain.stdout == baseline.stdout
            assert selected_plain.stderr == baseline.stderr
            assert leftovers == [], f"selected run wrote work files: {leftovers}"

            selected_stats, leftovers, _ = attempt(
                f"selected-stats-{workload.lstrip('-')}",
                selector_cmd("--stats", app_args=(workload,)),
            )
            assert selected_stats.returncode == 0, selected_stats.stderr
            assert selected_stats.stdout == baseline.stdout
            selection = parse_selection(selected_stats.stderr)
            assert selection == {"selected": True, "reason": "selected"}, selection
            stats_records = parse_stats(selected_stats.stderr)
            assert stats_records, "expected stats output from selected dispatch"
            for record in stats_records:
                assert record["native_calls"] > 0, record
                assert record["fallback_calls"] >= 0, record
                assert 0 < record["peak_scratch_bytes"] <= 8194, record
                assert "direct_entry_calls" not in record
            assert (
                sum(int(record["native_calls"]) for record in stats_records) > 0
            )
            assert remove_selector_and_stats(selected_stats.stderr) == baseline.stderr
            assert leftovers == [], f"stats run wrote work files: {leftovers}"

            attributed, leftovers, _ = attempt(
                f"attributed-{workload.lstrip('-')}",
                selector_cmd("--stats", app_args=(workload,)),
                {"OZMA_JS_ATTRIBUTION": "1"},
            )
            assert attributed.returncode == 0, attributed.stderr
            assert attributed.stdout == baseline.stdout
            assert parse_selection(attributed.stderr) == {
                "selected": True,
                "reason": "selected",
            }
            attr_records = parse_stats(attributed.stderr)
            assert attr_records, "expected attributed stats output"
            for record in attr_records:
                for key in (
                    "direct_entry_calls",
                    "direct_basename_calls",
                    "direct_dirname_calls",
                ):
                    assert key in record, (key, record)
                assert record["direct_entry_calls"] == (
                    record["direct_basename_calls"] + record["direct_dirname_calls"]
                )
            assert sum(int(r["direct_entry_calls"]) for r in attr_records) > 0
            assert sum(int(r["direct_basename_calls"]) for r in attr_records) > 0
            assert sum(int(r["direct_dirname_calls"]) for r in attr_records) > 0
            assert remove_selector_and_stats(attributed.stderr) == baseline.stderr
            assert leftovers == [], f"attributed run wrote work files: {leftovers}"

            disabled, leftovers, _ = attempt(
                f"disabled-{workload.lstrip('-')}",
                selector_cmd("--stats", "--disable", app_args=(workload,)),
            )
            assert disabled.returncode == 0, disabled.stderr
            assert disabled.stdout == baseline.stdout
            assert parse_selection(disabled.stderr) == {
                "selected": False,
                "reason": "disabled",
            }
            assert parse_stats(disabled.stderr) == []
            assert remove_selector_and_stats(disabled.stderr) == baseline.stderr
            assert leftovers == [], f"disabled run wrote work files: {leftovers}"

            summary["workloads"][workload] = {
                "baseline_stdout_bytes": len(baseline.stdout),
                "selected_stats_records": len(stats_records),
                "native_calls": sum(int(r["native_calls"]) for r in stats_records),
                "direct_entry_calls": sum(
                    int(r["direct_entry_calls"]) for r in attr_records
                ),
                "disabled_parity": True,
                "selected_parity": True,
            }

        # Alternate supported entry: verified npm-loader.js under embedded Node 24.
        summary["loader_workloads"] = {}
        for workload in ("--version", "--help"):
            baseline, leftovers, _ = attempt(
                f"loader-baseline-{workload.lstrip('-')}",
                [str(ENGINE24_HOST), str(LOADER), workload],
            )
            assert baseline.returncode == 0, baseline.stderr
            assert baseline.stderr == b"", baseline.stderr
            assert leftovers == [], f"loader baseline wrote work files: {leftovers}"

            selected_plain, leftovers, _ = attempt(
                f"loader-selected-{workload.lstrip('-')}",
                selector_cmd(host=ENGINE24_HOST, entry=LOADER, app_args=(workload,)),
            )
            assert selected_plain.returncode == 0, selected_plain.stderr
            assert selected_plain.stdout == baseline.stdout
            assert selected_plain.stderr == baseline.stderr
            assert leftovers == [], f"loader selected wrote work files: {leftovers}"

            selected_stats, leftovers, _ = attempt(
                f"loader-selected-stats-{workload.lstrip('-')}",
                selector_cmd(
                    "--stats", host=ENGINE24_HOST, entry=LOADER, app_args=(workload,)
                ),
            )
            assert selected_stats.returncode == 0, selected_stats.stderr
            assert selected_stats.stdout == baseline.stdout
            assert parse_selection(selected_stats.stderr) == {
                "selected": True,
                "reason": "selected",
            }
            stats_records = parse_stats(selected_stats.stderr)
            # The loader process keeps the preload; its process.execPath app child
            # re-invokes index.js with OZMA_JS_ENTRY still pointing at npm-loader.js,
            # so the existing canonical-entry gate drops preload in that child.
            assert len(stats_records) == 1, stats_records
            record = stats_records[0]
            assert record["native_calls"] > 0, record
            assert record["fallback_calls"] == 0, record
            assert 0 < record["peak_scratch_bytes"] <= 8194, record
            assert "direct_entry_calls" not in record
            assert remove_selector_and_stats(selected_stats.stderr) == baseline.stderr
            assert leftovers == [], f"loader stats wrote work files: {leftovers}"

            attributed, leftovers, _ = attempt(
                f"loader-attributed-{workload.lstrip('-')}",
                selector_cmd(
                    "--stats", host=ENGINE24_HOST, entry=LOADER, app_args=(workload,)
                ),
                {"OZMA_JS_ATTRIBUTION": "1"},
            )
            assert attributed.returncode == 0, attributed.stderr
            assert attributed.stdout == baseline.stdout
            assert parse_selection(attributed.stderr) == {
                "selected": True,
                "reason": "selected",
            }
            attr_records = parse_stats(attributed.stderr)
            assert len(attr_records) == 1, attr_records
            attr = attr_records[0]
            for key in (
                "direct_entry_calls",
                "direct_basename_calls",
                "direct_dirname_calls",
            ):
                assert key in attr, (key, attr)
            assert attr["direct_entry_calls"] == (
                attr["direct_basename_calls"] + attr["direct_dirname_calls"]
            )
            assert remove_selector_and_stats(attributed.stderr) == baseline.stderr
            assert leftovers == [], f"loader attributed wrote work files: {leftovers}"

            disabled, leftovers, _ = attempt(
                f"loader-disabled-{workload.lstrip('-')}",
                selector_cmd(
                    "--stats",
                    "--disable",
                    host=ENGINE24_HOST,
                    entry=LOADER,
                    app_args=(workload,),
                ),
            )
            assert disabled.returncode == 0, disabled.stderr
            assert disabled.stdout == baseline.stdout
            assert parse_selection(disabled.stderr) == {
                "selected": False,
                "reason": "disabled",
            }
            assert parse_stats(disabled.stderr) == []
            assert remove_selector_and_stats(disabled.stderr) == baseline.stderr
            assert leftovers == [], f"loader disabled wrote work files: {leftovers}"

            summary["loader_workloads"][workload] = {
                "baseline_stdout_bytes": len(baseline.stdout),
                "selected_stats_records": len(stats_records),
                "native_calls": int(record["native_calls"]),
                "fallback_calls": int(record["fallback_calls"]),
                "peak_scratch_bytes": int(record["peak_scratch_bytes"]),
                "direct_entry_calls": int(attr["direct_entry_calls"]),
                "disabled_parity": True,
                "selected_parity": True,
            }

        # Prove loader execution re-invokes only the embedded host binary via
        # process.execPath and never an external Copilot/native/node executable.
        strace = shutil.which("strace")
        assert strace is not None, "strace is required for no-external-binary proof"
        trace_log = root / "loader-execve.strace"
        traced, leftovers, _ = attempt(
            "loader-execve",
            [
                strace,
                "-f",
                "-e",
                "trace=execve",
                "-o",
                str(trace_log),
                *selector_cmd(
                    "--stats", host=ENGINE24_HOST, entry=LOADER, app_args=("--version",)
                ),
            ],
        )
        assert traced.returncode == 0, traced.stderr
        assert leftovers == []
        exec_paths = [
            match.group(1)
            for match in re.finditer(
                r'execve\("([^"]+)"',
                trace_log.read_text(encoding="utf-8", errors="replace"),
            )
        ]
        canonical_host = str(ENGINE24_HOST)
        canonical_selector = str(SELECTOR.resolve())
        assert exec_paths, "strace recorded no execve"
        assert exec_paths[0] == canonical_selector, exec_paths
        host_execs = exec_paths[1:]
        assert len(host_execs) >= 2, exec_paths
        for path in exec_paths:
            assert path in {canonical_selector, canonical_host}, (path, canonical_selector, canonical_host)
            assert "copilot-linux-x64" not in path
            assert Path(path).name not in {"node", "bun", "copilot"}
        summary["loader_execve"] = {
            "count": len(exec_paths),
            "selector_execve": 1,
            "embedded_host_execve": len(host_execs),
            "all_embedded_host_after_selector": all(
                path == canonical_host for path in host_execs
            ),
            "external_binary_seen": False,
        }

    after = payload_hashes()
    assert before == after, "pinned payload changed during smoke runs"
    summary["payload_unchanged"] = True
    summary["payload_sha256"] = after
    print(json.dumps(summary, indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
