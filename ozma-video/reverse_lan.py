"""Run a synthetic Xvfb sender over trusted SSH and receive direct QUIC locally."""

import argparse
import hashlib
import ipaddress
import json
import os
import shlex
import socket
import subprocess
from pathlib import Path

from lan import read_line

REMOTE = r"""
import hashlib, os, signal, subprocess, sys, tempfile

size, digest, address, fps, seconds, mode = sys.argv[1:]
os.umask(0o077)
with tempfile.TemporaryDirectory(prefix='ov-reverse-') as tmp:
    path = os.path.join(tmp, 'sender')
    blob = sys.stdin.buffer.read(int(size))
    if hashlib.sha256(blob).hexdigest() != digest:
        raise ValueError('transfer mismatch')
    with open(path, 'xb') as f:
        f.write(blob)
    os.chmod(path, 0o700)
    env = {'PATH': os.environ['PATH'], 'HOME': tmp, 'TMPDIR': tmp,
           'XDG_RUNTIME_DIR': tmp, 'MESA_SHADER_CACHE_DISABLE': 'true'}
    cmd = ['xvfb-run', '-a', '-s', '-screen 0 1920x1080x24 -nolisten tcp',
           'sh', '-c', 'OV_TEST_XVFB=$DISPLAY exec "$@"', 'sender',
           path, 'send', address, fps, seconds, mode]
    with subprocess.Popen(cmd, cwd=tmp, env=env, stdin=subprocess.DEVNULL,
                          start_new_session=True) as proc:
        try:
            sys.exit(proc.wait(timeout=int(seconds)+20))
        except subprocess.TimeoutExpired:
            os.killpg(proc.pid, signal.SIGTERM)
            try:
                proc.wait(timeout=3)
            except subprocess.TimeoutExpired:
                os.killpg(proc.pid, signal.SIGKILL)
            raise
"""


def trial(args, ssh, blob, digest, run):
    mode = "loss" if run["loss"] else "clean"
    params = [str(args.sender), str(run["fps"]), str(args.seconds), mode]
    command = shlex.join(
        ["python3", "-u", "-c", REMOTE, str(len(blob)), digest, *params]
    )
    with subprocess.Popen(
        ssh + [command], stdin=subprocess.PIPE, stdout=subprocess.PIPE
    ) as remote:
        remote.stdin.write(blob)
        remote.stdin.close()
        offer = read_line(remote.stdout, 15)
        if hashlib.sha256(args.binary.read_bytes()).hexdigest() != digest:
            raise ValueError("receiver binary changed")
        env = {
            k: v
            for k, v in os.environ.items()
            if not k.startswith(("OV_", "OZMA_"))
            and k not in ("DISPLAY", "XAUTHORITY", "WAYLAND_DISPLAY")
        }
        viewer = subprocess.run(
            [args.binary.resolve(), "receive", *params],
            env=env,
            input=offer,
            capture_output=True,
            check=False,
            timeout=args.seconds + 15,
        )
        if viewer.returncode:
            # Keep diagnostic categories only; the offer must remain ephemeral.
            if b"transport.unavailable" in viewer.stderr:
                run["viewer_error"] = "transport.unavailable"
            viewer.check_returncode()
        run["viewer"] = json.loads(viewer.stdout)
        reply = read_line(remote.stdout, args.seconds + 23)
        run["sender"] = json.loads(reply)
        if remote.wait(timeout=5) or not run["sender"]["drained"]:
            raise RuntimeError("sender teardown")
    result = run["viewer"]
    expected = args.seconds // 2 if run["loss"] else 0
    if result["pending"] or len(result["recoveries_us"]) != expected:
        raise ValueError("incomplete recovery")
    if len({f[2] for f in result["frames"] if f[2] != 1920}) < 2:
        raise ValueError("no motion")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("sender", type=ipaddress.IPv4Address)
    parser.add_argument("output", type=Path)
    parser.add_argument("--seconds", type=int, default=12)
    parser.add_argument("--fps", type=int, choices=[30, 60], nargs="+", default=[60])
    args = parser.parse_args()
    networks = ("10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16")
    if (
        not any(args.sender in ipaddress.ip_network(n) for n in networks)
        or not 4 <= args.seconds <= 45
    ):
        parser.error("use a private LAN address and 4–45 seconds")
    ssh = [
        "ssh",
        "-oBatchMode=yes",
        "-oStrictHostKeyChecking=yes",
        "-oConnectTimeout=6",
        str(args.sender),
    ]
    blob = args.binary.read_bytes()
    digest = hashlib.sha256(blob).hexdigest()
    report = {
        "source": subprocess.check_output(ssh + ["hostname"], text=True).strip(),
        "receiver": socket.gethostname(),
        "binary_sha256": digest,
        "runs": [],
    }
    with args.output.open("x") as out:
        for fps in args.fps:
            for loss in (False, True):
                run = {
                    "fps": fps,
                    "seconds": args.seconds,
                    "loss": loss,
                    "status": "failed",
                }
                report["runs"].append(run)
                try:
                    trial(args, ssh, blob, digest, run)
                    run["status"] = "ok"
                except (
                    OSError,
                    ValueError,
                    RuntimeError,
                    KeyError,
                    subprocess.SubprocessError,
                ) as error:
                    run["error"] = type(error).__name__
                    print(f"{fps=} {loss=}: {run['error']}")
                finally:
                    out.seek(0)
                    json.dump(report, out)
                    out.write("\n")
                    out.truncate()
                    out.flush()
    return int(any(r["status"] != "ok" for r in report["runs"]))


if __name__ == "__main__":
    raise SystemExit(main())
