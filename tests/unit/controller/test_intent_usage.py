from io import BytesIO
from types import SimpleNamespace
from unittest.mock import patch

import pytest
from controller.device_metrics import MetricsCollector, _usage_sample
from controller.intent_status import node_status, usage_summary


def test_filter_and_pair_ram_counters():
    assert (
        _usage_sample(
            {
                "cpu_usage": True,
                "gpu_usage": float("nan"),
                "ram_total": 0,
                "ram_used": 0,
            }
        )
        == {}
    )
    assert (
        _usage_sample(
            {"cpu_usage": -1, "gpu_usage": 101, "ram_total": 12, "ram_used": 13}
        )
        == {}
    )
    assert _usage_sample(
        {"cpu_usage": 0, "gpu_usage": 100, "ram_total": 12, "ram_used": 9}
    ) == {"cpu_usage": 0, "gpu_usage": 100, "ram_usage": 75, "ram_remaining_bytes": 3}


def test_remaining_memory_uses_paired_samples():
    node = SimpleNamespace(id="desk", last_seen=990)
    samples = [
        (t, _usage_sample({"ram_total": total, "ram_used": used}))
        for t, total, used in [(945, 40, 15), (960, 32, 16), (997, 24, 14)]
    ]
    metrics = SimpleNamespace(node_usage=lambda _: samples)
    with patch("time.monotonic", return_value=1000):
        assert node_status(node, None, metrics)["remaining_memory"] == {
            "median_bytes": 16,
            "samples": 3,
            "latest_age_s": 3,
        }
        samples.pop()
        assert node_status(node, None, metrics)["remaining_memory"] is None


def test_usage_windows_are_independent():
    samples = [
        (t, {"cpu_usage": v})
        for t, v in [(881, 20), (920, 40), (940, 30), (941, 86), (987, 95), (999, 0)]
    ]
    samples.extend([(1000, {"gpu_usage": 100}), (1001, {"ram_usage": 100})])
    result = usage_summary(samples, 1000)
    assert result["cpu_usage"]["elevated"]
    assert result["cpu_usage"]["median_pct"] == 86
    assert result["cpu_usage"]["previous_pct"] == 30
    assert result["gpu_usage"]["median_pct"] is None
    assert not result["gpu_usage"]["elevated"]
    assert "ram_usage" not in result
    assert usage_summary(samples, 1022) == {}


@pytest.mark.asyncio
async def test_poll_only_and_endpoint_isolation():
    node = SimpleNamespace(
        id="desk", host="localhost", api_port=7382, owner_id="alice", last_seen=1
    )
    collector = MetricsCollector(SimpleNamespace(nodes={"desk": node}))
    collector.push("desk", {"cpu_usage": 99})
    assert not collector.node_usage(node)
    with (
        patch.object(collector, "_node_headers", return_value={}),
        patch(
            "urllib.request.urlopen",
            return_value=BytesIO(b'{"cpu_usage": 42, "ram_used": 3, "unrelated": 6}'),
        ),
    ):
        await collector._collect_node(node)
    collector.push("desk", {"cpu_usage": 100, "ram_total": 4})
    report = node_status(node, None, collector)["node_usage"]
    assert list(report) == ["cpu_usage"]
    assert report["cpu_usage"]["latest_pct"] == 42
    node.owner_id = "bob"
    assert not collector.node_usage(node)
    node.owner_id = "alice"
    node.host = "other"
    assert not collector.node_usage(node)
