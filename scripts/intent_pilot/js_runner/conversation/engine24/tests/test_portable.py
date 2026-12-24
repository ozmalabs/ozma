#!/usr/bin/env python3
"""End-to-end test for engine24/portable.sh in an extracted-tree layout.

Creates a private temporary tree containing host/ and conversation/engine24/
(so ../../host resolves within that tree), runs portable.sh with a new absolute
build directory, and checks the built host binary, pinned libnode runtime,
Rust/rustup preservation, cleanup and refusal safety. Only the test's own
temporary directory is removed; the caller's output directory test sentinels
are checked for preservation.
"""

import hashlib
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

ENGINE = Path(__file__).resolve().parent.parent
HOST = ENGINE.parent.parent / "host"
PORTABLE = ENGINE / "portable.sh"

LIBNODE_SHA256 = "60cdfb2098094ea576bcf87f2e9afe0245b06f4f64ef7b46c8bc43eb6ffc67f6"
PKG_SRI = "sha512-uXMoQ1c5qd5VRU+x77Dry6E822/efwG7FONR7F7IUycjB2Th2VpmedeVVPcM3puHUcTBCnSm9dVuw52omC2AJw=="
HEADERS_SHA256 = "322e0a27db9088093ab8347bdc8c7e0aaa21dc9ed548390bf06b394494c09267"


