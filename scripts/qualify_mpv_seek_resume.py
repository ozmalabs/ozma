#!/usr/bin/env python3
"""Verify seek, pause, and resume against a running mpv IPC endpoint."""

import json
import socket
import sys
import time


def main() -> None:
    seek_target = float(sys.argv[2]) if len(sys.argv) > 2 else 5.0
    if seek_target <= 1.0:
        raise SystemExit("The seek target must be greater than one second.")
    sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    sock.settimeout(2)
    deadline = time.monotonic() + 8
    while True:
        try:
            sock.connect(sys.argv[1])
            break
        except (FileNotFoundError, ConnectionRefusedError):
            if time.monotonic() >= deadline:
                raise SystemExit("Could not connect to mpv for seek/resume qualification.")
            time.sleep(0.02)

    stream = sock.makefile("rwb", buffering=0)
    request_id = 0

    def request(command: list[object]) -> dict:
        nonlocal request_id
        request_id += 1
        stream.write((json.dumps({"command": command, "request_id": request_id}) + "\n").encode())
        while True:
            response = json.loads(stream.readline())
            if response.get("request_id") == request_id:
                if response.get("error") == "property unavailable" and command[0] == "get_property":
                    return response
                if response.get("error") != "success":
                    raise SystemExit(f"mpv IPC command failed: {response}")
                return response

    def property_value(name: str):
        return request(["get_property", name]).get("data")

    started = time.monotonic()
    start_position = None
    while time.monotonic() - started < 3:
        start_position = property_value("time-pos")
        if isinstance(start_position, (int, float)) and start_position >= 0.5:
            break
        time.sleep(0.05)
    if not isinstance(start_position, (int, float)) or start_position < 0.5:
        raise SystemExit(f"mpv did not advance before seek: {start_position}")

    request(["seek", seek_target, "absolute+exact"])
    seek_deadline = time.monotonic() + 20
    seek_position = None
    while time.monotonic() < seek_deadline:
        seek_position = property_value("time-pos")
        if isinstance(seek_position, (int, float)) and seek_position >= seek_target - 0.1:
            break
        time.sleep(0.05)
    if not isinstance(seek_position, (int, float)) or not seek_target - 0.1 <= seek_position <= seek_target + 0.3:
        raise SystemExit(f"mpv direct seek did not reach {seek_target:.2f} seconds: {seek_position}")

    request(["set_property", "pause", True])
    if property_value("pause") is not True:
        raise SystemExit("mpv did not enter pause after the direct seek.")
    time.sleep(0.25)
    paused_position = property_value("time-pos")
    if abs(paused_position - seek_position) > 0.2:
        raise SystemExit(f"mpv position moved while paused: {paused_position} vs {seek_position}")
    request(["set_property", "pause", False])
    resume_deadline = time.monotonic() + 25
    resumed_position = paused_position
    while time.monotonic() < resume_deadline:
        resumed_position = property_value("time-pos")
        if isinstance(resumed_position, (int, float)) and resumed_position >= seek_target + 0.5:
            break
        time.sleep(0.05)
    if not isinstance(resumed_position, (int, float)) or resumed_position < seek_target + 0.5:
        raise SystemExit(f"mpv did not resume after direct seek: {resumed_position}")
    print(
        f"mpv direct playback controls: start={start_position:.2f}s, seek={seek_position:.2f}s, "
        f"paused={paused_position:.2f}s, resumed={resumed_position:.2f}s",
    )
    time.sleep(5)
    request(["quit"])
    sock.close()


if __name__ == "__main__":
    main()
