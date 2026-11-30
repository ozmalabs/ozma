# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Standalone unit tests for ozmalib pure-Python modules (connect, metrics, capture)."""

from __future__ import annotations

import asyncio
import importlib.util
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import AsyncMock, patch

import pytest

from ozmalib import __version__
from ozmalib.capture import ScreenCaptureBackend
from ozmalib.connect import CONNECT_API_BASE, ConnectionState, NodeConnectClient
from ozmalib.metrics import (
    MetricsRegistry,
    collect_connection_metrics,
    collect_soft,
    counter,
    escape_label_value,
    format_labels,
    gauge,
    histogram,
    info,
)


def test_package_boundary_no_ozma_host_imports() -> None:
    """Nothing inside ozmalib/py/ozmalib may import ozma host packages."""
    forbidden = ("controller", "agent", "node", "softnode", "ozagia")
    pkg_dir = Path(__file__).resolve().parent.parent / "ozmalib"
    for py_file in pkg_dir.rglob("*.py"):
        text = py_file.read_text()
        for line in text.splitlines():
            stripped = line.strip()
            if stripped.startswith(("import ", "from ")):
                for mod in forbidden:
                    assert not stripped.startswith((f"import {mod}", f"from {mod}")), (
                        f"{py_file} imports forbidden module {mod!r}: {stripped}"
                    )


def test_version_exported() -> None:
    assert __version__ == "0.1.0"


# ── connect ────────────────────────────────────────────────────────────────


def test_connection_state_to_dict_and_prometheus() -> None:
    state = ConnectionState(
        controller_rtt_ms=12.34,
        controller_packet_loss=0.0125,
        controller_jitter_ms=1.56,
        relay_rtt_ms=25.0,
        relay_connected=True,
        relay_ip="10.0.0.2",
        connect_rtt_ms=30.0,
        connect_reachable=True,
        uptime_s=120.4,
        hid_packets_received=42,
        hid_packets_per_second=7.5,
    )
    d = state.to_dict()
    assert d["controller_rtt_ms"] == 12.3
    assert d["controller_packet_loss"] == 0.013
    assert d["relay_connected"] is True
    assert d["hid_packets_received"] == 42

    prom = state.to_prometheus(node_id="desk-1")
    assert 'ozma_node_controller_rtt_ms{node="desk-1"} 12.3' in prom
    assert 'ozma_node_relay_connected{node="desk-1"} 1' in prom
    assert 'ozma_node_hid_packets_total{node="desk-1"} 42' in prom


def test_node_connect_client_defaults() -> None:
    client = NodeConnectClient(node_id="n1", node_type="soft")
    assert CONNECT_API_BASE.startswith("https://")
    assert client._node_id == "n1"
    assert client._node_type == "soft"
    assert isinstance(client.state, ConnectionState)


# ── metrics ────────────────────────────────────────────────────────────────


def test_metric_formatters_and_escaping() -> None:
    assert escape_label_value('a"b\\c\nd') == 'a\\"b\\\\c\\nd'
    assert format_labels({"node": 'n"1', "ok": "yes"}) == 'node="n\\"1",ok="yes"'

    g_text = gauge("test_g", "Help g", 3.5, 'node="a"')
    assert "# HELP test_g Help g\n# TYPE test_g gauge\ntest_g{node=\"a\"} 3.5\n" == g_text

    c_text = counter("test_c", "Help c", 10, {"node": "a"})
    assert "# TYPE test_c counter\ntest_c{node=\"a\"} 10\n" in c_text

    i_text = info("test_i", "Help i", 'node="a",ver="1"')
    assert "# TYPE test_i gauge\ntest_i{node=\"a\",ver=\"1\"} 1\n" in i_text

    h_text = histogram("req_s", "Latency", [(0.1, 2), (0.5, 4), ("+Inf", 5)], 5, 1.2, 'node="a"')
    assert "# TYPE req_s histogram" in h_text
    assert 'req_s_bucket{node="a",le="0.1"} 2' in h_text
    assert 'req_s_bucket{node="a",le="+Inf"} 5' in h_text
    assert "req_s_sum{node=\"a\"} 1.2" in h_text
    assert "req_s_count{node=\"a\"} 5" in h_text


