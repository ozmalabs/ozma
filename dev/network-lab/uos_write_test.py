#!/usr/bin/env python3
"""Reversible write check against a UniFi OS Server in an ozma-lab VM.

Creates one address group named ozma-nettest, reads it back, deletes it, and
reads again. Prints a JSON record of each step. Touches nothing else.

  uos_write_test.py NAME
"""
import json
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
import netlab  # noqa: E402
from uos_collect import SITE, Client  # noqa: E402

GROUPS = f"/proxy/network/api/s/{SITE}/rest/firewallgroup"


def names(client):
    status, body = client.call("GET", GROUPS)
    return status, sorted(g.get("name") for g in body.get("data", [])) if isinstance(body, dict) else None


def main():
    name, ip = netlab.need_ip(sys.argv[1])
    client = Client(ip, (netlab.paths(name)["dir"] / "uos-password").read_text().strip())
    rec = {"before": names(client)}
    status, body = client.call("POST", GROUPS, {
        "name": "ozma-nettest", "group_type": "address-group", "group_members": ["192.168.250.1"]})
    created = body.get("data", [{}])[0] if isinstance(body, dict) else {}
    rec["create"] = {"status": status, "meta": body.get("meta") if isinstance(body, dict) else None,
                     "group_type": created.get("group_type"), "group_members": created.get("group_members")}
    rec["during"] = names(client)
    gid = created.get("_id")
    if gid:
        status, body = client.call("DELETE", f"{GROUPS}/{gid}")
        rec["delete"] = {"status": status, "meta": body.get("meta") if isinstance(body, dict) else None}
    else:
        rec["delete"] = "skipped: create returned no _id"
    rec["after"] = names(client)
    json.dump(rec, sys.stdout, indent=1)
    print()
    ok = rec["before"] == rec["after"] and "ozma-nettest" in (rec["during"][1] or [])
    sys.exit(0 if ok else 1)


if __name__ == "__main__":
    main()
