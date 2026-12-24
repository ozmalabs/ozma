"""Exercise CLI plugin validation against both approved module layouts."""

import argparse
import json
import shutil
import subprocess
import tempfile
from pathlib import Path

from trials import HERE, REVISION, digest, execute, rust, stage


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    for name in ["repo", "claude", "esbuild"]:
        cli.add_argument("--" + name, required=True, type=lambda p: Path(p).resolve())
    args = cli.parse_args()
    if execute(["git", "rev-parse", "HEAD"], cwd=args.repo) != REVISION or execute(
        ["git", "status", "--porcelain"], cwd=args.repo
    ):
        raise ValueError("unreviewed source")
    builder = rust(
        "build", "hook-pack", Path(tempfile.gettempdir()) / "claude-acquire-build"
    )
    result = {}
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp) / "work"
        env = {
            "HOME": tmp,
            "TMPDIR": tmp,
            "PATH": "/usr/bin:/bin",
            "CI": "true",
            "LANG": "C.UTF-8",
            "CLAUDE_CODE_ENABLE_FUNCTION_HOOKS": "1",
            "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1",
        }
        for name in ["agents-md", "diff", "easel", "telemetry"]:
            folder = Path("mods") / name
            shutil.copytree(args.repo / folder, root / folder)
            hooks = root / folder / "hooks"
            spec = {
                "entry": str(folder / "hooks/register.ts"),
                "mod": name,
                "eligible": True,
                "files": [str(p.relative_to(root)) for p in hooks.rglob("*.ts*")],
            }
            dest = Path(tmp) / name
            entry = json.loads(
                execute([builder, root, args.esbuild, dest], input=json.dumps(spec))
            )
            rows = {}
            for arm in ["original", "packed"]:
                if arm == "packed":
                    stage(root, spec["entry"], (dest / "entry.js").read_bytes())
                proc = subprocess.run(
                    [args.claude, "plugin", "validate", folder],
                    cwd=root,
                    env=env,
                    capture_output=True,
                    timeout=60,
                    check=False,
                )
                text = (proc.stdout + proc.stderr).decode().replace(str(root), ".")
                rows[arm] = {
                    "exit": proc.returncode,
                    "log_sha256": digest(text.encode()),
                    "typescript_diagnostics": text.count("error TS"),
                    "summary": text[:740] if proc.returncode else text[-280:],
                }
                print(name, arm, proc.returncode, text[-180:])
            result[name] = {"entry": entry["sha256"], "checks": rows}
    (HERE / "validation.json").write_text(json.dumps(result, indent=2) + "\n")
    if any(
        row["exit"] != int(name == "telemetry")
        for name, r in result.items()
        for row in r["checks"].values()
    ):
        raise SystemExit(1)


if __name__ == "__main__":
    main()
