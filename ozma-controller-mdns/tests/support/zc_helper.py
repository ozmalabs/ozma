#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""Python zeroconf on the other end of the Rust mDNS tests (private network
namespace only; the tests re-execute themselves under ``unshare -rn``).

Copied from R-discovery (``ozma-discovery/tests/support/zc_helper.py`` at
``a4f028cb7``) for C8, with: ``OZMA_ZC_INTERFACES`` (JSON list of interface
addresses, default ``["127.0.0.1"]``; an IPv6 address turns IPv6 on),
per-service ``addresses``, ``host_ttl`` and ``other_ttl``, the
raw TXT entries in browse output, and the check of the core's controller
identity signature (``verify_announcement``, independent of the Rust code:
PyNaCl Ed25519 over the A6 framing the announcement documents).

  zc_helper.py advertise '<json list of services>'
      register each {type, instance, address, port, txt}; print "ready";
      unregister (goodbye) when stdin closes or says "withdraw <instance>".
  zc_helper.py browse '<json list of service types>' <seconds>
      browse, resolve what is added, print one JSON document:
      {"<instance>": {"port", "server", "addresses", "properties", "events"}}
"""
import asyncio
import base64
import hashlib
import ipaddress
import json
import os
import socket
import struct
import sys

from zeroconf import IPVersion
from zeroconf.asyncio import AsyncServiceBrowser, AsyncServiceInfo, AsyncZeroconf

DOMAIN = b"ozma-controller-identity-v1/core/mdns-controller-ad"


def interfaces():
    return json.loads(os.environ.get("OZMA_ZC_INTERFACES", '["127.0.0.1"]'))


def zc():
    ifaces = interfaces()
    v6 = any(ipaddress.ip_address(i.split("%")[0]).version == 6 for i in ifaces)
    v4 = any(ipaddress.ip_address(i.split("%")[0]).version == 4 for i in ifaces)
    version = IPVersion.All if (v4 and v6) else (IPVersion.V6Only if v6 else IPVersion.V4Only)
    return AsyncZeroconf(interfaces=ifaces, ip_version=version)


def _lp(b):
    return struct.pack(">I", len(b)) + b


def verify_announcement(instance, server, port, entries):
    """The controller identity signature of an announcement: None when
    unsigned, else {"ok", "key_id", "id_matches_key", "addresses"}."""
    from nacl.signing import VerifyKey
    from nacl.exceptions import BadSignatureError
    props = {}
    for e in entries:
        k, _, v = e.partition(b"=")
        props.setdefault(k, v)
    if b"id_sig" not in props:
        return None
    key = base64.b64decode(props[b"id_key"])
    kid = hashlib.sha256(key).hexdigest()[:16]
    if props[b"id_kid"].decode() != kid:
        return {"ok": False, "reason": "id_kid"}
    payload = b"ozma-ctrl-ad-id-v1" + _lp(instance.encode()) + _lp(server.encode()) + _lp(str(port).encode())
    for e in sorted(x for x in entries if not (x.startswith(b"id_sig=") or x == b"id_sig")):
        payload += _lp(e)
    message = DOMAIN + b"\x00" + _lp(b"ed25519") + _lp(kid.encode()) + payload
    try:
        VerifyKey(key).verify(message, base64.b64decode(props[b"id_sig"]))
        ok = True
    except BadSignatureError:
        ok = False
    h = hashlib.sha256(key).hexdigest()
    legacy_id = " ".join(h[i:i + 4].upper() for i in range(0, 32, 4))
    return {"ok": ok, "key_id": kid, "id_matches_key": props.get(b"controller_id", b"").decode() == legacy_id,
            "addresses": [a for a in props.get(b"id_addrs", b"").decode().split(",") if a]}


async def advertise(services):
    z = zc()
    infos = {}
    for s in services:
        # TXT text in the fixtures is latin-1 decoded bytes.
        props = {k.encode("latin-1"): (None if v is None else v.encode("latin-1")) for k, v in s["txt"].items()}
        host = s["instance"].split(".")[0]
        addresses = [socket.inet_pton(socket.AF_INET6 if ":" in a else socket.AF_INET, a)
                     for a in s.get("addresses", [s["address"]])]
        info = AsyncServiceInfo(s["type"], s["instance"], addresses=addresses,
                                port=s["port"], properties=props, server=f"{host}.local.",
                                host_ttl=s.get("host_ttl", 120), other_ttl=s.get("other_ttl", 4500))
        await z.async_register_service(info)
        infos[s["instance"]] = info
    print("ready", flush=True)
    loop = asyncio.get_running_loop()
    while True:
        line = await loop.run_in_executor(None, sys.stdin.readline)
        if not line:
            break
        cmd, _, arg = line.strip().partition(" ")
        if cmd == "withdraw" and arg in infos:
            await z.async_unregister_service(infos.pop(arg))
            print(f"withdrawn {arg}", flush=True)
    await z.async_close()


async def browse(types, seconds):
    z = zc()
    found, events, tasks = {}, {}, []

    async def resolve(stype, name):
        info = AsyncServiceInfo(stype, name)
        await info.async_request(z.zeroconf, timeout=3000)
        entries = [k if v is None else k + b"=" + v for k, v in (info.properties or {}).items()]
        found[name] = {"port": info.port, "server": info.server, "addresses": info.parsed_addresses(),
                       "properties": {k.decode(): (None if v is None else v.decode("utf-8", "replace"))
                                      for k, v in (info.properties or {}).items()},
                       "signature": verify_announcement(name, info.server or "", info.port or 0, entries)}

    def handler(zeroconf, service_type, name, state_change):
        events.setdefault(name, []).append(state_change.name)
        if state_change.name in ("Added", "Updated"):
            tasks.append(asyncio.ensure_future(resolve(service_type, name)))

    browsers = [AsyncServiceBrowser(z.zeroconf, t, handlers=[handler]) for t in types]
    await asyncio.sleep(seconds)
    await asyncio.gather(*tasks, return_exceptions=True)
    for b in browsers:
        await b.async_cancel()
    await z.async_close()
    for name, ev in events.items():
        found.setdefault(name, {})["events"] = ev
    print(json.dumps(found), flush=True)


if __name__ == "__main__":
    if sys.argv[1] == "advertise":
        asyncio.run(advertise(json.loads(sys.argv[2])))
    else:
        asyncio.run(browse(json.loads(sys.argv[2]), float(sys.argv[3])))
