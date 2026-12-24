"""Linux PSS of independent local Copilot CLI ACP processes before any prompt."""

import argparse
import hashlib
import json
import os
import select
import shutil
import subprocess
import tempfile
import time
from contextlib import ExitStack
from pathlib import Path
from statistics import median

import psutil


def initialize(binary, home, stack):
    home.mkdir()
    env = {
        "HOME": str(home),
        "TMPDIR": str(home),
        "PATH": "/usr/bin:/bin",
        "LANG": "C.UTF-8",
    }
    proc = stack.enter_context(
        subprocess.Popen(
            [
                binary,
                "--acp",
                "--disable-builtin-mcps",
                "--disable-client-telemetry",
                "--no-auto-update",
            ],
            cwd=home,
            env=env,
            start_new_session=True,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
        )
    )
    stack.callback(stop, proc)
    msg = {
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {"protocolVersion": 1, "clientCapabilities": {}},
    }
    proc.stdin.write((json.dumps(msg) + "\n").encode())
    proc.stdin.flush()
    if not select.select([proc.stdout], [], [], 20)[0]:
        raise TimeoutError("ACP initialization")
    result = json.loads(proc.stdout.readline())["result"]
    if result["protocolVersion"] != 1 or result["agentInfo"]["version"] != "1.0.129":
        raise ValueError("unexpected ACP version")
    return psutil.Process(proc.pid)


def stop(proc):
    if proc.poll() is None:
        os.killpg(proc.pid, 15)
        try:
            proc.wait(timeout=4)
        except subprocess.TimeoutExpired:
            os.killpg(proc.pid, 9)


def sample(roots):
    keys = ["Pss", "Pss_File", "Pss_Anon", "Private_Dirty", "Rss"]
    procs = [q for p in roots for q in (p, *p.children(recursive=True))]
    data = [
        dict(
            line.split(":", 1)
            for line in Path(f"/proc/{p.pid}/smaps_rollup").read_text().splitlines()[1:]
        )
        for p in procs
    ]
    return {
        "processes": len(procs),
        **{k: sum(int(row[k].split()[0]) for row in data) for k in keys},
    }


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--binary", type=Path, required=True)
    args = cli.parse_args()
    binary = args.binary.resolve()
    with binary.open("rb") as stream:
        pin = hashlib.file_digest(stream, "sha256").hexdigest()
    evidence = {
        "version": "1.0.129",
        "binary_sha256": pin,
        "unit": "KiB",
        "samples": [],
    }
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        files = []
        for i in range(3):
            folder = root / f"install-{i}"
            folder.mkdir()
            files.append(shutil.copy2(binary, folder / "copilot"))
        for trial in range(4):
            for mode in (
                ["common", "distinct"] if trial % 2 == 0 else ["distinct", "common"]
            ):
                with ExitStack() as stack:
                    procs = []
                    for i in range(3):
                        exe = files[0] if mode == "common" else files[i]
                        procs.append(
                            initialize(exe, root / f"{trial}-{mode}-{i}", stack)
                        )
                        # Fixed settling window before measuring idle residency.
                        time.sleep(0.5)
                        row = {
                            "trial": trial,
                            "mode": mode,
                            "instances": i + 1,
                            **sample(procs),
                        }
                        evidence["samples"].append(row)
    evidence["medians"] = {
        mode: [
            {
                k: median(
                    row[k]
                    for row in evidence["samples"]
                    if row["mode"] == mode and row["instances"] == n
                )
                for k in ["Pss", "Pss_Anon", "Pss_File", "Rss", "Private_Dirty"]
            }
            for n in (1, 2, 3)
        ]
        for mode in ["common", "distinct"]
    }
    print(evidence["medians"])
    Path(__file__).with_name("copilot.json").write_text(
        json.dumps(evidence, indent=2) + "\n"
    )


if __name__ == "__main__":
    main()
