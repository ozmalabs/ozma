"""One live CLI session, synthetic history, loopback-only model endpoint."""

import argparse
import json
import os
import queue
import re
import subprocess
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

import psutil


class Model(BaseHTTPRequestHandler):
    def log_message(self, *_args):
        pass

    def do_POST(self):
        body = self.rfile.read(int(self.headers["Content-Length"]))
        payload = json.loads(body)
        messages = payload.get("messages", [])
        markers = body.count(b"CTXMARK_")
        if hasattr(self.server, "marker_sets"):
            self.server.marker_sets.append(set(re.findall(rb"CTXMARK_[0-9]{4}", body)))
        self.server.history.append((len(body), len(messages), markers))
        tokens = max(1, len(body) // 4)
        model = payload.get("model", "claude-sonnet-4-6")
        reply = self.server.reply if markers else "OK"
        usage = {"input_tokens": tokens, "output_tokens": max(2, len(reply) // 4)}
        answer = {
            "id": "msg_" + str(len(self.server.history)),
            "type": "message",
            "role": "assistant",
            "model": model,
            "content": [{"type": "text", "text": reply}],
            "stop_reason": "end_turn",
            "stop_sequence": None,
            "usage": usage,
        }
        if "count_tokens" in self.path:
            data = json.dumps({"input_tokens": tokens}).encode()
            kind = "application/json"
        elif payload.get("stream"):
            events = [
                {
                    "type": "message_start",
                    "message": {**answer, "content": [], "stop_reason": None},
                },
                {
                    "type": "content_block_start",
                    "index": 0,
                    "content_block": {"type": "text", "text": ""},
                },
                *[
                    {
                        "type": "content_block_delta",
                        "index": 0,
                        "delta": {"type": "text_delta", "text": reply[i : i + 96]},
                    }
                    for i in range(0, len(reply), 96)
                ],
                {"type": "content_block_stop", "index": 0},
                {
                    "type": "message_delta",
                    "delta": {"stop_reason": "end_turn", "stop_sequence": None},
                    "usage": {"output_tokens": usage["output_tokens"]},
                },
                {"type": "message_stop"},
            ]
            data = "".join(
                "event: " + v["type"] + "\ndata: " + json.dumps(v) + "\n\n"
                for v in events
            ).encode()
            kind = "text/event-stream"
        else:
            kind = "application/json"
            data = json.dumps(answer).encode()
        self.send_response(200)
        self.send_header("Content-Type", kind)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


def memory(root):
    procs = [root, *root.children(recursive=True)]
    rows = [
        dict(
            l.split(":", 1)
            for l in Path(f"/proc/{p.pid}/smaps_rollup").read_text().splitlines()[1:]
        )
        for p in procs
    ]
    return {
        "processes": len(rows),
        **{
            k: sum(int(r[k].split()[0]) for r in rows)
            for k in ["Pss", "Pss_Anon", "Pss_File", "Rss"]
        },
    }


def session(binary, kind, server, args, home):
    model = "claude-sonnet-4-6"
    endpoint = f"http://127.0.0.1:{server.server_port}"
    env = {
        "HOME": home,
        "TMPDIR": home,
        "PATH": "/usr/bin:/bin",
        "LANG": "C.UTF-8",
        "NO_PROXY": "localhost,127.0.0.1",
        "HTTPS_PROXY": "http://127.0.0.1:1",
        "HTTP_PROXY": "http://127.0.0.1:1",
    }
    if kind == "claude":
        env.update(
            ANTHROPIC_BASE_URL=endpoint,
            ANTHROPIC_API_KEY="local-fixture",
            CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC="1",
        )
        cmd = [
            binary,
            "-p",
            "--verbose",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--tools",
            "",
            "--model",
            model,
        ]
    else:
        env.update(
            COPILOT_PROVIDER_BASE_URL=endpoint,
            COPILOT_PROVIDER_TYPE="anthropic",
            COPILOT_PROVIDER_API_KEY="local-fixture",
            COPILOT_MODEL=model,
        )
        if args.large:
            env["COPILOT_PROVIDER_MAX_PROMPT_TOKENS"] = "1000000"
        if args.lines:
            env["COPILOT_PROVIDER_MAX_OUTPUT_TOKENS"] = "32000"
        cmd = [
            binary,
            "--acp",
            "--disable-builtin-mcps",
            "--disable-client-telemetry",
            "--no-auto-update",
            "--model",
            model,
        ]
    with (
        tempfile.TemporaryFile() as err,
        subprocess.Popen(
            cmd,
            cwd=home,
            env=env,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=err,
            start_new_session=True,
        ) as proc,
    ):
        root = psutil.Process(proc.pid)
        output = queue.Queue()

        def collect():
            for line in proc.stdout:
                output.put(line)
            output.put(None)

        threading.Thread(target=collect, daemon=True).start()

        def send(obj):
            proc.stdin.write(json.dumps(obj).encode() + b"\n")
            proc.stdin.flush()

        def receive():
            line = output.get(timeout=30)
            if not line:
                raise RuntimeError("unexpected exit")
            return json.loads(line)

        def rpc(number, method, params):
            send({"jsonrpc": "2.0", "id": number, "method": method, "params": params})
            while True:
                msg = receive()
                if msg.get("id") == number:
                    if "error" in msg:
                        raise RuntimeError(str(msg["error"])[:350])
                    return msg["result"]

        try:
            if kind == "copilot":
                rpc(1, "initialize", {"protocolVersion": 1, "clientCapabilities": {}})
                ident = rpc(2, "session/new", {"cwd": home, "mcpServers": []})[
                    "sessionId"
                ]
            rows = []
            for turn in range(args.turns + 1):
                text = (
                    "Reply OK"
                    if not turn
                    else f"CTXMARK_{turn:05d}\n"
                    + "".join(
                        f"const value_{turn}_{j} = {j * 7919}; // generated data for the local fixture\n"
                        for j in range(args.size // 50 + 3)
                    )[: args.size]
                )
                if args.lines:
                    text = f"CTXMARK_{turn:04d} generate a sample"
                    server.reply = (
                        "```ts\n"
                        + "".join(
                            f'const record_{turn}_{j} = {{name:"sample", count:{j * 13}}};\n'
                            for j in range(args.lines)
                        )
                        + "```\n"
                        if turn
                        else ""
                    ) + f"ENDREPLY{turn:04d}"
                start = len(server.history)
                if kind == "copilot":
                    result = rpc(
                        turn + 3,
                        "session/prompt",
                        {
                            "sessionId": ident,
                            "prompt": [{"type": "text", "text": text}],
                        },
                    )
                    if result["stopReason"] != "end_turn":
                        raise RuntimeError(result)
                else:
                    send({"type": "user", "message": {"role": "user", "content": text}})
                    while True:
                        msg = receive()
                        if msg.get("type") == "result":
                            if msg.get("is_error") or msg.get("result", "").strip() != (
                                "OK"
                                if not turn and not args.lines
                                else server.reply.strip()
                            ):
                                raise RuntimeError(str(msg.get("result"))[:250])
                            break
                recent = server.history[start:]
                if not recent:
                    raise RuntimeError("no model request")
                length, count, markers = max(recent, key=lambda r: r[0])
                row = {
                    "turn": turn,
                    "request_bytes": length,
                    "messages": count,
                    "markers": markers,
                    "requests": len(recent),
                    **memory(root),
                }
                if args.lines:
                    time.sleep(0.35)
                    row["settled"] = memory(root)
                    if turn % 20 == 0:
                        print(kind, turn, markers, row["settled"]["Pss"], flush=True)
                elif turn in (0, 1, args.turns) or turn % 8 == 0:
                    time.sleep(0.5)
                    row["settled"] = memory(root)
                    print(kind, row, flush=True)
                rows.append(row)
            result = {
                "host": kind,
                "rows": rows,
                "max_pss_kib": max(r["Pss"] for r in rows),
            }
            for pause, total in [(2, 2), (8, 10)]:
                time.sleep(pause)
                result["idle_" + str(total) + "s"] = memory(root)
            return result
        finally:
            if proc.poll() is None:
                os.killpg(proc.pid, 15)
                try:
                    proc.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    os.killpg(proc.pid, 9)
            if not server.history:
                err.seek(0)
                print(err.read()[-350:])


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--claude", type=Path)
    cli.add_argument("--copilot", type=Path)
    cli.add_argument("--turns", type=int, default=48)
    cli.add_argument("--size", type=int, default=12288)
    cli.add_argument("--large", action="store_true")
    cli.add_argument("--reply", type=int, default=2)
    cli.add_argument("--lines", type=int, default=0)
    cli.add_argument("--output", type=Path, required=True)
    args = cli.parse_args()
    result = {
        "size": args.size,
        "turns": args.turns,
        "reply": args.reply,
        "large": args.large,
        "lines": args.lines,
        "sessions": [],
    }
    with ThreadingHTTPServer(("127.0.0.1", 0), Model) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        server.reply = (
            'OK\n```ts\nconst result = { count: 123, label: "rendered" };\n```\n'
            * args.reply
        )[: args.reply]
        for kind in ["claude", "copilot"]:
            binary = getattr(args, kind)
            if binary:
                server.history = []
                with tempfile.TemporaryDirectory() as home:
                    result["sessions"].append(
                        session(binary.resolve(), kind, server, args, home)
                    )
                    args.output.write_text(json.dumps(result, indent=2) + "\n")
        server.shutdown()


if __name__ == "__main__":
    main()
