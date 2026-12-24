"""Verify the distributable source, then run the extracted preview in isolation."""

import argparse
import hashlib
import json
import subprocess
import tarfile
import tempfile
from pathlib import Path


def check(condition, message):
    if not condition:
        raise RuntimeError(message)


def run(archive, destination):
    destination.mkdir(mode=0o700)
    base = destination / "ozma-js-preview"
    with tarfile.open(archive, "r:gz") as source:
        names = set()
        for member in source:
            parts = Path(member.name).parts
            check(
                member.isfile() and parts[0] == base.name and ".." not in parts,
                "unsafe path",
            )
            check(
                not {"target", "out", "node_modules", "results"}.intersection(parts),
                "build data",
            )
            check(member.name not in names, "duplicate member")
            names.add(member.name)
            source.extractfile(member).read().decode("utf-8")
        source.extractall(destination, filter="data")
    out = destination / "build"
    scripts = base / "preview"
    subprocess.run(
        ["bash", "build.sh", "--out", out, "--online"],
        cwd=scripts,
        check=True,
        timeout=360,
    )
    outputs = {}
    for mode in ("--version", "--help", "--interactive"):
        for arm, flags in [
            ("control", ["--disable"]),
            ("dispatch", []),
            ("combined", ["--low-memory"]),
        ]:
            cmd = ["bash", "demo.sh", "--out", out, mode, *flags]
            result = subprocess.run(cmd, capture_output=True, cwd=scripts, timeout=45, check=False)
            if result.returncode:
                raise RuntimeError(f"{mode} {arm}: {result.stderr[-500:]!r}")
            data = result.stderr + b"\n" + result.stdout
            if mode != "--interactive":
                digest = hashlib.sha256(result.stdout).hexdigest()
                check(outputs.setdefault(mode, digest) == digest, "output mismatch")
                if mode == "--version":
                    check(b"0.0.369" in result.stdout, "version mismatch")
            check(b"OZMA_JS_SELECTION " in data, f"{mode} {arm} missing decision")
            check(
                (b"OZMA_JS_STATS " in data) == (arm != "control"),
                f"{mode} {arm} counters",
            )
    return {
        "archive_sha256": hashlib.sha256(archive.read_bytes()).hexdigest(),
        "source_files": len(names),
        "runs": 9,
        "output_sha256": outputs,
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", type=Path)
    parser.add_argument("--destination", type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as tmp:
        print(
            json.dumps(
                run(args.archive, (args.destination or Path(tmp) / "check").resolve()),
                indent=2,
            )
        )
