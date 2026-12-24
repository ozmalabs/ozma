"""Replay the pinned public workflow with graph-selected, verified entry packs."""

import argparse
import json
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path
from statistics import median
from time import perf_counter

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
from run import REVISION, digest, run


def timed(start):
    return round((perf_counter() - start) * 1000, 3)


def stage(root, key, data):
    folder = (root / key).parent
    manifest = folder / "hooks.json"
    packed = folder / "packed.js"
    spec = json.loads(manifest.read_bytes())
    if spec["modules"] not in (["./register.ts"], ["./packed.js"]):
        raise ValueError("unexpected hook manifest")
    if data is None:
        packed.unlink(missing_ok=True)
        spec["modules"] = ["./register.ts"]
    else:
        packed.write_bytes(data)
        spec["modules"] = ["./packed.js"]
    manifest.write_text(json.dumps(spec, indent=2) + "\n")


def execute(cmd, **kwargs):
    return subprocess.check_output(cmd, text=True, **kwargs).strip()


def rust(crate, name, target):
    subprocess.run(
        [
            "cargo",
            "build",
            "--offline",
            "--locked",
            "--release",
            "--manifest-path",
            HERE / crate / "Cargo.toml",
            "--target-dir",
            target,
        ],
        check=True,
    )
    return target / "release" / name


def request(proc, payload):
    proc.stdin.write(json.dumps(payload) + "\n")
    proc.stdin.flush()
    result = json.loads(proc.stdout.readline())
    if not result["ok"]:
        raise ValueError(str(result)[:500])
    return result


def acquire(entries, root, exe, builder, store, temp, cache, cold, held=None):
    start = perf_counter()
    proc = held or subprocess.Popen(
        [store, cache], text=True, stdin=subprocess.PIPE, stdout=subprocess.PIPE
    )
    builds = {}
    artifacts = {}
    recipe = "entry/1:" + digest(builder.read_bytes()) + ":" + digest(exe.read_bytes())
    try:
        for entry in entries:
            name = entry["mod"]
            files = sorted(set(entry["files"]) | {f"mods/{name}/hooks/hooks.json"})
            spec = {
                "root": str(root),
                "app": name,
                "entry": entry["entry"],
                "files": files,
                "recipe": recipe,
            }
            reply = request(proc, dict(spec, op="lookup"))
            if reply["hit"] == cold:
                raise ValueError(f"unexpected cache state: {name}")
            if cold:
                out = temp / name
                builds[name] = json.loads(
                    execute([builder, root, exe, out], input=json.dumps(entry))
                )
                reply = request(
                    proc, dict(spec, op="install", artifact=str(out / "entry.js"))
                )
            data = Path(reply["path"]).read_bytes()
            if digest(data) != entry["pin"]:
                raise ValueError("artifact drift before staging")
            artifacts[entry["entry"]] = data
    except BaseException:
        proc.kill()
        proc.wait()
        raise
    return proc, artifacts, builds, timed(start)


def stop(proc):
    proc.stdin.close()
    if proc.wait(timeout=10):
        raise RuntimeError("catalog failure")


