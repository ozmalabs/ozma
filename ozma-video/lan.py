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
os.environ.pop('OV_PREPARE_TLS', None)
if sys.argv[4] in ('both','viewer'):
    os.environ['OV_PREPARE_TLS']='1'
elif sys.argv[4]=='background':
    os.environ['OV_PREPARE_TLS']='background'
with tempfile.TemporaryDirectory(prefix='ov-lan-') as tmp:
    path = os.path.join(tmp, 'viewer')
    blob = sys.stdin.buffer.read(int(sys.argv[1]))
    if hashlib.sha256(blob).hexdigest() != sys.argv[2]:
        raise ValueError('transfer mismatch')
    with open(path, 'xb') as f:
        f.write(blob)
    os.chmod(path, 0o700)
    print('ready', flush=True)
    import selectors
    for line in sys.stdin.buffer:
        fps, seconds, mode, offer = line.split(b' ', 3)
        if mode.startswith(b'rotate-'):
            grants=int(mode.split(b'-')[1])
            if not 3<=grants<=8:
                raise ValueError('grant count')
            with subprocess.Popen([path,'receive',sys.argv[3],fps,seconds,mode],stdin=subprocess.PIPE,stdout=subprocess.PIPE) as viewer:
                try:
                    for i in range(grants):
                        if i:
                            offer=sys.stdin.buffer.readline()
                            if not offer:
                                raise RuntimeError('missing successor')
                        viewer.stdin.write(offer)
                        viewer.stdin.flush()
                    output,_=viewer.communicate(timeout=int(seconds)+15)
                    print(output.decode().strip() if viewer.returncode==0 else 'failed',flush=True)
                finally:
                    if viewer.poll() is None:
                        viewer.kill()
            continue
        if mode == b'startup':
            with subprocess.Popen([path,'receive',sys.argv[3],fps,seconds,mode],
                                  stdin=subprocess.PIPE,stdout=subprocess.PIPE) as viewer:
                try:
                    for index in range(2):
                        if index:
                            line = sys.stdin.buffer.readline()
                            if not line:
                                break
                            offer = line.split(b' ',3)[3]
                        viewer.stdin.write(offer)
                        viewer.stdin.flush()
                        with selectors.DefaultSelector() as sel:
                            sel.register(viewer.stdout,selectors.EVENT_READ)
                            if not sel.select(16):
                                raise TimeoutError('viewer deadline')
                        result = viewer.stdout.readline()
                        if not result:
                            raise RuntimeError('no startup result')
                        sys.stdout.buffer.write(result)
                        sys.stdout.buffer.flush()
                    viewer.stdin.close()
                    viewer.wait(timeout=3)
                finally:
                    if viewer.poll() is None:
                        viewer.kill()
            continue
        p = subprocess.run([path, 'receive', sys.argv[3], fps, seconds, mode], input=offer,
                           stdout=subprocess.PIPE, timeout=int(seconds)+15)
        print(p.stdout.decode().strip() if p.returncode == 0 else 'failed',flush=True)
