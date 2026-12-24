#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""Test-only minimal wire smoke worker using only the Python standard library.

This is NOT the pinned SDK Python runtime and claims no ABI 1.6 SDK Python
support. It exists to exercise real cross-language framing and credential
handling against the Rust host over a Unix socket in crate tests. Tokens are
synthetic fixtures; the response carries only redacted values and SHA-256
digests so no raw synthetic token is echoed back.
"""

import base64
import hashlib
import json
import os
import socket
import struct
import sys

REDACTED = "<redacted>"
MAX_FRAME = 65536


def recv_exact(sock, count):
    chunks = []
    remaining = count
    while remaining:
        data = sock.recv(remaining)
        if not data:
            raise EOFError
        chunks.append(data)
        remaining -= len(data)
    return b"".join(chunks)


def read_frame(sock):
    length = struct.unpack(">I", recv_exact(sock, 4))[0]
    if length < 1 or length > MAX_FRAME:
        raise ValueError("frame length out of bounds")
    return json.loads(recv_exact(sock, length).decode("utf-8"))


def send_frame(sock, value):
    body = json.dumps(value, separators=(",", ":"), ensure_ascii=False).encode("utf-8")
    if not 1 <= len(body) <= MAX_FRAME:
        raise ValueError("outbound frame length out of bounds")
    sock.sendall(struct.pack(">I", len(body)) + body)


def reply_ok(sock, request_id, value):
    send_frame(sock, {"protocol_version": 1, "request_id": request_id, "result": {"Ok": value}})


def redact_item(item):
    if not isinstance(item, dict):
        return REDACTED
    out = {}
    for key, value in item.items():
        if key in ("kind", "in", "name") and isinstance(value, str):
            out[key] = value
        elif key == "value" and isinstance(value, str):
            out[key] = REDACTED
            out["value_sha256"] = hashlib.sha256(value.encode("utf-8")).hexdigest()
        else:
            out[key] = REDACTED
    return out


def redact_context(context):
    if not isinstance(context, dict):
        return {"redacted": REDACTED}
    out = {}
    if "credential" in context:
        out["credential"] = redact_item(context["credential"])
    if "credentials" in context:
        items = context["credentials"]
        out["credentials"] = [redact_item(item) for item in items] if isinstance(items, list) else REDACTED
    return out


def main():
    socket_path = os.environ.pop("OZMA_CAPABILITY_SOCKET")
    launch_handle = os.environ.pop("OZMA_CAPABILITY_LAUNCH_HANDLE")
    offered_minor = int(os.environ.pop("OZMA_TEST_OFFER_MINOR", "6"))
    conn = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    conn.connect(socket_path)
    send_frame(
        conn,
        {
            "protocol_version": 1,
            "request_id": "hello-py-1",
            "operation": "hello",
            "payload": {
                "contract": {"major": 1, "minor": offered_minor},
                "launch_handle": launch_handle,
            },
        },
    )
    hello = read_frame(conn)
    result = hello.get("result", {})
    if "Ok" not in result:
        sys.stderr.write("hello refused\n")
        return 2
    negotiated = result["Ok"]["contract"]["minor"]
    while True:
        try:
            frame = read_frame(conn)
        except EOFError:
            return 0
        request_id = frame.get("request_id")
        operation = frame.get("operation")
        payload = frame.get("payload") or {}
        if operation == "lifecycle":
            phase = payload.get("phase")
            reply_ok(conn, request_id, {"healthy": True} if phase == "health" else {})
        elif operation == "http":
            observed = {
                "minor": negotiated,
                "context_redacted": redact_context(payload.get("context", {})),
                "forwarded_headers": payload.get("headers", []),
                "forwarded_query": payload.get("query", ""),
            }
            body = json.dumps(observed, separators=(",", ":"), ensure_ascii=False).encode("utf-8")
            reply_ok(
                conn,
                request_id,
                {
                    "status": 200,
                    "headers": [["content-type", "application/json"]],
                    "body_b64": base64.b64encode(body).decode("ascii"),
                },
            )
        else:
            send_frame(
                conn,
                {"protocol_version": 1, "request_id": request_id, "result": {"Err": "invalid_request"}},
            )


if __name__ == "__main__":
    raise SystemExit(main())
