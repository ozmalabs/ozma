from __future__ import annotations

import os
from types import SimpleNamespace
from unittest.mock import AsyncMock, Mock

import pytest

from controller.gpu_order import (
    ffmpeg_command_uses_nvenc,
    needs_pci_order,
    nvenc_child_environment,
)


def test_pci_order_predicate_uses_only_encoder_and_command(monkeypatch):
    import controller.gpu_order as gpu_order

    monkeypatch.setattr(gpu_order, "os", SimpleNamespace(environ=object()))
    assert needs_pci_order("h264_nvenc")
    assert needs_pci_order(command=["ffmpeg", "-c:v", "hevc_nvenc"])
    assert not needs_pci_order("libx264", command=["ffmpeg", "-c:v", "libx264"])
    assert not needs_pci_order()


def test_nvenc_child_environment_uses_pci_order_without_mutating_parent(monkeypatch):
    monkeypatch.setenv("CUDA_DEVICE_ORDER", "FASTEST_FIRST")

    child = nvenc_child_environment("h264_nvenc")

    assert child is not None
    assert child["CUDA_DEVICE_ORDER"] == "PCI_BUS_ID"
    assert os.environ["CUDA_DEVICE_ORDER"] == "FASTEST_FIRST"


def test_software_child_keeps_inherited_environment():
    assert nvenc_child_environment("libx264") is None


def test_nvenc_command_detection_checks_encoder_value():
    assert ffmpeg_command_uses_nvenc([
        "ffmpeg", "-i", "input.mkv", "-c:v", "hevc_nvenc", "output.mkv",
    ])
    assert not ffmpeg_command_uses_nvenc([
        "ffmpeg", "-i", "input.mkv", "-c:v", "libx264", "output.mkv",
    ])


def test_command_child_environment_preserves_other_values():
    child = nvenc_child_environment(
        command=["ffmpeg", "-c:v", "h264_nvenc"],
        environ={"CUDA_DEVICE_ORDER": "FASTEST_FIRST", "CUDA_VISIBLE_DEVICES": "GPU-x"},
    )

    assert child == {
        "CUDA_DEVICE_ORDER": "PCI_BUS_ID",
        "CUDA_VISIBLE_DEVICES": "GPU-x",
    }


def test_codec_manager_nvenc_probe_uses_pci_order(monkeypatch):
    from controller.codec_manager import CodecManager

    called = {}

    def run(command, **kwargs):
        called.update(kwargs)
        return SimpleNamespace(returncode=0)

    monkeypatch.setattr("controller.codec_manager.subprocess.run", run)
    assert CodecManager.__new__(CodecManager)._test_encoder("h264_nvenc")
    assert called["env"]["CUDA_DEVICE_ORDER"] == "PCI_BUS_ID"


@pytest.mark.asyncio
async def test_async_codec_probe_uses_pci_order(monkeypatch):
    from controller.codec_manager import _probe_encoder_async

    process = SimpleNamespace(returncode=0, wait=AsyncMock())
    spawn = AsyncMock(return_value=process)
    monkeypatch.setattr("controller.codec_manager.asyncio.create_subprocess_exec", spawn)

    result = await _probe_encoder_async("h264_nvenc", "nvenc", "h264")

    assert result.available
    assert spawn.call_args.kwargs["env"]["CUDA_DEVICE_ORDER"] == "PCI_BUS_ID"


@pytest.mark.asyncio
async def test_stream_router_nvenc_launch_uses_pci_order(monkeypatch, tmp_path):
    from controller.stream_router import StreamInput, StreamOutput, StreamRoute, StreamRouter

    process = SimpleNamespace(returncode=None, stderr=None, pid=123, wait=AsyncMock())
    spawn = AsyncMock(return_value=process)
    monkeypatch.setattr("controller.stream_router.asyncio.create_subprocess_exec", spawn)
    codec_manager = SimpleNamespace(
        get_config=lambda _config_id: object(),
        get_ffmpeg_args=lambda _config: ["-c:v", "h264_nvenc"],
    )
    router = StreamRouter(codec_manager)
    route = StreamRoute(
        id="nvenc", name="NVENC", input=StreamInput("in", "hls", str(tmp_path / "in.m3u8")),
        outputs=[StreamOutput("out", "mp4_file", path=str(tmp_path / "out.mp4"), codec_config_id="gpu")],
    )
    router._routes[route.id] = route

    assert await router.start_route(route.id)
    assert spawn.call_args.kwargs["env"]["CUDA_DEVICE_ORDER"] == "PCI_BUS_ID"


def test_display_capture_nvenc_probe_uses_pci_order(monkeypatch):
    from controller.display_capture import EncoderConfig, _test_encoder

    called = {}

    def run(_command, **kwargs):
        called.update(kwargs)
        return SimpleNamespace(returncode=0)

    monkeypatch.setattr("controller.display_capture.subprocess.run", run)
    assert _test_encoder(EncoderConfig("NVENC H.264", "h264_nvenc", []))
    assert called["env"]["CUDA_DEVICE_ORDER"] == "PCI_BUS_ID"


def test_codec_manager_targets_configured_nvenc_gpu():
    from controller.codec_manager import CodecConfig, CodecManager

    manager = CodecManager.__new__(CodecManager)
    manager._available = {"h264": ["h264_nvenc"]}

    default_args = manager.get_ffmpeg_args(CodecConfig())
    selected_args = manager.get_ffmpeg_args(CodecConfig(gpu_index=1))

    assert default_args[default_args.index("-gpu") + 1] == "0"
    assert selected_args[selected_args.index("-gpu") + 1] == "1"


@pytest.mark.parametrize("gpu_index", [-1, True, 1.5])
def test_codec_config_rejects_invalid_gpu_index(gpu_index):
    from controller.codec_manager import CodecConfig

    with pytest.raises(ValueError, match="gpu_index"):
        CodecConfig(gpu_index=gpu_index)
