# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Fail-closed HID forwarding tests.

HID must never send plaintext. Without an authenticated encrypted session the
event is dropped, counted, and (rate-limited) logged.
"""
import logging
import os
import sys
from pathlib import Path
from types import SimpleNamespace

import pytest

sys.path.insert(0, str(Path(__file__).parent.parent.parent.parent / "controller"))
pytestmark = pytest.mark.unit


class FakeSocket:
    def __init__(self) -> None:
        self.sent: list[tuple[bytes, tuple[str, int]]] = []

    def sendto(self, data: bytes, addr: tuple[str, int]) -> None:
        self.sent.append((data, addr))


class FakeState:
    def __init__(self, node) -> None:
        self._node = node
        self.active_node_id = node.id if node else None

    def get_active_node(self):
        return self._node


class FakeSessionManager:
    def __init__(self, session=None) -> None:
        self._session = session
        self.lookups: list[str] = []

    def get_session(self, node_id: str):
        self.lookups.append(node_id)
        return self._session


def make_node():
    return SimpleNamespace(
        id="node-1", host="127.0.0.1", port=7331,
        vnc_host=None, vnc_port=None,
    )


def make_forwarder(session_manager):
    from config import Config
    from hid import HIDForwarder

    state = FakeState(make_node())
    forwarder = HIDForwarder(Config(), state, session_manager=session_manager)
    sock = FakeSocket()
    forwarder._sock.close()
    forwarder._sock = sock
    return forwarder, sock


class TestHIDFailClosed:
    def test_no_session_sends_nothing_and_counts_drop(self, caplog):
        from transport import PKT_KEYBOARD

        forwarder, sock = make_forwarder(FakeSessionManager(session=None))

        with caplog.at_level(logging.WARNING, logger="ozma.hid"):
            assert forwarder._send_udp(PKT_KEYBOARD, b"\x02\x00\x04\x00\x00\x00\x00\x00") is False

        assert sock.sent == []
        assert forwarder.dropped_unauthenticated == 1
        status = forwarder.status()
        assert status["encrypted_session_required"] is True
        assert status["dropped_unauthenticated"] == 1
        assert status["last_drop_reason"] == "no_session"
        assert status["last_drop_node_id"] == "node-1"
        assert "authenticated encrypted session is required" in caplog.text

    def test_no_session_manager_sends_nothing_and_counts_drop(self):
        from transport import PKT_KEYBOARD

        forwarder, sock = make_forwarder(None)

        assert forwarder._send_udp(PKT_KEYBOARD, b"keystroke") is False
        assert sock.sent == []
        assert forwarder.dropped_unauthenticated == 1

    def test_no_active_node_sends_nothing_and_counts_drop(self):
        from config import Config
        from hid import HIDForwarder
        from transport import PKT_KEYBOARD

        forwarder = HIDForwarder(Config(), FakeState(None),
                                 session_manager=FakeSessionManager())
        sock = FakeSocket()
        forwarder._sock.close()
        forwarder._sock = sock

        assert forwarder._send_udp(PKT_KEYBOARD, b"keystroke") is False
        assert sock.sent == []
        assert forwarder.dropped_unauthenticated == 1

    def test_session_encrypts_and_sends(self):
        from transport import PKT_KEYBOARD, SessionState

        key = os.urandom(32)
        nonce_seed = os.urandom(16)
        session = SessionState(
            node_id="node-1",
            session_id=os.urandom(16),
            send_key=key,
            recv_key=key,
            nonce_seed=nonce_seed,
        )
        forwarder, sock = make_forwarder(FakeSessionManager(session=session))
        payload = b"\x02\x00\x04\x00\x00\x00\x00\x00"

        assert forwarder._send_udp(PKT_KEYBOARD, payload) is True

        assert forwarder.dropped_unauthenticated == 0
        assert len(sock.sent) == 1
        packet, addr = sock.sent[0]
        assert addr == ("127.0.0.1", 7331)
        # Wire format is AEAD, not type||payload.
        assert packet[:2] == bytes([0x01, PKT_KEYBOARD])
        assert packet != bytes([PKT_KEYBOARD]) + payload
        assert session.decrypt(packet) == (PKT_KEYBOARD, payload)

    def test_drops_are_counted_but_warning_is_rate_limited(self, caplog):
        from transport import PKT_KEYBOARD

        forwarder, sock = make_forwarder(FakeSessionManager(session=None))

        with caplog.at_level(logging.WARNING, logger="ozma.hid"):
            for _ in range(5):
                forwarder._send_udp(PKT_KEYBOARD, b"keystroke")

        assert sock.sent == []
        assert forwarder.dropped_unauthenticated == 5
        assert caplog.text.count("HID event dropped") == 1
