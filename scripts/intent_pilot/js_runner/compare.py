"""Compare one unchanged ESM entry across three Linux hosts in disposable PTYs."""

import argparse
import hashlib
import json
import tempfile
from pathlib import Path

import pexpect
import psutil


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def probe(binary, entry, folder):
    work = folder / "work"
    work.mkdir()
    env = {
        "HOME": str(folder),
        "TMPDIR": str(folder),
        "PATH": "/usr/bin:/bin",
        "TERM": "xterm-256color",
        "LANG": "C.UTF-8",
        "COPILOT_AUTO_UPDATE": "false",
        "COPILOT_OFFLINE": "true",
        "HTTP_PROXY": "http://127.0.0.1:1",
        "HTTPS_PROXY": "http://127.0.0.1:1",
    }
    child = pexpect.spawn(
        str(binary),
        [str(entry)],
        env=env,
        cwd=str(work),
        dimensions=(40, 120),
        timeout=12,
        maxread=65536,
    )
    try:
        proc = psutil.Process(child.pid)
        ready = (
            child.expect([b"Confirm with number keys", pexpect.EOF, pexpect.TIMEOUT])
            == 0
        )
        result = {"confirmation": ready, "same_executable": False}
        if ready:
            result["same_executable"] = Path(proc.exe()).samefile(binary)
            result["libnode_mapped"] = any(
                Path(m.path).name.startswith("libnode.so") for m in proc.memory_maps()
            )
            result["startup_pss_kib"] = proc.memory_full_info().pss // 1024
            child.setwinsize(32, 100)
            result["resize_redrew_prompt"] = (
                child.expect(
                    [b"Confirm with number keys", pexpect.EOF, pexpect.TIMEOUT],
                    timeout=3,
                )
                == 0
            )
            for count in (1, 2):
                child.sendcontrol("c")
                if child.expect([pexpect.EOF, pexpect.TIMEOUT], timeout=1) == 0:
                    result["interrupts_to_exit"] = count
                    break
            else:
                result["interrupts_to_exit"] = None
    finally:
        child.close(force=True)
    result.update(exit_status=child.exitstatus, signal=child.signalstatus)
    return result


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("modules", type=Path)
    cli.add_argument("bun", type=Path)
    cli.add_argument(
        "--host",
        type=Path,
        default=Path(__file__).parent / "host/target/release/ozma-js",
    )
    args = cli.parse_args()
    entry = (args.modules / "@github/copilot/index.js").resolve(strict=True)
    before = digest(entry)
    if before != "8d92a3f72ae19ed0cc0b18cd4e37bac0f4bf198f78fe9532f52482c4d7f482cf":
        cli.error("expected the pinned Copilot 0.0.369 JavaScript entry")
    results = {}
    for name, binary in [
        ("node", args.modules / "node-linux-x64/bin/node"),
        ("bun", args.bun),
        ("ozma", args.host),
    ]:
        with tempfile.TemporaryDirectory() as tmp:
            results[name] = probe(binary.resolve(strict=True), entry, Path(tmp))
    unchanged = before == digest(entry)
    print(
        json.dumps(
            {"entry_sha256": before, "unchanged": unchanged, "hosts": results}, indent=2
        )
    )
    if (
        not unchanged
        or not results["ozma"].get("libnode_mapped")
        or not all(
            r["confirmation"]
            and r["same_executable"]
            and r["resize_redrew_prompt"]
            and r["interrupts_to_exit"] == 2
            and r["exit_status"] == 0
            for r in results.values()
        )
    ):
        raise SystemExit(1)


if __name__ == "__main__":
    main()
