#!/usr/bin/env python3
"""Read-only collector for a UniFi OS Server in an ozma-lab VM.

Logs in with the generated console password, then issues GET requests only.
Prints one JSON document: {path: {"status": int, "body": ...}}.

  uos_collect.py NAME
"""
import argparse
import json
import ssl
import sys
import urllib.error
import urllib.request
from http.cookiejar import CookieJar
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
import netlab  # noqa: E402

PORT = 11443
SITE = "default"
READS = [
    "/api/system",
    "/proxy/network/api/self",
    f"/proxy/network/api/s/{SITE}/stat/sysinfo",
    f"/proxy/network/api/s/{SITE}/rest/networkconf",
    f"/proxy/network/api/s/{SITE}/rest/firewallrule",
    f"/proxy/network/api/s/{SITE}/rest/firewallgroup",
    f"/proxy/network/api/s/{SITE}/rest/portconf",
    f"/proxy/network/api/s/{SITE}/rest/wlanconf",
    f"/proxy/network/api/s/{SITE}/rest/routing",
    f"/proxy/network/api/s/{SITE}/stat/device",
    f"/proxy/network/api/s/{SITE}/stat/health",
    f"/proxy/network/v2/api/site/{SITE}/firewall-policies",
    f"/proxy/network/v2/api/site/{SITE}/firewall/zone",
    f"/proxy/network/v2/api/site/{SITE}/trafficroutes",
]


class Client:
    def __init__(self, ip, password):
        self.base = f"https://{ip}:{PORT}"
        self.csrf = None
        ctx = ssl._create_unverified_context()
        self.opener = urllib.request.build_opener(
            urllib.request.HTTPSHandler(context=ctx),
            urllib.request.HTTPCookieProcessor(CookieJar()))
        status, _ = self.call("POST", "/api/auth/login",
                              {"username": "admin", "password": password, "token": "", "rememberMe": False})
        if status != 200:
            sys.exit(f"login failed: HTTP {status}")

    def call(self, method, path, body=None):
        data = json.dumps(body).encode() if body is not None else None
        req = urllib.request.Request(self.base + path, data=data, method=method)
        if data is not None:
            req.add_header("Content-Type", "application/json")
        if self.csrf and method != "GET":
            req.add_header("X-CSRF-Token", self.csrf)
        try:
            resp = self.opener.open(req, timeout=30)
            status, raw, headers = resp.status, resp.read(), resp.headers
        except urllib.error.HTTPError as e:
            status, raw, headers = e.code, e.read(), e.headers
        self.csrf = headers.get("X-Updated-CSRF-Token") or headers.get("X-CSRF-Token") or self.csrf
        try:
            return status, json.loads(raw or b"null")
        except ValueError:
            return status, raw[:200].decode(errors="replace")


def collect(client):
    return {p: dict(zip(("status", "body"), client.call("GET", p))) for p in READS}


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("name")
    a = ap.parse_args()
    name, ip = netlab.need_ip(a.name)
    password = (netlab.paths(name)["dir"] / "uos-password").read_text().strip()
    json.dump(collect(Client(ip, password)), sys.stdout, indent=1)
    print()


if __name__ == "__main__":
    main()
