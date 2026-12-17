# SPDX-License-Identifier: AGPL-3.0-only
"""B5 bridge to the A4 reference checker (sdk-a4 tools/controller_capability.py).

Usage: a4_checker.py <path to controller_capability.py>, JSON request on stdin.

  {"op": "sign", "docs": {cap: source doc}}
      Sign a copy of each source document with the golden test key pq-2025
      (ML-DSA-65) exactly as tools/controller_migration/manifest_gen.py
      --verify does, and admit it under the default crypto policy.
      -> {"docs": {cap: signed doc}, "admit": {cap: "ok" | error}}

  {"op": "verify_sets", "sets": [{"name", "docs": [doc], "core", "policy"}]}
      Run verify_set on each set.
      -> {"verdicts": {name: {"ok": bool, "order"?: [...], "error"?: str}}}
"""
import copy
import importlib.util
import json
import sys
from pathlib import Path


def main() -> int:
    tool = Path(sys.argv[1])
    spec = importlib.util.spec_from_file_location("a4_controller_capability", tool)
    a4 = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(a4)
    req = json.load(sys.stdin)
    if req["op"] == "sign":
        golden = json.loads((tool.parent.parent / "conformance" / "golden" / "controller-capability-v1.json").read_text())
        key_id = "pq-2025"
        test_key = golden["test_keys"][key_id]
        trusted = golden["trust"][key_id]
        seeds = [bytes.fromhex(s) for s in test_key["seeds_hex"]]
        trust = {(trusted["algorithm"], key_id): bytes.fromhex(trusted["public_key_hex"])}
        docs, admit = {}, {}
        for cap, src in sorted(req["docs"].items()):
            doc = dict(copy.deepcopy(src), signatures=[])
            a4.sign(doc, test_key["algorithm"], key_id, seeds)
            try:
                counted = a4.admit(doc, trust, a4.DEFAULT_POLICY, verify=a4.crypto_verify)
                admit[cap] = "ok" if len(counted) == 1 else f"counted {len(counted)}"
            except Exception as error:  # noqa: BLE001 - report every failure
                admit[cap] = str(error).splitlines()[0][:240]
            docs[cap] = doc
        json.dump({"docs": docs, "admit": admit}, sys.stdout)
        return 0
    if req["op"] == "verify_sets":
        verdicts = {}
        for s in req["sets"]:
            try:
                order = a4.verify_set(s["docs"], s["core"], s["policy"])
                verdicts[s["name"]] = {"ok": True, "order": order}
            except Exception as error:  # noqa: BLE001
                verdicts[s["name"]] = {"ok": False, "error": (str(error).strip().splitlines() or ["?"])[0][:300]}
        json.dump({"verdicts": verdicts}, sys.stdout)
        return 0
    print(f"unknown op {req['op']}", file=sys.stderr)
    return 2


if __name__ == "__main__":
    sys.exit(main())
