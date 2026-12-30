# SPDX-License-Identifier: AGPL-3.0-only
"""Run a one-shot synthetic colour trial. Keep the ephemeral offer in memory."""

import argparse
import hashlib
import json
import shlex
import subprocess
from pathlib import Path

REMOTE = """import sys,tempfile,subprocess,os,hashlib
with tempfile.TemporaryDirectory(prefix="ov-colour-") as tmp:
    data=sys.stdin.buffer.read(int(sys.argv[2]))
    if hashlib.sha256(data).hexdigest()!=sys.argv[1]: raise ValueError("binary digest")
    path=os.path.join(tmp,"ov_colour")
    with open(path,"xb") as f: f.write(data)
    os.chmod(path,0o700)
    subprocess.run([path],input=sys.stdin.buffer.read(),timeout=55,check=True)"""


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("binary", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--bind", default="127.0.0.1")
    parser.add_argument("--viewer")
    args = parser.parse_args()
    binary = args.binary.resolve()
    blob = binary.read_bytes()
    digest = hashlib.sha256(blob).hexdigest()
    cmd = [str(binary)]
    prefix = b""
    if args.viewer:
        cmd = [
            "ssh",
            "-oBatchMode=yes",
            "-oStrictHostKeyChecking=yes",
            "-oConnectTimeout=6",
            "--",
            args.viewer,
            shlex.join(["python3", "-c", REMOTE, digest, str(len(blob))]),
        ]
        prefix = blob
    with subprocess.Popen(
        [binary, args.bind + ":0"], stdout=subprocess.PIPE
    ) as publisher:
        try:
            offer = publisher.stdout.readline(65536)
            if not offer.endswith(b"\n"):
                raise ValueError("missing publisher offer")
            subprocess.run(cmd, input=prefix + offer, timeout=65, check=True)
            report = json.loads(publisher.communicate(timeout=5)[0])
            if (
                publisher.returncode
                or len(report["sender"]) != 72
                or len(report["viewer"]) != 72
            ):
                raise ValueError("incomplete trial")
            report["binary_sha256"] = digest
            with args.output.open("x") as out:
                print(json.dumps(report), file=out)
        finally:
            if publisher.poll() is None:
                publisher.kill()


if __name__ == "__main__":
    main()
