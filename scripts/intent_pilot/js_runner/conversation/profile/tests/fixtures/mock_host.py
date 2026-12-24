#!/usr/bin/env python3
"""Mock host fixture: records argv and OZMA_JS_* environment as JSON."""

import json
import os
import sys

OUT = os.environ.get("OZMA_MOCK_OUT")
if not OUT:
    sys.stderr.write("OZMA_MOCK_OUT is not set\n")
    raise SystemExit(9)

KEYS = [
    "OZMA_JS_ENTRY",
    "OZMA_JS_APP",
    "OZMA_JS_DISPATCH",
    "OZMA_JS_ADDON",
    "OZMA_JS_STATS",
    "OZMA_JS_ATTRIBUTION",
    "MOCK_KEEP",
]
payload = {
    "argv": sys.argv,
    "cwd": os.getcwd(),
    "env": {key: os.environ.get(key) for key in KEYS},
    "ozma_keys": sorted(
        key for key in os.environ if key.startswith("OZMA_JS_")
    ),
}
with open(OUT, "w", encoding="utf-8") as stream:
    json.dump(payload, stream, sort_keys=True)
raise SystemExit(int(os.environ.get("MOCK_EXIT", "0")))
