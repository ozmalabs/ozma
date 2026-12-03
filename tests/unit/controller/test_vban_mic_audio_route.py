# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Regression for mic VBAN on PipeWire-backed VM nodes."""

import sys
from pathlib import Path
from types import SimpleNamespace

_CONTROLLER_DIR = Path(__file__).resolve().parents[3] / "controller"
if str(_CONTROLLER_DIR) not in sys.path:
    sys.path.insert(0, str(_CONTROLLER_DIR))

from audio import _mic_vban_endpoint  # noqa: E402


def test_pipewire_node_with_mic_vban_port_is_a_sender_destination() -> None:
    node = SimpleNamespace(audio_type="pipewire", host="192.0.2.40", mic_vban_port=6982)
    assert _mic_vban_endpoint(node) == ("192.0.2.40", 6982)


def test_mic_vban_endpoint_requires_advertised_valid_port_and_host() -> None:
    assert _mic_vban_endpoint(SimpleNamespace(audio_type="pipewire", host="192.0.2.40", mic_vban_port=None)) is None
    assert _mic_vban_endpoint(SimpleNamespace(audio_type="pipewire", host="", mic_vban_port=6982)) is None
    assert _mic_vban_endpoint(SimpleNamespace(audio_type="pipewire", host="192.0.2.40", mic_vban_port=0)) is None
