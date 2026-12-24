#!/usr/bin/env python3
"""Test bridge around the unmodified W6 fixture in ../../fixture.py.

Prints one JSON line with the ephemeral port, then answers JSON command lines:
  "requests" -> JSON array of recorded request targets
  "quit"     -> exit
"""
import json
import sys
import threading
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT))
import fixture  # noqa: E402


def main():
    server = fixture.make_server(0)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    print(json.dumps({"port": server.server_address[1]}), flush=True)
    for line in sys.stdin:
        command = line.strip()
        if command == "requests":
            with server._requests_lock:
                print(json.dumps(list(server.requests)), flush=True)
        elif command == "quit":
            break
    server.shutdown()
    server.server_close()


if __name__ == "__main__":
    main()
