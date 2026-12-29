"""Two designated Linux hosts. SSH provisions the disposable receiver; media uses direct QUIC."""

import argparse
import hashlib
import ipaddress
import json
import os
import shlex
import signal
import socket
import subprocess
import tempfile
import time
from pathlib import Path

REMOTE = """
import hashlib, os, subprocess, sys, tempfile
with tempfile.TemporaryDirectory(prefix='ov-lan-') as tmp:
    path = os.path.join(tmp, 'viewer')
    blob = sys.stdin.buffer.read(int(sys.argv[1]))
    if hashlib.sha256(blob).hexdigest() != sys.argv[2]:
        raise ValueError('transfer mismatch')
    with open(path, 'xb') as f:
        f.write(blob)
    os.chmod(path, 0o700)
    print('ready', flush=True)
    for line in sys.stdin.buffer:
        fps, seconds, mode, offer = line.split(b' ', 3)
        p = subprocess.run([path, 'receive', sys.argv[3], fps, seconds, mode], input=offer,
                           stdout=subprocess.PIPE, timeout=int(seconds)+15)
        print(p.stdout.decode().strip() if p.returncode == 0 else 'failed',flush=True)
"""


def read_line(stream, seconds):
    import selectors

    deadline = time.monotonic() + seconds
    line = bytearray()
    with selectors.DefaultSelector() as selector:
        selector.register(stream, selectors.EVENT_READ)
        while len(line) < 2**20:
            if not selector.select(max(0, deadline - time.monotonic())):
                raise TimeoutError("fixture reply deadline")
            chunk = os.read(stream.fileno(), 16384)
            if not chunk:
                break
            line.extend(chunk)
            if line.endswith(b"\n"):
                return bytes(line)
    raise ValueError("incomplete fixture reply")


def trial(args, local, remote, fps, mode):
    # Never persist the offer, token or certificate in the timing evidence.
    with tempfile.TemporaryDirectory() as tmp:
        env = {
            k: v for k, v in os.environ.items() if not k.startswith(("OV_", "OZMA_"))
        }
        env["TMPDIR"] = tmp
        command = [
            "xvfb-run",
            "-a",
            "-s",
            "-screen 0 1920x1080x24 -nolisten tcp",
            "sh",
            "-c",
            'OV_TEST_XVFB=$DISPLAY exec "$@"',
            "sender",
            str(args.binary.resolve()),
            "send",
            local,
            str(fps),
            str(args.seconds),
            mode,
        ]
        with subprocess.Popen(
            command, env=env, stdout=subprocess.PIPE, start_new_session=True
        ) as proc:
            try:
                offer = read_line(proc.stdout, 10)
                remote.stdin.write(f"{fps} {args.seconds} {mode} ".encode() + offer)
                remote.stdin.flush()
                answer = read_line(remote.stdout, args.seconds + 20)
                if answer == b"failed\n":
                    raise RuntimeError("remote viewer failed")
                viewer = json.loads(answer)
                sender = json.loads(read_line(proc.stdout, 12))
                if proc.wait(timeout=5) or not sender["drained"]:
                    raise RuntimeError("sender teardown")
                return sender, viewer
            finally:
                if proc.poll() is None:
                    try:
                        os.killpg(proc.pid, signal.SIGTERM)
                        proc.wait(timeout=3)
                    except subprocess.TimeoutExpired:
                        os.killpg(proc.pid, signal.SIGKILL)
                    except ProcessLookupError:
                        pass


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("receiver", type=ipaddress.IPv4Address)
    parser.add_argument("output", type=Path)
    parser.add_argument("--seconds", type=int, default=12)
    parser.add_argument(
        "--fps", type=int, choices=[30, 60], nargs="+", default=[30, 60]
    )
    args = parser.parse_args()
    if (
        not any(
            args.receiver in ipaddress.ip_network(n)
            for n in ("10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16")
        )
        or not 4 <= args.seconds <= 45
    ):
        parser.error("use a private LAN address and 4–45 seconds")
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as route:
        route.connect((str(args.receiver), 443))
        local = route.getsockname()[0]
    ssh = [
        "ssh",
        "-oBatchMode=yes",
        "-oStrictHostKeyChecking=yes",
        "-oConnectTimeout=6",
        str(args.receiver),
    ]
    blob = args.binary.read_bytes()
    digest = hashlib.sha256(blob).hexdigest()
    command = shlex.join(["python3", "-u", "-c", REMOTE, str(len(blob)), digest, local])
    report = {
        "source": socket.gethostname(),
        "receiver": subprocess.check_output(ssh + ["hostname"], text=True).strip(),
        "binary_sha256": digest,
        "runs": [],
    }
    with (
        args.output.open("x") as out,
        subprocess.Popen(
            ssh + [command], stdin=subprocess.PIPE, stdout=subprocess.PIPE
        ) as remote,
    ):
        try:
            remote.stdin.write(blob)
            remote.stdin.flush()
            if read_line(remote.stdout, 15) != b"ready\n":
                raise RuntimeError("receiver unavailable")
            for fps in args.fps:
                for mode in ["clean", "loss"]:
                    run = {
                        "fps": fps,
                        "seconds": args.seconds,
                        "loss": mode == "loss",
                        "status": "failed",
                    }
                    report["runs"].append(run)
                    try:
                        if (
                            hashlib.sha256(args.binary.read_bytes()).hexdigest()
                            != digest
                        ):
                            raise ValueError("sender binary changed")
                        sender, viewer = trial(args, local, remote, fps, mode)
                        run.update(sender=sender, viewer=viewer)
                        expected = args.seconds // 2 if run["loss"] else 0
                        if (
                            viewer["pending"]
                            or len(viewer["recoveries_us"]) != expected
                        ):
                            raise ValueError("incomplete recovery")
                        if len({f[2] for f in viewer["frames"] if f[2] != 1920}) < 2:
                            raise ValueError("no motion")
                        run["status"] = "ok"
                    except Exception as error:
                        run["error"] = type(error).__name__
                        raise
        finally:
            json.dump(report, out)
            out.write("\n")
            remote.stdin.close()
            try:
                exit_code = remote.wait(timeout=20)
            except subprocess.TimeoutExpired:
                remote.kill()
                raise
            if exit_code:
                raise RuntimeError("remote helper exit")


if __name__ == "__main__":
    main()
