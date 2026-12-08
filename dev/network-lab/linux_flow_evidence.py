#!/usr/bin/env python3
"""Qualify two synthetic IPv4 UDP flows inside disposable user/net namespaces."""

import json
import os
from pathlib import Path
import platform
import select
import socket
import subprocess
import sys


SCRIPT = str(Path(__file__).resolve())
PORT = 443
TIMEOUT = 5
ENDPOINTS = {"viewer": "192.0.2", "display": "198.51.100", "management": "203.0.113"}
RULESET = """
table ip ozma_flow_lab {
    chain forward {
        type filter hook forward priority filter; policy drop;
        ip saddr 192.0.2.2 ip daddr 198.51.100.2 udp dport 443 counter accept comment "display"
        ip saddr 192.0.2.2 ip daddr 203.0.113.2 udp dport 443 counter drop comment "management"
    }
}
"""


def namespace(kind):
    return os.readlink(f"/proc/self/ns/{kind}")


def single_user_mapping():
    fields = Path("/proc/self/uid_map").read_text().split()
    return (os.geteuid() == 0 and len(fields) == 3
            and fields[0] == "0" and fields[1] != "0" and fields[2] == "1")


def run(*argv, input=None):
    return subprocess.run(argv, input=input, check=True, text=True, capture_output=True,
                          timeout=TIMEOUT).stdout


def emit(value):
    print(json.dumps(value), flush=True)


def reply(process):
    if not select.select([process.stdout], [], [], TIMEOUT)[0]:
        raise RuntimeError(f"endpoint {process.pid} did not respond")
    line = process.stdout.readline()
    if not line:
        raise RuntimeError(f"endpoint {process.pid} exited without a response")
    return json.loads(line)


def request(process, *message):
    process.stdin.write(json.dumps(message) + "\n")
    process.stdin.flush()
    return reply(process)


def send(destination, payload):
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as sender:
        return sender.sendto(payload.encode("ascii"), (destination, PORT))


def endpoint(role, prefix, gateway_net):
    if namespace("net") == gateway_net or not single_user_mapping():
        raise RuntimeError("endpoint is not inside its isolated namespace")
    emit("namespace-ready")
    if sys.stdin.readline().strip() != "configure":
        raise RuntimeError("expected endpoint configuration handshake")
    run("ip", "addr", "add", f"{prefix}.2/24", "dev", "endpoint")
    run("ip", "link", "set", "endpoint", "up")
    for peer, peer_prefix in ENDPOINTS.items():
        if peer != role:
            run("ip", "route", "add", f"{peer_prefix}.0/24", "via", f"{prefix}.1")

    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as receiver:
        if role != "viewer":
            receiver.bind((f"{prefix}.2", PORT))
        emit("endpoint-ready")
        for line in sys.stdin:
            action, *values = json.loads(line)
            if action == "send" and role == "viewer":
                emit(send(*values))
            elif action == "receive" and role != "viewer":
                receiver.settimeout(values[0])
                try:
                    payload, peer = receiver.recvfrom(2048)
                    emit({"source": peer[0], "payload": payload.decode("ascii")})
                except socket.timeout:
                    emit(None)
            else:
                raise RuntimeError(f"unexpected {action!r} request for {role}")


def prepare(role, prefix, children):
    process = subprocess.Popen(
        ["unshare", "--net", "--", sys.executable, SCRIPT, "--endpoint", role, prefix, namespace("net")],
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
    )
    children[role] = process
    if reply(process) != "namespace-ready":
        raise RuntimeError(f"{role} did not enter its namespace")
    run("ip", "link", "add", role, "type", "veth", "peer", "name", "endpoint")
    run("ip", "link", "set", "endpoint", "netns", str(process.pid))
    run("ip", "addr", "add", f"{prefix}.1/24", "dev", role)
    run("ip", "link", "set", role, "up")
    process.stdin.write("configure\n")
    process.stdin.flush()
    if reply(process) != "endpoint-ready":
        raise RuntimeError(f"{role} did not finish setup")


