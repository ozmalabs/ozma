"""Compare the original loader with and without the J11 Rust path adapter."""

import argparse
import json
import os
import shutil
import subprocess
import sys
import threading
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
sys.path.insert(0, str(ROOT / "session/newer"))
import probe


def require(value, name):
    if not value:
        raise RuntimeError(name)


def trial(args, enabled):
    seen, release = threading.Event(), threading.Event()
    with (
        probe.disposable() as (tmp, home, work),
        probe.model_server(
            reply="OZMA_RESULT_17",
            release_event=release,
            on_request=lambda _: seen.set(),
        ) as server,
    ):
        env = probe.child_env(
            tmp,
            home,
            {
                "COPILOT_PROVIDER_BASE_URL": f"http://127.0.0.1:{server.server_port}",
                "COPILOT_PROVIDER_TYPE": "anthropic",
                "COPILOT_MODEL": probe.MODEL,
                "OZMA_JS_ATTRIBUTION": "1",
                "NODE_OPTIONS": "--require="
                + json.dumps(str(HERE / "attribution/observer.cjs")),
            },
        )
        cmd = [
            args.selector,
            "--host",
            args.host,
            "--addon",
            args.addon,
            "--preload",
            args.preload,
            "--stats",
        ]
        if not enabled:
            cmd.append("--disable")
        cmd.extend(
            [
                args.package / "npm-loader.js",
                "-p",
                "Reply with the local test marker",
                "--disable-builtin-mcps",
                "--no-auto-update",
                "--model",
                probe.MODEL,
            ]
        )
        with subprocess.Popen(
            cmd,
            cwd=work,
            env=env,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        ) as child:
            try:
                require(seen.wait(30), "provider timeout")
                pids = probe.process_tree(child.pid)
                require(
                    pids
                    and all(
                        os.path.samefile(f"/proc/{pid}/exe", args.host) for pid in pids
                    ),
                    "unexpected executable",
                )
                maps = [Path(f"/proc/{pid}/maps").read_text() for pid in pids]
                require(
                    all("libnode.so.137" in m for m in maps),
                    "expected embedded Node 24",
                )
                require(
                    any(str(args.addon.resolve()) in m for m in maps) == enabled,
                    "addon mapping",
                )
                release.set()
                stdout, stderr = child.communicate(timeout=30)
            finally:
                release.set()
                if child.poll() is None:
                    child.kill()
        require(
            child.returncode == 0 and stdout.count(b"OZMA_RESULT_17") == 1,
            "reply mismatch",
        )
        require(len(server.requests) == 1, "unexpected model request count")
        request = server.requests[0]
        require(
            request["method"] == "POST"
            and request["path"] == "/v1/messages"
            and request["stream"]
            and not request["auth_headers"],
            "provider contract",
        )

        def records(marker):
            return [
                json.loads(line[len(marker) :])
                for line in stderr.splitlines()
                if line.startswith(marker)
            ]

        choices = records(b"OZMA_JS_SELECTION ")
        require(
            len(choices) == 1 and choices[0]["selected"] == enabled,
            "selection mismatch",
        )
        stats = records(b"OZMA_JS_STATS ")
        observations = records(b"OZMA_JS_OBSERVER_STATS ")
        native = sum(r["native_calls"] for r in stats)
        require(
            native == sum(r["dispatch_probe_calls"] for r in observations),
            "missing attribution",
        )
        payload = sum(r["immediate_app_js_calls"] for r in observations)
        require(
            (payload > 0 if enabled else not stats and not observations),
            "direct app attribution",
        )
        return {
            "selected": enabled,
            "processes_at_request": len(pids),
            "requests": 1,
            "stats_records": len(stats),
            "native_calls": native,
            "app_calls": payload,
            "index_calls": sum(r["immediate_index_js_calls"] for r in observations),
            "exit": child.returncode,
            "response_marker_count": 1,
        }


def main():
    if "--in-netns" not in sys.argv:
        unshare = shutil.which("unshare")
        require(unshare, "unshare required")
        os.execv(
            unshare,
            [unshare, "-Urn", sys.executable, __file__, "--in-netns", *sys.argv[1:]],
        )
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--in-netns", action="store_true", help=argparse.SUPPRESS)
    cli.add_argument("--host", type=Path, required=True)
    cli.add_argument("--package", type=Path, default=probe.DEFAULT_PACKAGE)
    cli.add_argument(
        "--selector", type=Path, default=HERE / "profile/target/release/ozma-chat-run"
    )
    cli.add_argument("--preload", type=Path, default=ROOT / "dispatch/preload.cjs")
    cli.add_argument(
        "--addon",
        type=Path,
        default=ROOT / "dispatch/target/release/libozma_dispatch.so",
    )
    args = cli.parse_args()
    for key, path in vars(args).items():
        if isinstance(path, Path):
            setattr(args, key, path.resolve(strict=True))
    spec = json.loads((HERE / "acceptance.json").read_text())
    network = probe.enforce_network_policy()
    for name, digest in spec["required_file_sha256"].items():
        require(
            probe.sha256_file(args.package / name) == digest, "wrong pinned application"
        )
    before = probe.tree_digest(args.package)
    arms = [trial(args, enabled) for enabled in (False, True)]
    require(before == probe.tree_digest(args.package), "source changed")
    print(
        json.dumps(
            {
                "network": network,
                "tree_sha256": before[0],
                "files": before[1],
                "unchanged": True,
                "arms": arms,
            },
            indent=2,
        )
    )


if __name__ == "__main__":
    main()
