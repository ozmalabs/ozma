"""Exercise a live Copilot terminal with generated code responses and no tools."""

import argparse
import json
import tempfile
import threading
import uuid
from pathlib import Path

import pexpect
import psutil
from context import Model, ThreadingHTTPServer, memory


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    binary = cli.add_mutually_exclusive_group(required=True)
    binary.add_argument("--copilot", type=Path)
    binary.add_argument("--claude", type=Path)
    cli.add_argument("--no-stream", action="store_true")
    cli.add_argument("--resume", action="store_true")
    cli.add_argument("--settle", type=float, default=0.35)
    cli.add_argument("--turns", type=int, default=80)
    cli.add_argument("--lines", type=int, default=250)
    cli.add_argument("--output", type=Path, required=True)
    args = cli.parse_args()
    with (
        ThreadingHTTPServer(("127.0.0.1", 0), Model) as server,
        tempfile.TemporaryDirectory() as tmp,
    ):
        server.history = []
        server.marker_sets = []
        server.reply = "OK"
        threading.Thread(target=server.serve_forever, daemon=True).start()
        root = Path(tmp) / "work"
        root.mkdir()
        env = {
            "HOME": tmp,
            "TMPDIR": tmp,
            "PATH": "/usr/bin:/bin",
            "TERM": "xterm-256color",
            "LANG": "C.UTF-8",
            "COPILOT_PROVIDER_BASE_URL": f"http://127.0.0.1:{server.server_port}",
            "COPILOT_PROVIDER_TYPE": "anthropic",
            "COPILOT_PROVIDER_API_KEY": "local-fixture",
            "COPILOT_MODEL": "claude-sonnet-4-6",
            "COPILOT_PROVIDER_MAX_PROMPT_TOKENS": "1000000",
            "COPILOT_PROVIDER_MAX_OUTPUT_TOKENS": "32000",
            "HTTPS_PROXY": "http://127.0.0.1:1",
            "HTTP_PROXY": "http://127.0.0.1:1",
            "NO_PROXY": "localhost,127.0.0.1",
        }
        options = [
            "--disable-builtin-mcps",
            "--disable-client-telemetry",
            "--no-auto-update",
            "--model",
            "claude-sonnet-4-6",
        ]
        if args.no_stream:
            options += ["--stream", "off"]
        if args.claude:
            env.update(
                ANTHROPIC_BASE_URL=env["COPILOT_PROVIDER_BASE_URL"],
                ANTHROPIC_API_KEY="local-fixture",
                CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC="1",
            )
            (Path(tmp) / ".claude.json").write_text(
                '{"hasCompletedOnboarding":true,"theme":"dark"}'
            )
            options = ["--model", "claude-sonnet-4-6", "--tools", ""]
        if args.resume:
            if args.claude:
                cli.error("resume trial is for Copilot")
            session_id = str(uuid.uuid4())
            options += ["--session-id", session_id]
        child = pexpect.spawn(
            str((args.copilot or args.claude).resolve()),
            options,
            env=env,
            cwd=str(root),
            dimensions=(40, 120),
            maxread=65536,
        )
        proc = psutil.Process(child.pid)
        rows = []
        try:
            if args.claude:
                child.expect(r"folder\?", timeout=10)
                child.expect(pexpect.TIMEOUT, timeout=0.8)
                child.send("\x1b[B")
                child.expect(pexpect.TIMEOUT, timeout=0.3)
                child.send("\r")
                child.expect("local-fixture", timeout=10)
                child.expect(pexpect.TIMEOUT, timeout=0.5)
                child.send("\x1b[A")
                child.expect(pexpect.TIMEOUT, timeout=0.3)
            else:
                child.expect("Confirm folder trust", timeout=10)
            child.send("\r")  # Empty disposable directory, session only.
            child.expect(pexpect.TIMEOUT, timeout=1)
            child.delaybeforesend = 0.02
            for i in range(args.turns + 1):
                end = f"ENDREPLY{i:04d}"
                server.reply = (
                    "```ts\n"
                    + "".join(
                        f'const record_{i}_{j} = {{name:"sample", count:{j * 13}}};\n'
                        for j in range(args.lines)
                    )
                    + "```\n"
                    if i
                    else ""
                ) + end
                child.send(f"CTXMARK_{i:04d} generate a sample")
                child.send("\r")
                child.expect(end, timeout=30)
                child.expect(pexpect.TIMEOUT, timeout=args.settle)
                latest = server.history[-1]
                row = {
                    "turn": i,
                    "markers": latest[2],
                    "bytes": latest[0],
                    "response_bytes": len(server.reply),
                    **memory(proc),
                }
                rows.append(row)
                if i % 100 == 0 or i == args.turns:
                    print(row, flush=True)
                    args.output.with_suffix(".partial").write_text(
                        json.dumps(
                            {"rows": rows, "lines": args.lines, "settle": args.settle}
                        )
                    )
                if row["Pss"] > 1600000:
                    break
            child.expect(pexpect.TIMEOUT, timeout=10)
            result = {
                "host": "claude" if args.claude else "copilot",
                "no_stream": args.no_stream,
                "rows": rows,
                "idle_10s": memory(proc),
                "lines": args.lines,
                "settle": args.settle,
                "terminal": [40, 120],
            }
            args.output.write_text(json.dumps(result, indent=2) + "\n")
            if args.resume:
                before = server.marker_sets[-1]
                child.send("/exit")
                child.send("\r")
                child.expect(pexpect.EOF, timeout=15)
                child.close()
                child = pexpect.spawn(
                    str(args.copilot.resolve()),
                    [*options[:-2], "--resume", session_id],
                    env=env,
                    cwd=str(root),
                    dimensions=(40, 120),
                    maxread=65536,
                )
                proc = psutil.Process(child.pid)
                if (
                    child.expect(["Confirm folder trust", pexpect.TIMEOUT], timeout=3)
                    == 0
                ):
                    child.send("\r")
                child.expect(pexpect.TIMEOUT, timeout=3)
                result["restored"] = memory(proc)
                server.reply = "RESUMED_OK"
                child.send("CTXMARK_resume report")
                child.send("\r")
                child.expect("RESUMED_OK", timeout=30)
                child.expect(pexpect.TIMEOUT, timeout=10)
                result["resume_request"] = server.history[-1]
                after = server.marker_sets[-1]
                result["recent_markers"] = {
                    "before": len(before),
                    "after": len(after),
                    "retained": len(before & after),
                }
                if not before or not before.issubset(after):
                    raise ValueError("lost recent markers")
                result["resume_idle"] = memory(proc)
                print(
                    result["idle_10s"], result["resume_request"], result["resume_idle"]
                )
            args.output.write_text(json.dumps(result, indent=2) + "\n")
            args.output.with_suffix(".partial").unlink(missing_ok=True)
        finally:
            child.close(force=True)
            server.shutdown()


if __name__ == "__main__":
    main()
