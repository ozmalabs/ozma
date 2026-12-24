"""Paired real CLI peak-PSS and worker-count experiment on Linux."""

import argparse
import json
import os
import shutil
import tempfile
from pathlib import Path
from statistics import median

from trials import HERE, REVISION, digest, execute, run, rust, stage


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    for key in ["repo", "claude", "esbuild"]:
        cli.add_argument("--" + key, required=True, type=lambda x: Path(x).resolve())
    args = cli.parse_args()
    base = json.loads((HERE.parent / "baseline.json").read_bytes())
    if (
        digest(args.claude.read_bytes()) != base["binary_sha256"]
        or execute(["git", "rev-parse", "HEAD"], cwd=args.repo) != REVISION
        or execute(["git", "status", "--porcelain"], cwd=args.repo)
    ):
        raise ValueError("unexpected source or CLI")
    builder = rust(
        "build", "hook-pack", Path(tempfile.gettempdir()) / "claude-acquire-build"
    )
    pins = json.loads((HERE / "pins.json").read_bytes())["outputs"]
    cpus = sorted(os.sched_getaffinity(0))
    arms = ["original", "auto", "auto-2"]
    result = {"revision": REVISION, "cpus": cpus, "pins": pins, "runs": []}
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
        entries = {}
        for e in json.loads((HERE / "graph/report.json").read_bytes())["entries"]:
            if e["mod"] not in pins or not e["eligible"]:
                continue
            dest = temp / e["mod"]
            execute([builder, root, args.esbuild, dest], input=json.dumps(e))
            data = (dest / "entry.js").read_bytes()
            if digest(data) != pins[e["mod"]]:
                raise ValueError("entry drift")
            entries[e["entry"]] = data
        if len(entries) != len(pins):
            raise ValueError("coverage drift")
        for i in range(3):
            for label in arms[i:] + arms[:i]:
                for key, data in entries.items():
                    stage(root, key, None if label == "original" else data)
                    if label == "original":
                        manifest = Path(key).parent / "hooks.json"
                        shutil.copyfile(args.repo / manifest, root / manifest)
                prefix = (
                    ["taskset", "-c", ",".join(map(str, cpus[:2]))]
                    if label == "auto-2"
                    else []
                )
                rows = {}
                for mod in sorted(base["identities"]):
                    row = run(
                        [*prefix, args.claude, "plugin", "test", f"mods/{mod}/"],
                        root,
                        env,
                        sample=True,
                    )
                    cases = row.pop("cases")
                    if (
                        row["exit"]
                        or {k: v[0] for k, v in cases.items()}
                        != base["identities"][mod]
                    ):
                        raise ValueError("test drift: " + mod)
                    rows[mod] = {**row, "passed": len(cases)}
                trial = {
                    "arm": label,
                    "pass": i,
                    "mods": rows,
                    "wall_s": round(sum(r["wall_s"] for r in rows.values()), 4),
                    "peak_kib": max(r["peak_tree_pss_kib"] for r in rows.values()),
                    "processes": max(r["max_processes"] for r in rows.values()),
                }
                print(
                    label,
                    trial["peak_kib"],
                    trial["processes"],
                    trial["wall_s"],
                    flush=True,
                )
                result["runs"].append(trial)
        for key in base["files"]:
            if (args.repo / key).read_bytes() != (root / key).read_bytes():
                raise ValueError("test bytes changed")
    result["medians"] = {
        label: {
            key: median(r[key] for r in result["runs"] if r["arm"] == label)
            for key in ["peak_kib", "processes", "wall_s"]
        }
        for label in arms
    }
    print(result["medians"])
    (HERE / "footprint.json").write_text(json.dumps(result, indent=2) + "\n")


if __name__ == "__main__":
    main()
