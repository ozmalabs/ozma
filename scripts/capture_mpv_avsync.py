#!/usr/bin/env python3
"""Capture a virtual display frame and sample mpv's A/V sync estimate."""

import json
import math
import socket
import subprocess
import sys
import time


def main() -> int:
    if len(sys.argv) not in {3, 4}:
        raise SystemExit("Usage: capture_mpv_avsync.py SOCKET FRAME [display|mpv]")
    socket_path, frame_path = sys.argv[1:3]
    capture_mode = sys.argv[3] if len(sys.argv) == 4 else "display"
    if capture_mode not in {"display", "mpv"}:
        raise SystemExit("Frame capture mode must be 'display' or 'mpv'.")
    sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    sock.settimeout(1)
    deadline = time.monotonic() + 5
    while True:
        try:
            sock.connect(socket_path)
            break
        except (FileNotFoundError, ConnectionRefusedError):
            if time.monotonic() >= deadline:
                raise SystemExit("Could not connect to mpv IPC for A/V timing readback.")
            time.sleep(0.02)

    buffer = b""
    request_id = 0

    def command(args: list[str]) -> dict:
        nonlocal buffer, request_id
        request_id += 1
        current_id = request_id
        payload = {"command": args, "request_id": current_id}
        sock.sendall((json.dumps(payload) + "\n").encode())
        while True:
            while b"\n" in buffer:
                line, buffer = buffer.split(b"\n", 1)
                response = json.loads(line)
                if response.get("request_id") == current_id:
                    return response
            buffer += sock.recv(65536)

    def get_property(name: str) -> dict:
        return command(["get_property", name])

    started = time.monotonic()
    sync_values: list[float] = []
    captured_frame = False
    try:
        while time.monotonic() - started < 4.8:
            elapsed = time.monotonic() - started
            if elapsed >= 1.5 and not captured_frame:
                if capture_mode == "mpv":
                    response = command(["screenshot-to-file", frame_path, "video"])
                    if response.get("error") != "success":
                        raise SystemExit(f"mpv screenshot command failed: {response}")
                else:
                    subprocess.run(["import", "-window", "root", frame_path], check=True)
                captured_frame = True
            response = get_property("avsync")
            if response.get("error") == "success" and isinstance(response.get("data"), (int, float)):
                value = float(response["data"])
                if math.isfinite(value):
                    sync_values.append(value)
            time.sleep(0.08)
    finally:
        sock.close()

    if not captured_frame or not sync_values:
        raise SystemExit("Playback did not provide a frame and usable A/V sync observations.")
    sync_values.sort()
    p95 = sync_values[min(len(sync_values) - 1, math.ceil(len(sync_values) * 0.95) - 1)]
    print(
        f"mpv avsync: samples={len(sync_values)} min={min(sync_values):.4f}s "
        f"p95={p95:.4f}s max={max(sync_values):.4f}s"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
