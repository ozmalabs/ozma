#!/usr/bin/python3
"""Mock ozma-run used only by the qualification harness self-test.

This is intentionally a small contract simulator: it emits the documented
selection/stats stderr markers, maps the addon only when selected by setting
MOCK_ADDON for the mock host, and execs the configured mock host.
"""

import json
import os
import sys
from pathlib import Path


def parse_args(argv):
    host = None
    preload = None
    addon = None
    stats = False
    disable = False
    index = 0
    while index < len(argv):
        arg = argv[index]
        if arg == "--host":
            host = argv[index + 1]
            index += 2
        elif arg == "--preload":
            preload = argv[index + 1]
            index += 2
        elif arg == "--addon":
            addon = argv[index + 1]
            index += 2
        elif arg == "--stats":
            stats = True
            index += 1
        elif arg == "--disable":
            disable = True
            index += 1
        else:
            break
    return host, preload, addon, stats, disable, argv[index:]


def main():
    host, preload, addon, stats, disable, rest = parse_args(sys.argv[1:])
    if not host or not preload or not addon or not rest:
        sys.stderr.write("mock runner: incomplete arguments\n")
        return 2

    entry = rest[0]
    parts = Path(entry).resolve().parts
    eligible = len(parts) >= 3 and parts[-3:] == (
        "@github",
        "copilot",
        "index.js",
    )
    addon_ok = Path(addon).is_file()

    if disable:
        selected = False
        reason = "disabled"
    elif not addon_ok:
        selected = False
        reason = "addon missing"
    elif not eligible:
        selected = False
        reason = "entry not eligible"
    else:
        selected = True
        reason = "posix-path-v1"

    sys.stderr.write(
        "OZMA_JS_SELECTION "
        + json.dumps({"selected": selected, "reason": reason})
        + "\n"
    )
    sys.stderr.flush()
    if selected and stats:
        stats_payload = {
            "native_calls": 4,
            "fallback_calls": 2,
            "peak_scratch_bytes": 8192,
        }
        if os.environ.get("OZMA_JS_ATTRIBUTION") == "1":
            stats_payload.update(
                {
                    "direct_entry_calls": 3,
                    "direct_dirname_calls": 2,
                    "direct_basename_calls": 1,
                }
            )
        sys.stderr.write(
            "OZMA_JS_STATS " + json.dumps(stats_payload) + "\n"
        )
        sys.stderr.flush()

    env = os.environ.copy()
    if selected:
        env["MOCK_ADDON"] = str(Path(addon).resolve())
    else:
        env.pop("MOCK_ADDON", None)
    host = str(Path(host).resolve())
    os.execve(host, [host, *rest], env)
    return 127


if __name__ == "__main__":
    sys.exit(main())