def benchmark(args, temp, base, builder, store, place):
    root = temp / "work"
    shutil.copytree(args.repo / "mods", root / "mods")
    env = {
        "HOME": str(temp),
        "TMPDIR": str(temp),
        "PATH": "/usr/bin:/bin",
        "LANG": "C.UTF-8",
        "CI": "true",
        "CLAUDE_CODE_ENABLE_FUNCTION_HOOKS": "1",
        "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1",
        "GIT_CONFIG_NOSYSTEM": "1",
    }
    if execute([args.tsc, "--version"], cwd=root, env=env) != base["typescript"]:
        raise ValueError("compiler drift")
    execute([args.tsc, "-p", "mods/tsconfig.json"], cwd=root, env=env)
    if execute([args.esbuild, "--version"]) != "0.25.12":
        raise ValueError("unexpected bundler")
    graph = HERE / "graph/report.json"
    pins = json.loads((HERE / "pins.json").read_bytes())
    entries = [
        e
        for e in json.loads(graph.read_bytes())["entries"]
        if e["eligible"] and e["mod"] in pins["outputs"]
    ]
    canonical = sorted((e["mod"], e["entry"], sorted(e["files"])) for e in entries)
    if digest(json.dumps(canonical).encode()) != pins["graph"]:
        raise ValueError("graph closure drift")
    if sorted(e["mod"] for e in entries) != sorted(pins["outputs"]):
        raise ValueError("candidate coverage drift")
    for entry in entries:
        entry["pin"] = pins["outputs"][entry["mod"]]
    original = {e["entry"]: None for e in entries}
    inputs = (entries, root, args.esbuild, builder, store, temp, temp / "cache")
    proc, artifacts, builds, cold = acquire(*inputs, cold=True)
    stop(proc)
    diff_entry = next(e for e in entries if e["mod"] == "diff")
    single = temp / "single"
    single.mkdir()
    single_inputs = (
        [diff_entry],
        root,
        args.esbuild,
        builder,
        store,
        single,
        single / "cache",
    )
    proc, _, _, diff_cold = acquire(*single_inputs, cold=True)
    stop(proc)
    proc, _, _, diff_restart = acquire(*single_inputs, cold=False)
    diff_warm = [acquire(*single_inputs, cold=False, held=proc)[3] for _ in range(5)]
    stop(proc)
    proc, _, _, restart = acquire(*inputs, cold=False)
    try:
        warm = [acquire(*inputs, cold=False, held=proc)[3] for _ in range(5)]
    finally:
        if proc.poll() is None:
            stop(proc)
    arms = {
        "original": original,
        "diff": {
            **original,
            "mods/diff/hooks/register.ts": artifacts["mods/diff/hooks/register.ts"],
        },
        "auto": artifacts,
    }
    result = {
        "revision": REVISION,
        "binary_sha256": base["binary_sha256"],
        "identity_sha256": base["identity_sha256"],
        "graph": pins["graph"],
        "builds": builds,
        "cold_ms": cold,
        "restart_ms": restart,
        "warm_ms": warm,
        "diff_cost_ms": {
            "cold": diff_cold,
            "restart": diff_restart,
            "warm": median(diff_warm),
        },
        "pairs": [],
    }
    print(
        {k: result[k] for k in ["cold_ms", "restart_ms", "warm_ms", "builds"]},
        flush=True,
    )
    # Each arm appears first, second and third equally often over all permutations.
    orders = [
        ("original", "diff", "auto"),
        ("auto", "diff", "original"),
        ("diff", "auto", "original"),
        ("original", "auto", "diff"),
        ("auto", "original", "diff"),
        ("diff", "original", "auto"),
    ]
    for order in orders:
        trial = {}
        for arm in order:
            start = perf_counter()
            for key, data in arms[arm].items():
                stage(root, key, data)
            stage_ms = timed(start)
            rows = {}
            for mod in sorted(base["identities"]):
                row = run([args.claude, "plugin", "test", f"mods/{mod}/"], root, env)
                cases = row.pop("cases")
                if (
                    row["exit"]
                    or {k: v[0] for k, v in cases.items()} != base["identities"][mod]
                ):
                    raise ValueError(f"outcome drift: {arm}/{mod}")
                rows[mod] = {"passed": len(cases), **row}
            trial[arm] = {
                "mods": rows,
                "stage_ms": stage_ms,
                **{
                    k: round(sum(r[k] for r in rows.values()), 4)
                    for k in ("passed", "cpu_s", "wall_s")
                },
            }
            for file in base["files"]:
                if (args.repo / file).read_bytes() != (root / file).read_bytes():
                    raise ValueError("test drift")
        result["pairs"].append(trial)
        args.output.with_suffix(".partial").write_text(
            json.dumps(result, indent=2) + "\n"
        )
        print({k: v["wall_s"] for k, v in trial.items()}, flush=True)
    for key in original:
        stage(root, key, None)
        manifest = Path(key).parent / "hooks.json"
        shutil.copyfile(args.repo / manifest, root / manifest)
    if {
        str(f.relative_to(root)): digest(f.read_bytes())
        for f in root.rglob("*")
        if f.is_file()
    } != {
        str(f.relative_to(args.repo)): digest(f.read_bytes())
        for f in (args.repo / "mods").rglob("*")
        if f.is_file()
    }:
        raise ValueError("tree drift")
    result["selection"] = {}
    for label, cost in [("cold", cold), ("restart", restart), ("warm", median(warm))]:
        candidates = [
            {
                "name": arm,
                "qualified": True,
                "wall_ms": [p[arm]["wall_s"] * 1000 for p in result["pairs"]],
                "bridge_ms": median(p[arm]["stage_ms"] for p in result["pairs"]),
                "acquire_ms": {
                    "auto": cost,
                    "diff": result["diff_cost_ms"][label],
                    "original": 0,
                }[arm],
            }
            for arm in arms
        ]
        result["selection"][label] = json.loads(
            execute(
                [place], input=json.dumps({"sessions": 1, "candidates": candidates})
            )
        )
    return result


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    for name in ["repo", "tsc", "claude", "esbuild"]:
        cli.add_argument("--" + name, type=lambda x: Path(x).resolve(), required=True)
    cli.add_argument("--output", type=Path, default=HERE / "report.json")
    args = cli.parse_args()
    base = json.loads((HERE.parent / "baseline.json").read_bytes())
    if (
        execute(["git", "rev-parse", "HEAD"], cwd=args.repo) != REVISION
        or execute(["git", "status", "--porcelain"], cwd=args.repo)
        or digest(args.claude.read_bytes()) != base["binary_sha256"]
    ):
        raise ValueError("source or CLI drift")
    target = Path(tempfile.gettempdir()) / "claude-acquire-build"
    builder = rust("build", "hook-pack", target)
    store = rust("store", "pack-store", target)
    place = rust("place", "pack-place", target)
    with tempfile.TemporaryDirectory() as tmp:
        result = benchmark(args, Path(tmp), base, builder, store, place)
    args.output.write_text(json.dumps(result, indent=2) + "\n")
    args.output.with_suffix(".partial").unlink(missing_ok=True)


if __name__ == "__main__":
    main()
