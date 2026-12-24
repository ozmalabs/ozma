"""Independent compiler qualification and extra PSS pass, outside timed comparisons."""

import argparse
import json
import shutil
import subprocess
import tempfile
from pathlib import Path

from trials import HERE, REVISION, digest, execute, run, rust, stage


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    for name in ["repo", "esbuild", "claude"]:
        cli.add_argument("--" + name, required=True, type=lambda p: Path(p).resolve())
    args = cli.parse_args()
    baseline = json.loads((HERE.parent / "baseline.json").read_bytes())
    if (
        execute(["git", "rev-parse", "HEAD"], cwd=args.repo) != REVISION
        or execute(["git", "status", "--porcelain"], cwd=args.repo)
        or digest(args.claude.read_bytes()) != baseline["binary_sha256"]
    ):
        raise ValueError("unreviewed checkout or runner")
    builder = rust(
        "build", "hook-pack", Path(tempfile.gettempdir()) / "claude-acquire-build"
    )
    entries = [
        e
        for e in json.loads((HERE / "graph/report.json").read_bytes())["entries"]
        if e["eligible"]
    ]
    validation = json.loads((HERE / "validation.json").read_bytes())
    entries = [
        e
        for e in entries
        if all(v["exit"] == 0 for v in validation[e["mod"]]["checks"].values())
    ]
    canonical = sorted((e["mod"], e["entry"], sorted(e["files"])) for e in entries)
    pins = {"graph": digest(json.dumps(canonical).encode()), "outputs": {}}
    report = {"revision": REVISION, "profiles": {}, "negative": {}}
    with tempfile.TemporaryDirectory() as tmp:
        temp = Path(tmp)
        root = temp / "work"
        shutil.copytree(args.repo / "mods", root / "mods")
        env = {
            "HOME": tmp,
            "TMPDIR": tmp,
            "PATH": "/usr/bin:/bin",
            "LANG": "C.UTF-8",
            "CI": "true",
            "CLAUDE_CODE_ENABLE_FUNCTION_HOOKS": "1",
            "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1",
            "GIT_CONFIG_NOSYSTEM": "1",
        }
        diff = next(e for e in entries if e["mod"] == "diff")
        controls = {
            "disabled": {"eligible": False},
            "policy": {"mod": "sec-default"},
            "missing": {"files": [diff["entry"]]},
            "foreign": {"files": ["mods/telemetry/hooks/register.ts"]},
        }
        for name, change in controls.items():
            dest = temp / name
            proc = subprocess.run(
                [builder, root, args.esbuild, dest],
                input=json.dumps({**diff, **change}),
                text=True,
                capture_output=True,
                check=False,
            )
            if not proc.returncode or (dest / "entry.js").exists():
                raise ValueError("unexpected acceptance: " + name)
            report["negative"][name] = proc.stderr[:200]
        for entry in entries:
            name = entry["mod"]
            dest = temp / name
            info = json.loads(
                execute([builder, root, args.esbuild, dest], input=json.dumps(entry))
            )
            pins["outputs"][name] = info["sha256"]
            if validation[name]["entry"] != info["sha256"]:
                raise ValueError("validation drift")
            data = (dest / "entry.js").read_bytes()
            if digest(data) != info["sha256"]:
                raise ValueError("unexpected bytes")
            manifest = Path(entry["entry"]).parent / "hooks.json"
            report["profiles"][name] = {}
            for arm, content in [("original", None), ("packed", data)]:
                if content:
                    stage(root, entry["entry"], content)
                row = run(
                    [args.claude, "plugin", "test", f"mods/{name}/"],
                    root,
                    env,
                    sample=True,
                )
                cases = row.pop("cases")
                if (
                    row["exit"]
                    or {k: v[0] for k, v in cases.items()}
                    != baseline["identities"][name]
                ):
                    raise ValueError("parity failure: " + name)
                report["profiles"][name][arm] = {"passed": len(cases), **row}
            stage(root, entry["entry"], None)
            shutil.copyfile(args.repo / manifest, root / manifest)
            print(name, info, flush=True)
        for file in baseline["files"]:
            if (args.repo / file).read_bytes() != (root / file).read_bytes():
                raise ValueError("test drift")
    for name, data in [("pins", pins), ("qualification", report)]:
        (HERE / (name + ".json")).write_text(
            json.dumps(data, indent=2, sort_keys=True) + "\n"
        )


if __name__ == "__main__":
    main()
