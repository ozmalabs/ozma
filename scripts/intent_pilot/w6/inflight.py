"""Exercise disable at a server-confirmed dispatch boundary on both real views."""

import json
import select
import subprocess
import sys
from pathlib import Path
from threading import Event, Thread

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
from fixture import FixtureHandler, FixtureServer


def trial(mode, action):
    dispatched, release = Event(), Event()
    first = "/history?channel=a"
    target = {
        "a": first,
        "older": first + "&cursor=older",
        "events": "/events?channel=a&after=0",
        "b": "/history?channel=b",
    }[action]

    class HeldResponse(FixtureHandler):
        def _json(self, status, payload):
            if self.path == target:
                dispatched.set()
                if not release.wait(5):
                    return
            try:
                super()._json(status, payload)
            except (BrokenPipeError, ConnectionResetError):
                pass  # cancellation can close the socket

        def do_POST(self):
            self.server.record("POST")
            self.send_error(405)

    with FixtureServer(("127.0.0.1", 0), HeldResponse) as server:
        thread = Thread(target=server.serve_forever, args=(0.02,), daemon=True)
        thread.start()
        command = [
            HERE / "view/target/release/w6-view",
            "--port",
            str(server.server_port),
            "--mode",
            mode,
        ]
        with subprocess.Popen(
            command, stdin=subprocess.PIPE, stdout=subprocess.PIPE, bufsize=0
        ) as child:

            def send(name):
                child.stdin.write((json.dumps({"action": name}) + "\n").encode())

            def receive():
                if not select.select([child.stdout], [], [], 6)[0]:
                    raise TimeoutError((mode, action))
                return json.loads(child.stdout.readline())

            try:
                if action != "a":
                    send("a")
                    if not receive()["ok"]:
                        raise RuntimeError("initial read failed")
                send(action)
                if not dispatched.wait(4):
                    raise RuntimeError("request never reached fixture")
                send("disable")
                # Give the input reader a chance to observe disable before the
                # server finishes. No assumption that cancellation undoes a GET.
                early = bool(select.select([child.stdout], [], [], 0.15)[0])
                release.set()
                replies = [receive(), receive()]
                send("a")
                denied = receive()
                send("quit")
                child.wait(timeout=4)
            finally:
                release.set()
                if child.poll() is None:
                    child.kill()
                server.shutdown()
                thread.join()
        return {
            "mode": mode,
            "pending": action,
            "early_reply": early,
            "cleared": all(
                "snapshot" in r and r["snapshot"] is None for r in [*replies, denied]
            ),
            "disabled": denied["ok"] is False,
            "exact_requests": server.requests
            == ([] if action == "a" else [first]) + [target],
            "clean_exit": child.returncode == 0,
        }


if __name__ == "__main__":
    rows = [
        trial(mode, action)
        for mode in ("native", "package")
        for action in ("a", "older", "events", "b")
    ]
    passed = all(
        r["cleared"] and r["disabled"] and r["exact_requests"] and r["clean_exit"]
        for r in rows
    )
    print(json.dumps({"cases": rows, "passed": passed}, indent=2))
    sys.exit(int(not passed))