def counters():
    rows = json.loads(run("nft", "-j", "list", "chain", "ip", "ozma_flow_lab", "forward"))
    return {rule["comment"]: entry["counter"]["packets"]
            for row in rows["nftables"] if (rule := row.get("rule"))
            for entry in rule["expr"] if "counter" in entry}


def gateway(parent_user, parent_net):
    if not single_user_mapping() or namespace("user") == parent_user or namespace("net") == parent_net:
        raise RuntimeError("refusing setup without a new user and network namespace")
    if [link["ifname"] for link in json.loads(run("ip", "-j", "link", "show"))] != ["lo"]:
        raise RuntimeError("refusing setup: the gateway namespace must start with only loopback")

    children = {}
    try:
        for role, prefix in ENDPOINTS.items():
            prepare(role, prefix, children)
        run("nft", "-f", "-", input=RULESET)
        run("sysctl", "-w", "net.ipv4.ip_forward=1")
        before = counters()
        viewer, display, management = (children[role] for role in ENDPOINTS)
        display_payload = "ozma-display"
        management_payload = "ozma-management-deny"
        control_payload = "ozma-management-control"
        if request(viewer, "send", "198.51.100.2", display_payload) != len(display_payload):
            raise RuntimeError("display test datagram was not sent")
        delivered = request(display, "receive", 1)
        if delivered != {"source": "192.0.2.2", "payload": display_payload}:
            raise RuntimeError(f"unexpected display delivery: {delivered!r}")
        if request(viewer, "send", "203.0.113.2", management_payload) != len(management_payload):
            raise RuntimeError("management test datagram was not sent")
        denied = request(management, "receive", 1)
        if denied is not None:
            raise RuntimeError(f"unexpected management delivery: {denied!r}")
        send("203.0.113.2", control_payload)
        control = request(management, "receive", 1)
        if control != {"source": "203.0.113.1", "payload": control_payload}:
            raise RuntimeError(f"management receiver control failed: {control!r}")
        after = counters()
        delta = {rule: after[rule] - before[rule] for rule in ("display", "management")}
        if delta != {"display": 1, "management": 1}:
            raise RuntimeError(f"unexpected nftables counters: {delta!r}")
        system = platform.uname()
        print(json.dumps({
            "scope": "linux:unprivileged-user-netns:ozma_flow_lab",
            "kernel": {"system": system.system, "release": system.release,
                       "version": system.version, "machine": system.machine},
            "iproute2": run("ip", "-Version").strip(),
            "nftables": run("nft", "--version").strip(),
            "selector": {"profile": "ipv4", "transport": "udp", "destination_port": PORT},
            "display": delivered,
            "management": "not-received",
            "management_receive_timeout_seconds": 1,
            "management_control": control,
            "rule_packet_deltas": delta,
        }, indent=2))
    finally:
        for process in children.values():
            process.terminate()
        for process in children.values():
            try:
                process.wait(timeout=TIMEOUT)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()


def main():
    if len(sys.argv) > 1:
        mode, *args = sys.argv[1:]
        if mode == "--gateway":
            gateway(*args)
        elif mode == "--endpoint":
            endpoint(*args)
        else:
            raise RuntimeError(f"unknown lab argument: {mode}")
        return
    if os.geteuid() == 0:
        raise RuntimeError("run as an unprivileged user; do not use sudo")
    os.execvp("unshare", ["unshare", "--user", "--map-root-user", "--net", "--",
                         sys.executable, SCRIPT, "--gateway", namespace("user"), namespace("net")])


if __name__ == "__main__":
    try:
        main()
    except subprocess.CalledProcessError as error:
        raise SystemExit(f"{error.cmd!r} exited {error.returncode}: {error.stderr.strip()}") from error
    except (OSError, RuntimeError, subprocess.TimeoutExpired) as error:
        raise SystemExit(str(error)) from error