def test_metrics_registry() -> None:
    reg = MetricsRegistry()
    reg.set_gauge("ozma_temp", 42.5, help_text="Temp C", labels={"node": "n1"})
    reg.inc_counter("ozma_reqs", 2, help_text="Requests", labels={"node": "n1"})
    reg.inc_counter("ozma_reqs", 3, labels={"node": "n1"})
    reg.observe_histogram("ozma_lat", 0.05, help_text="Lat", labels={"node": "n1"}, buckets=(0.01, 0.1))
    reg.observe_histogram("ozma_lat", 0.20, labels={"node": "n1"})

    rendered = reg.render()
    assert 'ozma_temp{node="n1"} 42.5' in rendered
    assert 'ozma_reqs{node="n1"} 5' in rendered
    assert 'ozma_lat_bucket{node="n1",le="0.01"} 0' in rendered
    assert 'ozma_lat_bucket{node="n1",le="0.1"} 1' in rendered
    assert 'ozma_lat_bucket{node="n1",le="+Inf"} 2' in rendered
    assert 'ozma_lat_count{node="n1"} 2' in rendered

    with pytest.raises(ValueError):
        reg.inc_counter("ozma_temp", 1)


def test_collect_connection_metrics_and_soft() -> None:
    fake_client = SimpleNamespace(
        state=ConnectionState(
            controller_rtt_ms=5.0,
            controller_packet_loss=0.0,
            controller_jitter_ms=0.5,
            relay_rtt_ms=10.0,
            relay_connected=True,
            connect_reachable=True,
            hid_packets_received=100,
            hid_packets_per_second=20.0,
        )
    )
    conn_text = collect_connection_metrics(fake_client, 'node="s1"')
    assert 'ozma_node_controller_rtt_ms{node="s1"} 5.0' in conn_text
    assert 'ozma_node_hid_packets_total{node="s1"} 100' in conn_text

    soft_text = collect_soft(
        "s1",
        connect_client=fake_client,
        qmp_connected=True,
        vm_status="running",
        extra_collectors=[lambda lb: gauge("ozma_custom_extra", "Extra", 7, lb)],
    )
    assert 'ozma_node_qmp_connected{node="s1"} 1' in soft_text
    assert 'ozma_node_vm_running{node="s1"} 1' in soft_text
    assert 'ozma_custom_extra{node="s1"} 7' in soft_text


# ── capture ────────────────────────────────────────────────────────────────


def test_capture_build_cmds_and_to_dict(tmp_path: Path) -> None:
    cap = ScreenCaptureBackend(
        output_dir=str(tmp_path / "cap"),
        width=1280,
        height=720,
        fps=30,
        hls_time=2,
        hls_list_size=6,
        crf=24,
        startup_probe_delay=0.0,
        backends=("x11grab",),
    )
    assert not cap.active
    assert cap.backend == ""
    assert cap.stream_path == str(tmp_path / "cap" / "stream.m3u8")
    assert cap.to_dict() == {
        "active": False,
        "backend": "",
        "resolution": "1280x720",
        "fps": 30,
        "stream_path": None,
    }
    cmd = cap._build_hls_cmd(["-f", "x11grab", "-i", ":0"], scale=False)
    assert "-hls_time" in cmd and "2" in cmd
    assert "-crf" in cmd and "24" in cmd
    assert cap._backend_allowed("x11grab")
    assert not cap._backend_allowed("pipewire")


def test_capture_start_without_ffmpeg(tmp_path: Path) -> None:
    cap = ScreenCaptureBackend(output_dir=str(tmp_path / "cap"), startup_probe_delay=0.0)
    with patch("ozmalib.capture.shutil.which", return_value=None):
        ok = asyncio.run(cap.start())
    assert ok is False


def test_capture_start_mocked_x11grab(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    cap = ScreenCaptureBackend(
        output_dir=str(tmp_path / "cap"),
        startup_probe_delay=0.0,
        backends=("x11grab",),
    )
    monkeypatch.setenv("DISPLAY", ":99")

    fake_proc = SimpleNamespace(returncode=None, stderr=None, terminate=lambda: None, wait=AsyncMock())

    with (
        patch("ozmalib.capture.platform.system", return_value="Linux"),
        patch("ozmalib.capture.shutil.which", return_value="/usr/bin/ffmpeg"),
        patch("ozmalib.capture.asyncio.create_subprocess_exec", AsyncMock(return_value=fake_proc)),
    ):
        async def _run() -> bool:
            ok = await cap.start()
            assert ok is True
            assert cap.active is True
            assert cap.backend == "x11grab"
            assert cap.to_dict()["stream_path"] == cap.stream_path
            await cap.stop()
            assert cap.active is False
            return ok

        assert asyncio.run(_run()) is True