def expect(condition: bool, message: str) -> None:
    if not condition:
        raise AssertionError(message)


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for block in iter(lambda: handle.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def tree_hashes(root: Path) -> dict[str, str]:
    return {
        path.relative_to(root).as_posix(): sha256_file(path)
        for path in sorted(root.rglob("*"))
        if path.is_file()
    }


def run_command(command: list[str], cwd: Path, env: dict[str, str], timeout: float = 300) -> subprocess.CompletedProcess:
    return subprocess.run(
        command,
        cwd=str(cwd),
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        timeout=timeout,
    )


def main() -> int:
    expect(PORTABLE.is_file(), f"missing {PORTABLE}")
    portable_source = PORTABLE.read_text()
    expect("/tmp/opencode" not in portable_source, "portable.sh must not depend on /tmp/opencode")
    for pin in (PKG_SRI, LIBNODE_SHA256, HEADERS_SHA256, "24.22.1", "137"):
        expect(pin in portable_source, f"portable.sh missing verified pin: {pin}")

    tmp_root = Path(tempfile.mkdtemp(prefix="ozma-engine24-portable-test-"))
    try:
        tree = tmp_root / "ozma-js-preview"
        host_copy = tree / "host"
        shutil.copytree(
            HOST,
            host_copy,
            ignore=shutil.ignore_patterns("target", "results", "__pycache__", "*.pyc"),
        )
        engine_copy = tree / "conversation" / "engine24"
        engine_copy.mkdir(parents=True)
        shutil.copy2(PORTABLE, engine_copy / "portable.sh")
        portable = engine_copy / "portable.sh"
        expect(portable.is_file() and os.access(portable, os.X_OK), "copied portable.sh not executable")

        host_before = tree_hashes(host_copy)
        run_tmp = tmp_root / "run-tmp"
        run_tmp.mkdir()

        caller_home = tmp_root / "caller-home"
        caller_home.mkdir()
        base_env = dict(os.environ)
        base_env["TMPDIR"] = str(run_tmp)
        base_env["HOME"] = str(caller_home)

        # Negative validation tests: must refuse before downloads/temp creation,
        # and must not delete or alter existing content.
        def expect_refused(label: str, args: list[str]) -> None:
            proc = run_command([str(portable), *args], cwd=tree, env=base_env, timeout=30)
            expect(proc.returncode != 0, f"{label}: expected refusal, got exit 0: {proc.stdout}")

        expect_refused("missing argument", [])
        expect_refused("relative path", ["relative-out"])
        expect_refused("extra argument", [str(tmp_root / "extra-out"), "extra"])
        expect(not (tmp_root / "extra-out").exists(), "extra-out should not be created")
        expect_refused("missing parent", [str(tmp_root / "missing-parent" / "out")])
        expect(not (tmp_root / "missing-parent").exists(), "missing parent should not be created")

        existing_file = tmp_root / "existing-file"
        existing_file.write_text("keep-file\n")
        expect_refused("existing file", [str(existing_file)])
        expect(existing_file.read_text() == "keep-file\n", "existing file was altered")

        nonempty = tmp_root / "nonempty-dir"
        nonempty.mkdir()
        (nonempty / "sentinel.txt").write_text("keep-nonempty\n")
        (nonempty / ".hidden").write_text("keep-hidden\n")
        nonempty_before = tree_hashes(nonempty)
        expect_refused("non-empty directory", [str(nonempty)])
        expect(tree_hashes(nonempty) == nonempty_before, "non-empty directory was modified/deleted")
        expect(not (nonempty / "ozma-js").exists(), "binary written into refused directory")

        symlink_target = tmp_root / "symlink-target"
        symlink_target.mkdir()
        (symlink_target / "keep.txt").write_text("keep-symlink-target\n")
        symlink_out = tmp_root / "symlink-out"
        symlink_out.symlink_to(symlink_target)
        expect_refused("symlink path", [str(symlink_out)])
        expect(symlink_out.is_symlink(), "symlink was removed")
        expect((symlink_target / "keep.txt").read_text() == "keep-symlink-target\n", "symlink target altered")
        expect(not (symlink_target / "ozma-js").exists(), "binary written through refused symlink")

        expect(list(run_tmp.iterdir()) == [], "refused runs created temporary work")

        # Main build: extracted-tree layout, fresh absolute output path, private
        # caller HOME, explicit rustup homes preserved from the caller toolchain.
        real_home = Path(os.environ.get("HOME", ""))
        rustup_home = os.environ.get("RUSTUP_HOME") or (
            str(real_home / ".rustup") if (real_home / ".rustup").is_dir() else ""
        )
        cargo_home = os.environ.get("CARGO_HOME") or (
            str(real_home / ".cargo") if (real_home / ".cargo").is_dir() else ""
        )
        build_env = dict(base_env)
        expect(bool(rustup_home) or bool(os.environ.get("RUSTUP_HOME")), "test cannot locate rustup home")
        if rustup_home:
            build_env["RUSTUP_HOME"] = rustup_home
        if cargo_home:
            build_env["CARGO_HOME"] = cargo_home

        out = tmp_root / "new-build-dir"
        expect(not out.exists(), "output directory already exists before build")
        start = __import__("time").monotonic()
        result = run_command([str(portable), str(out)], cwd=tree, env=build_env, timeout=300)
        elapsed = __import__("time").monotonic() - start
        expect(
            result.returncode == 0,
            f"portable build failed (exit {result.returncode}):\nSTDOUT:\n{result.stdout}\nSTDERR:\n{result.stderr}",
        )

        # Private temp work cleaned; caller HOME and copied host sources unchanged.
        expect(list(run_tmp.iterdir()) == [], f"temporary work not cleaned: {list(run_tmp.iterdir())}")
        expect(list(caller_home.iterdir()) == [], "caller HOME was written")
        expect(tree_hashes(host_copy) == host_before, "copied host sources were modified")

        binary = out / "ozma-js"
        libnode = out / "libnode24" / "libnode.so.137"
        expect(binary.is_file() and os.access(binary, os.X_OK), "missing executable ozma-js")
        expect(libnode.is_file(), "missing libnode24/libnode.so.137")
        expect(sha256_file(libnode) == LIBNODE_SHA256, "output libnode hash mismatch")
        for name in ("LICENSE", "SCRIPTC_LICENSE", "THIRD_PARTY_NOTICES", "manifest.json", "package.json"):
            expect((out / "libnode24" / name).is_file(), f"missing libnode24/{name}")
        expect(sorted(p.name for p in out.iterdir()) == ["libnode24", "ozma-js"], "unexpected output entries")

        # Runtime works after private temp removal and from an unrelated cwd,
        # without LD_LIBRARY_PATH, using a credential-free minimal environment.
        run_home = tmp_root / "run-home"
        run_home.mkdir()
        runtime_env = {
            "HOME": str(run_home),
            "TMPDIR": str(run_tmp),
            "PATH": "/usr/bin:/bin",
            "LANG": "C.UTF-8",
        }
        version = run_command([str(binary), "--version"], cwd=tree, env=runtime_env, timeout=30)
        expect(version.returncode == 0 and version.stdout.strip() == "v24.22.1", f"unexpected version: {version.stdout!r} {version.stderr!r}")
        probe = run_command(
            [str(binary), "-e", 'process.stdout.write(process.versions.node + " " + process.versions.modules + " " + process.execPath)'],
            cwd=tree,
            env=runtime_env,
            timeout=30,
        )
        expect(probe.returncode == 0, f"runtime probe failed: {probe.stderr}")
        expect(
            probe.stdout == f"24.22.1 137 {binary.resolve()}",
            f"unexpected runtime probe: {probe.stdout!r}",
        )
        expect(list(run_tmp.iterdir()) == [], "runtime probe used temp files")
        expect(list(run_home.iterdir()) == [], "runtime probe wrote HOME")

        ldd = shutil.which("ldd")
        if ldd:
            loaded = run_command([ldd, str(binary)], cwd=tree, env=runtime_env, timeout=30)
            expect(loaded.returncode == 0, f"ldd failed: {loaded.stderr}")
            expected_line = f"libnode.so.137 => {libnode.resolve()}"
            expect(expected_line in loaded.stdout, f"libnode not resolved from output: {loaded.stdout}")
            expect("/tmp/opencode" not in loaded.stdout, "ldd references /tmp/opencode")
            expect("ozma-engine24-portable." not in loaded.stdout, "ldd references private temp work")

        readelf = shutil.which("readelf")
        if readelf:
            dynamic = run_command([readelf, "-d", str(binary)], cwd=tree, env=runtime_env, timeout=30)
            expect(dynamic.returncode == 0, f"readelf failed: {dynamic.stderr}")
            runpath = f"Library runpath: [{(out / 'libnode24').resolve()}]"
            expect(runpath in dynamic.stdout, f"unexpected RUNPATH: {dynamic.stdout}")
            expect("libnode.so.137" in dynamic.stdout, "host not linked to libnode.so.137")

        expect(sha256_file(binary) != "", "binary empty")
        print(
            f"PASS: portable.sh extracted-tree test in {elapsed:.1f}s; "
            f"built {binary} (v24.22.1, ABI 137, libnode {LIBNODE_SHA256[:12]})"
        )
        return 0
    finally:
        if tmp_root.name.startswith("ozma-engine24-portable-test-"):
            shutil.rmtree(tmp_root, ignore_errors=True)


if __name__ == "__main__":
    try:
        sys.exit(main())
    except Exception as exc:
        print(f"FAIL: {type(exc).__name__}: {exc}", file=sys.stderr)
        sys.exit(1)