"""


class FixtureTimeout(TimeoutError):
    def __init__(self, stage):
        self.stage = stage
        super().__init__(f"fixture deadline: {stage}")


def read_line(stream, seconds, stage="reply"):
    import selectors

    deadline = time.monotonic() + seconds
    line = bytearray()
    with selectors.DefaultSelector() as selector:
        selector.register(stream, selectors.EVENT_READ)
        while len(line) < 2**21:
            if not selector.select(max(0, deadline - time.monotonic())):
                raise FixtureTimeout(stage)
            chunk = os.read(stream.fileno(), 16384)
            if not chunk:
                break
            line.extend(chunk)
            if line.endswith(b"\n"):
                return bytes(line)
    raise ValueError("incomplete fixture reply")


def validate_fault(sender, viewer):
    fault = sender.get("auto_fault")
    events = sender["auto_events"]
    gpu = [seq for seq, provider, *_ in events if provider == "gpu"]
    if type(fault) is not int or len(gpu) != 120 or gpu[-1] >= fault:
        raise ValueError("fault did not follow 120 live GPU pictures")
    if not any(row[:3] == [fault, "cpu", True] for row in events):
        raise ValueError("missing software recovery key")
    if not any(row[0] == fault and row[4] for row in viewer["frames"]):
        raise ValueError("viewer missed recovery key")
    if not any(row[0] > fault for row in viewer["switches"]):
        raise ValueError("no handoff after recovery")


def trial(args, local, remote, fps, mode):
    # Never persist the offer, token or certificate in the timing evidence.
    with tempfile.TemporaryDirectory() as tmp:
        env = {
            k: v for k, v in os.environ.items() if not k.startswith(("OV_", "OZMA_"))
        }
        env["TMPDIR"] = tmp
        env["OV_AVC_PROVIDER"] = args.provider
        if args.incremental_i420:
            env["OV_INCREMENTAL_I420"] = "1"
        if args.damage:
            env["OV_DAMAGE"] = "1"
        if args.sparse_paint:
            env["OV_SPARSE_PAINT"] = "1"
        if args.direct_bgra:
            env["OV_DIRECT_BGRA"] = "1"
        if args.rgb_rows:
            env["OV_RGB_ROWS"] = "1"
        if args.read_phases:
            env["OV_READ_PHASES"] = "1"
        if args.resume_dispatch:
            env["OV_RESUME_DISPATCH"] = "1"
        if args.extended_hold:
            env["OV_EXTENDED_HOLD"] = "1"
        if args.isolate_cpu:
            env["OV_ISOLATE_CPU"] = "1"
        if args.overlap_capture:
            env["OV_OVERLAP_CAPTURE"] = "1"
        if args.shm:
            env["OV_SHM"] = "1"
        if args.prepare_tls in ("both", "sender"):
            env["OV_PREPARE_TLS"] = "1"
        elif args.prepare_tls == "background":
            env["OV_PREPARE_TLS"] = "background"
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
            "established"
            if args.established
            else "incumbent"
            if args.incumbent
            else "paired"
            if args.both
            else mode,
        ]
        with subprocess.Popen(
            command,
            env=env,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            start_new_session=True,
        ) as proc:
            try:
                results = []
                for index in range(2 if args.both else 1):
                    if index:
                        proc.stdin.write(b"next\n")
                        proc.stdin.flush()
                    offer = read_line(proc.stdout, 10, f"offer-{index}")
                    remote.stdin.write(f"{fps} {args.seconds} {mode} ".encode() + offer)
                    remote.stdin.flush()
                    if args.rotate:
                        for _ in range(args.grants - 1):
                            remote.stdin.write(
                                read_line(proc.stdout, args.seconds + 8, "successor")
                            )
                            remote.stdin.flush()
                    answer = read_line(
                        remote.stdout, args.seconds + 20, f"viewer-{index}"
                    )
                    if answer == b"failed\n":
                        raise RuntimeError("remote viewer failed")
                    viewer = json.loads(answer)
                    sender = json.loads(read_line(proc.stdout, 12, f"sender-{index}"))
                    if not sender["drained"]:
                        raise RuntimeError("sender graph still active")
                    results.append((sender, viewer))
                try:
                    status = proc.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    if args.rotate:
                        args.partial_rotation = results[-1]
                    raise
                if status:
                    raise RuntimeError("sender teardown")
                return results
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
    parser.add_argument(
        "--viewer-binary",
        type=Path,
        help="compatible receiver build when sender links host-specific libraries",
    )
    parser.add_argument("receiver", type=ipaddress.IPv4Address)
    parser.add_argument("output", type=Path)
    parser.add_argument("--seconds", type=int, default=12)
    parser.add_argument("--pairs", type=int, default=0)
    parser.add_argument("--overlap-capture", action="store_true")
    parser.add_argument("--shm", action="store_true")
    parser.add_argument("--isolate-cpu", action="store_true")
    parser.add_argument("--extended-hold", action="store_true")
    parser.add_argument("--resume-dispatch", action="store_true")
    parser.add_argument("--read-phases", action="store_true")
    parser.add_argument("--rgb-rows", action="store_true")
    parser.add_argument("--direct-bgra", action="store_true")
    parser.add_argument("--damage", action="store_true")
    parser.add_argument("--incremental-i420", action="store_true")
    parser.add_argument("--sparse-paint", action="store_true")
    parser.add_argument(
        "--prepare-tls",
        choices=["none", "sender", "viewer", "both", "background"],
        default="none",
    )
    parser.add_argument("--aligned", action="store_true")
    parser.add_argument("--both", action="store_true")
    parser.add_argument("--incumbent", action="store_true")
    parser.add_argument("--established", action="store_true")
    parser.add_argument("--rotate", action="store_true")
    parser.add_argument(
        "--provider",
        choices=[
            "cpu",
            "cuda:0",
            "cuda:1",
            "resident:0",
            "resident:1",
            "auto:0",
            "auto:1",
            "auto:unavailable",
            "auto:fault",
        ],
        default="cpu",
    )
    parser.add_argument("--updates", choices=["observe", "driven"])
    parser.add_argument("--grants", type=int, choices=range(3, 9), default=3)
    parser.add_argument(
        "--fps", type=int, choices=[30, 60], nargs="+", default=[30, 60]
    )
    args = parser.parse_args()
    if args.incremental_i420 and not args.damage:
        parser.error("--incremental-i420 requires --damage")
    if (args.damage or args.sparse_paint) and not args.direct_bgra:
        parser.error("damage comparison requires --direct-bgra")
    if args.direct_bgra and (
        not args.read_phases or args.provider != "cpu" or args.shm or args.rgb_rows
    ):
        parser.error(
            "--direct-bgra requires --read-phases and core CPU capture without RGB packing"
        )
    if args.rgb_rows and not args.read_phases:
        parser.error("--rgb-rows requires --read-phases")
    if args.read_phases and (args.updates != "driven" or args.fps != [60]):
        parser.error("--read-phases requires --updates driven --fps 60")
    if (args.extended_hold or args.resume_dispatch) and (
        not args.rotate or args.fps != [60]
    ):
        parser.error("cadence controls require --rotate --fps 60")
    if args.isolate_cpu and (not args.rotate or args.provider != "cpu"):
        parser.error("--isolate-cpu requires --rotate and CPU")
    if args.overlap_capture and (args.fps != [60] or args.provider != "cpu"):
        parser.error("--overlap-capture requires --fps 60 and CPU")
    if args.prepare_tls != "none" and not args.pairs:
        parser.error("--prepare-tls requires --pairs")
    if args.provider.startswith("auto:") and args.fps != [60]:
        parser.error("automatic trial requires --fps 60")
    if args.provider != "cpu" and not args.rotate:
        parser.error("explicit hardware qualification requires --rotate")
    if args.updates and not args.rotate:
        parser.error("--updates requires --rotate")
    if args.grants != 3 and not args.rotate:
        parser.error("--grants requires --rotate")
    if args.rotate and (args.seconds > 35 or args.pairs or args.aligned):
        parser.error(
            "rotation needs 4–35 seconds per grant, without pairs or alignment"
        )
    if args.established:
        args.incumbent = True
    if args.incumbent:
        args.both = True
    if (args.both and not args.pairs) or (args.aligned and args.pairs):
        parser.error("use --both with --pairs and --aligned only for motion")
    if not 0 <= args.pairs <= 100 or (args.pairs and len(args.fps) != 1):
        parser.error("startup requires one --fps and at most 100 pairs")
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
    if args.viewer_binary:
        blob = args.viewer_binary.read_bytes()
    viewer_digest = hashlib.sha256(blob).hexdigest()
    command = shlex.join(
        [
            "python3",
            "-u",
            "-c",
            REMOTE,
            str(len(blob)),
            viewer_digest,
            local,
            args.prepare_tls,
        ]
    )
    report = {
        "source": socket.gethostname(),
        "receiver": subprocess.check_output(ssh + ["hostname"], text=True).strip(),
        "binary_sha256": digest,
        "viewer_binary_sha256": viewer_digest,
        "paired_sender": args.both,
        "overlap_capture": args.overlap_capture,
        "shm": args.shm,
        "isolate_cpu": args.isolate_cpu,
        "prepare_tls": args.prepare_tls,
        "incumbent": args.incumbent,
        "established": args.established,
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
                modes = (
                    ["startup"] * (2 * args.pairs) if args.pairs else ["clean", "loss"]
                )
                if args.rotate:
                    suffix = f"-{args.updates}" if args.updates else ""
                    modes = [f"rotate-{args.grants}{suffix}"]
                for attempt, mode in enumerate(modes):
                    if args.aligned and not args.pairs:
                        mode = "aligned-" + mode
                    run = {
                        "fps": fps,
                        "seconds": args.seconds,
                        "loss": mode.endswith("loss"),
                        "status": "failed",
                    }
                    report["runs"].append(run)
                    if args.rotate:
                        run.update(
                            rotation_seconds=args.seconds,
                            seconds=args.grants * args.seconds,
                            grants=args.grants,
                        )
                    if args.pairs:
                        run.update(
                            pair=attempt // 2,
                            lifecycle="resident" if attempt % 2 else "cold",
                        )
                    try:
                        if (
                            hashlib.sha256(args.binary.read_bytes()).hexdigest()
                            != digest
                        ):
                            raise ValueError("sender binary changed")
                        if not args.both or attempt % 2 == 0:
                            results = trial(args, local, remote, fps, mode)
                        sender, viewer = results.pop(0)
                        run.update(sender=sender, viewer=viewer)
                        if args.incremental_i420 and not sender.get("i420_events"):
                            raise ValueError("missing incremental conversion trace")
                        if (
                            args.damage
                            and len(sender.get("damage_reads", []))
                            != sender["captures"]
                        ):
                            raise ValueError("missing damage transfer trace")
                        if args.direct_bgra and sender.get("bgra_sources") != 1:
                            raise ValueError("BGRA source was not selected")
                        if args.rgb_rows and sender.get("reuse_rgb_rows") is not True:
                            raise ValueError("RGB row reuse unavailable")
                        if (
                            args.read_phases
                            and len(sender.get("read_phases", [])) != sender["captures"]
                        ):
                            raise ValueError("missing read phase trace")
                        if (
                            args.resume_dispatch
                            and sender.get("resume_on_dispatch") is not True
                        ):
                            raise ValueError("dispatch scheduling unavailable")
                        if args.extended_hold and sender.get("hold_ms") != 9:
                            raise ValueError("extended hold unavailable")
                        if args.isolate_cpu and sender.get("cpu_workers") != [1, 0]:
                            raise ValueError("isolated CPU worker did not drain")
                        if args.shm and sender.get("shm_reads", 0) < sender["captures"]:
                            raise ValueError("incomplete MIT-SHM capture")
                        if args.provider == "auto:fault":
                            validate_fault(sender, viewer)
                        if args.rotate:
                            if (
                                sender.get("provider", "cpu") != args.provider
                                or sender["terminal_grants"] != args.grants
                                or sender["resident_joins"] != args.grants - 1
                                or sender["encoders"] != 1
                                or len(sender["handoffs"]) != args.grants - 1
                                or viewer["elapsed_us"] < run["seconds"] * 1_000_000
                            ):
                                raise ValueError("incomplete grant rotation")
                            for (minimum, _), (seq, *_) in zip(
                                sender["handoffs"], viewer["switches"], strict=True
                            ):
                                if seq < minimum:
                                    raise ValueError("picture before admission")
                        expected = args.seconds // 2 if run["loss"] else 0
                        if (
                            viewer["pending"]
                            or len(viewer["recoveries_us"]) != expected
                        ):
                            raise ValueError("incomplete recovery")
                        if args.pairs:
                            if (
                                viewer["index"] != attempt % 2
                                or len(viewer["frames"]) != 1
                                or not 0 <= viewer["frames"][0][2] < 1920
                                or not viewer["frames"][0][4]
                            ):
                                raise ValueError("invalid first frame")
                        elif len({f[2] for f in viewer["frames"] if f[2] != 1920}) < 2:
                            raise ValueError("no motion")
                        run["status"] = "ok"
                    except Exception as error:
                        if isinstance(error, FixtureTimeout):
                            run["timeout_stage"] = error.stage
                        elif isinstance(error, subprocess.TimeoutExpired):
                            run["timeout_stage"] = "sender-exit"
                        if hasattr(args, "partial_rotation"):
                            run["sender"], run["viewer"] = args.partial_rotation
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
